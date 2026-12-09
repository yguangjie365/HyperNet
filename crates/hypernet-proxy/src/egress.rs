//! 出口池：在若干物理网卡之间轮询，并给出「已绑定出口」的 TCP/UDP socket。
//!
//! 绑定的两层含义（P0-0 实测结论）：
//! 1. `bind(source_ip)` —— 源地址钉在网卡上
//! 2. `setsockopt(IP_UNICAST_IF)` —— **网络字节序**，覆盖内核默认路由决策
//!
//! 只有两层都做，在有 TUN `/1` 路由的情况下流量才会真的从物理网卡出去
//! （否则会被路由表导向 TUN，形成环路）。

use std::io::ErrorKind;
use std::net::{SocketAddrV4, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use hypernet_nics::{enumerate_adapters, set_unicast_if, Adapter, ByteOrder};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::scheduler::{BusyGuard, Scheduler};

pub struct EgressPool {
    adapters: Vec<Adapter>,
    scheduler: Scheduler,
}

impl EgressPool {
    pub fn new(if_indices: &[u32]) -> Result<Self> {
        if if_indices.is_empty() {
            bail!("出口池不能为空");
        }
        let mut adapters = Vec::with_capacity(if_indices.len());
        for &i in if_indices {
            let a = enumerate_adapters()?
                .into_iter()
                .find(|a| a.if_index == i)
                .with_context(|| format!("未找到 IfIndex={i} 的网卡"))?;
            if !a.is_candidate() {
                bail!("网卡 {} 不是候选（需 Up + IPv4）", a.name);
            }
            adapters.push(a);
        }
        let n = adapters.len();
        Ok(Self {
            adapters,
            scheduler: Scheduler::new(n),
        })
    }

    pub fn adapters(&self) -> &[Adapter] {
        &self.adapters
    }

    /// 调度下一个出口，返回 (索引, 网卡)。
    ///
    /// SWRR 加权轮转 + 忙碌出口排除（见 scheduler.rs）。
    /// 索引用于选定对应的上行 UDP socket（UDP 路径每个出口一个 socket）。
    pub fn pick(&self) -> (usize, &Adapter) {
        let idx = self.scheduler.pick();
        (idx, &self.adapters[idx])
    }

    /// 调度器访问（权重运行时调整、busy 快照透出给 UI）。
    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// 建立一条绑定指定出口的 TCP 连接。
    ///
    /// 成功返回 `(连接, BusyGuard)`：guard 在连接生命周期内维持该出口的
    /// busy 计数，转发结束离开作用域自动归还（RAII，不依赖调用方清理）。
    ///
    /// 健康归因（P1）：**超时**失败计入出口健康（连续超时 → 冷却退避）；
    /// refused/reset 等错误不计——那多半是目标服务器的问题，不是链路问题。
    pub fn tcp_connect(
        &self,
        idx: usize,
        target: SocketAddrV4,
        timeout: Duration,
    ) -> Result<(TcpStream, BusyGuard<'_>)> {
        let adapter = &self.adapters[idx];
        let src = adapter.ipv4.context("网卡无 IPv4")?;
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        sock.bind(&SockAddr::from(SocketAddrV4::new(src, 0)))
            .with_context(|| format!("bind 到 {src}:0 失败"))?;
        set_unicast_if(&sock, adapter.if_index, ByteOrder::Network)?;
        if let Err(e) = sock.connect_timeout(&SockAddr::from(target), timeout) {
            if e.kind() == ErrorKind::TimedOut {
                self.scheduler.report_failure(idx);
            }
            return Err(e).with_context(|| format!("连接 {target} 失败"));
        }
        self.scheduler.report_success(idx);
        let guard = self.scheduler.guard(idx);
        Ok((sock.into(), guard))
    }

    /// 创建一个绑定指定出口的 UDP socket。
    ///
    /// 源地址绑到网卡 IP 后，目标服务器的响应会回到 `(网卡IP, 随机端口)`，
    /// 因此这个 socket 天然只收本出口的响应，不会与其它出口串包。
    pub fn udp_socket(&self, adapter: &Adapter) -> Result<Socket> {
        let src = adapter.ipv4.context("网卡无 IPv4")?;
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        sock.bind(&SockAddr::from(SocketAddrV4::new(src, 0)))
            .with_context(|| format!("UDP bind 到 {src}:0 失败"))?;
        set_unicast_if(&sock, adapter.if_index, ByteOrder::Network)?;
        sock.set_read_timeout(Some(Duration::from_millis(600)))?;
        Ok(sock)
    }

    /// 从指定出口发起一次轻量探测连接（P1 主动健康探测）。
    ///
    /// 与 `tcp_connect` 同样的双层绑定，但**不进调度统计**（不 busy_inc、
    /// 不报 report_success——解除冷却由探测线程显式决定）。
    /// 探测目标取多个公共 DNS 的 TCP/53，任一连上即视为链路健康：
    /// 这些目标几乎不拒绝、不重定向，且失败归因清晰（连不上 = 链路问题）。
    /// 目标实测（2026-12-09）：223.5.5.5/114.114.114.114 的 TCP/53 可达；
    /// 119.29.29.29（腾讯）TCP/53 实测不通，勿选。
    pub fn probe(&self, idx: usize, timeout: Duration) -> Result<()> {
        let targets = [
            SocketAddrV4::new(std::net::Ipv4Addr::new(223, 5, 5, 5), 53),     // 阿里 DNS
            SocketAddrV4::new(std::net::Ipv4Addr::new(114, 114, 114, 114), 53), // 114 DNS
        ];
        let adapter = &self.adapters[idx];
        let src = adapter.ipv4.context("网卡无 IPv4")?;
        let mut last_err = None;
        for target in targets {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
            sock.bind(&SockAddr::from(SocketAddrV4::new(src, 0)))?;
            set_unicast_if(&sock, adapter.if_index, ByteOrder::Network)?;
            match sock.connect_timeout(&SockAddr::from(target), timeout) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| std::io::Error::other("无探测目标")))
            .with_context(|| format!("出口 {} 探测失败", adapter.name))
    }
}

/// 解析 `host` 为 IPv4：优先字面量，失败则走系统解析（**仅 TCP 用**）。
///
/// UDP 路径不要用它——DNS 查询本身就是 UDP，如果在这里递归解析域名会绕回自己。
pub fn resolve_ipv4(host: &str, port: u16) -> Result<std::net::Ipv4Addr> {
    if let Ok(v) = host.parse() {
        return Ok(v);
    }
    std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
        .ok()
        .and_then(|mut it| {
            it.find_map(|a| match a.ip() {
                std::net::IpAddr::V4(v) => Some(v),
                _ => None,
            })
        })
        .with_context(|| format!("域名解析失败: {host}"))
}

/// 取 socket 的本地端口（用于回 SOCKS5 的 BND 字段）。
pub fn local_port(sock: &Socket) -> Result<u16> {
    Ok(sock
        .local_addr()?
        .as_socket()
        .context("本地地址不是 socket")?
        .port())
}

#[cfg(test)]
mod prober_tests {
    use super::*;

    #[test]
    fn probe_never_before_uses_max_interval() {
        // 从未探测过的出口：第一次扫描就应该探测（since_last = MAX）
        assert!(should_probe(PROBE_MAX_INTERVAL, Duration::from_secs(2)));
    }

    #[test]
    fn probe_throttled_right_after_last_probe() {
        // 刚探过 1s，冷却剩 2s → 最小间隔 3s 未到，不探测
        assert!(!should_probe(Duration::from_secs(1), Duration::from_secs(2)));
    }

    #[test]
    fn probe_interval_is_half_of_cooldown() {
        // 冷却剩 10s → 间隔 5s；过 5s 应该允许，4.9s 不行
        assert!(!should_probe(Duration::from_millis(4900), Duration::from_secs(10)));
        assert!(should_probe(Duration::from_secs(5), Duration::from_secs(10)));
    }

    #[test]
    fn probe_interval_clamped_both_ways() {
        // 长冷却封顶：剩 30s → 间隔封顶 15s，13s 不够
        assert!(!should_probe(Duration::from_secs(13), Duration::from_secs(30)));
        assert!(should_probe(Duration::from_secs(15), Duration::from_secs(30)));
        // 短冷却托底：剩 0.4s → 间隔至少 3s
        assert!(!should_probe(Duration::from_secs(2), Duration::from_millis(400)));
        assert!(should_probe(Duration::from_secs(3), Duration::from_millis(400)));
    }
}

/// 单向拷贝：从 src 读到 dst，返回转发字节数。
fn pump(src: &mut TcpStream, dst: &mut TcpStream) -> std::io::Result<u64> {
    use std::io::{Read, Write};
    let mut buf = [0u8; 32 * 1024];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        total += n as u64;
    }
    Ok(total)
}

/// 探测节流判定（纯函数，可单测）。
///
/// 语义：冷却中的出口至少间隔 [`PROBE_MIN_INTERVAL`] 探测一次；
/// 冷却越长间隔越松（取剩余冷却的一半，封顶 [`PROBE_MAX_INTERVAL`]），
/// 既保证"恢复即发现"，又不向坏链路持续发探测流量。
pub fn should_probe(elapsed_since_last: Duration, cooldown_left: Duration) -> bool {
    let interval = (cooldown_left / 2)
        .max(PROBE_MIN_INTERVAL)
        .min(PROBE_MAX_INTERVAL);
    elapsed_since_last >= interval
}

/// 探测最小间隔：冷却刚进入时（剩 2s）也别连发。
pub const PROBE_MIN_INTERVAL: Duration = Duration::from_secs(3);
/// 探测最大间隔：长冷却（30s）封顶到 15s。
pub const PROBE_MAX_INTERVAL: Duration = Duration::from_secs(15);
/// 单目标探测超时：链路正常时 TCP 握手 <100ms，3s 已非常宽松。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// 扫描周期。
pub const PROBE_SCAN_PERIOD: Duration = Duration::from_secs(2);

/// 冷却出口的主动探测线程（P1）。
///
/// 背景：冷却到期前，`pick` 排除该出口；到期后第一次被选中仍要靠
/// **真实流量**试探——链路没恢复就白砸一次用户连接（8s 超时）。
/// 探测线程用绑定出口的轻量连接提前发现恢复，成功即解除冷却，
/// 把"试探成本"从用户流量转移到 32 字节的空转探测上。
///
/// 生命周期：[`HealthProber::spawn`] 起线程，随返回的 stop flag 控制；
/// EgressPool 被 drop 后线程下次扫描发现 probe 不可用即退出。
pub struct HealthProber;

impl HealthProber {
    /// 启动探测线程。返回 stop 信号（drop 不自动停止，调用方持有 flag）。
    pub fn spawn(pool: Arc<EgressPool>) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        std::thread::Builder::new()
            .name("hypernet-prober".into())
            .spawn(move || {
                // 每出口上次探测时刻（初始化为 None = 从未探测）
                let mut last_probe: Vec<Option<Instant>> =
                    vec![None; pool.adapters().len()];
                loop {
                    if stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(PROBE_SCAN_PERIOD);
                    let now = Instant::now();
                    for (idx, left_ms) in pool.scheduler().cooling_indices() {
                        let since_last = last_probe[idx]
                            .map(|t| now - t)
                            .unwrap_or(PROBE_MAX_INTERVAL);
                        if !should_probe(since_last, Duration::from_millis(left_ms)) {
                            continue;
                        }
                        last_probe[idx] = Some(now);
                        if pool.probe(idx, PROBE_TIMEOUT).is_ok() {
                            // 提前解除冷却（report_success 同时清零失败计数）
                            pool.scheduler().report_success(idx);
                        }
                        // 探测失败不加深冷却：让自然退避推进，
                        // 避免探测流量本身放大退避
                    }
                }
            })
            .expect("启动探测线程失败");
        stop
    }
}

/// 双向转发直到任一方向结束。两个方向各持一对独立 clone，避免借用冲突。
pub fn relay(client: &mut TcpStream, upstream: &mut TcpStream) -> Result<u64> {
    use std::net::Shutdown;
    let mut c_read = client.try_clone()?;
    let mut c_write = client.try_clone()?;
    let mut u_read = upstream.try_clone()?;
    let mut u_write = upstream.try_clone()?;
    let (up, down) = std::thread::scope(|s| {
        let t1 = s.spawn(|| pump(&mut c_read, &mut u_write).unwrap_or(0));
        let t2 = s.spawn(|| pump(&mut u_read, &mut c_write).unwrap_or(0));
        (t1.join().unwrap(), t2.join().unwrap())
    });
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    Ok(up + down)
}
