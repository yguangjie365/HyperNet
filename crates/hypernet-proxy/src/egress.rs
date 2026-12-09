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

/// 单次出口 TCP 连接超时。
///
/// 8s 会让坏链路把一次请求拖到 16s（两条链路串行）；3s 足够完成正常
/// 握手，失败后立即切换下一条链路，避免客户端超时。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub struct EgressPool {
    adapters: Vec<Adapter>,
    scheduler: Scheduler,
    /// 滑动窗口吞吐计量（容量估计数据源）。
    meter: ThroughputMeter,
    /// 池创建时刻（meter 时间轴原点）。
    started: Instant,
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
            meter: ThroughputMeter::new(n),
            started: Instant::now(),
        })
    }

    pub fn adapters(&self) -> &[Adapter] {
        &self.adapters
    }

    /// 池创建时刻（meter 时间轴原点）。
    pub fn started(&self) -> Instant {
        self.started
    }

    /// 记录一次经 `idx` 出口转发的字节数（relay 结束时调用）。
    pub fn record_bytes(&self, idx: usize, bytes: u64) {
        self.meter
            .record_at(idx, bytes, self.started.elapsed().as_secs());
    }

    /// `idx` 出口的滑动窗口吞吐（B/s）。
    pub fn throughput(&self, idx: usize) -> f64 {
        self.meter
            .throughput_at(idx, self.started.elapsed().as_secs())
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

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn meter_accumulates_within_same_second() {
        let m = ThroughputMeter::new(2);
        m.record_at(0, 100, 5);
        m.record_at(0, 200, 5); // 同一秒应累加而非开新桶
        m.record_at(0, 300, 5);
        // 覆盖时长 = 5 - 5 + 1 = 1s → 600 B/s
        assert!((m.throughput_at(0, 5) - 600.0).abs() < 1.0);
        assert_eq!(m.throughput_at(1, 5), 0.0, "未记录的出口吞吐应为 0");
    }

    #[test]
    fn meter_buckets_age_out_of_window() {
        let m = ThroughputMeter::new(1);
        m.record_at(0, 1000, 0);
        m.record_at(0, 1000, 5);
        // now=9：两个桶都在窗口内（0+10>9, 5+10>9），span = 9-0+1=10 → 200 B/s
        assert!((m.throughput_at(0, 9) - 200.0).abs() < 1.0);
        // now=10：0 号桶过期（0+10<=10），只剩 5 号桶，span = 10-5+1=6 → 166.7
        let t = m.throughput_at(0, 10);
        assert!((t - 1000.0 / 6.0).abs() < 1.0, "过期桶应淘汰且按实际覆盖时长归一化");
        // now=100：全部过期 → 0
        assert_eq!(m.throughput_at(0, 100), 0.0);
    }

    #[test]
    fn auto_weights_requires_all_observations() {
        assert_eq!(auto_weights(&[Some(10.0), None]), None, "尚无观测的出口不应产出权重");
        assert_eq!(auto_weights(&[Some(10.0)]), None, "单出口池无调度意义");
        assert_eq!(auto_weights(&[Some(0.0), Some(0.0)]), None, "全零观测不产出");
    }

    #[test]
    fn auto_weights_normalizes_and_clamps() {
        // 100:1 的容量比会被压到比例下限（慢链路 0.25）→ 相对权重 [1.0, 0.25]
        let w = auto_weights(&[Some(100.0), Some(1.0)]).unwrap();
        assert!((w[0] - 1.0).abs() < 1e-9, "最快链路权重 = 1.0");
        assert!((w[1] - AUTO_WEIGHT_MIN).abs() < 1e-9, "慢链路比例应被抬到下限");
        assert!(w[0] > w[1], "快链路权重仍应显著更高");

        // 正常比例 2:1 → 相对权重 [1.0, 0.5]，SWRR 按比例消费
        let w = auto_weights(&[Some(2.0), Some(1.0)]).unwrap();
        assert!((w[0] / w[1] - 2.0).abs() < 1e-6, "权重比应等于容量比");
    }
}

/// 单向拷贝：从 src 读到 dst，返回转发字节数。
///
/// 每读到一段就回调 `on_bytes`（流式记账）——吞吐窗口的语义依赖这个：
/// 若等连接结束才一次性记账，长连接的全部字节会堆在结束那一秒的桶里，
/// 窗口吞吐变成"结束瞬间假峰值 + 其余时间 0"，容量估计完全失真。
///
/// 读尽（FIN）或读写出错后，都对 dst 执行 `shutdown(Write)` 传播关闭
/// （审查 MJ-1 / 复审 R2）：
///
/// 只处理 FIN 是不够的——客户端 RST、写失败等错误会让一端 pump 直接返回，
/// 另一端仍可能阻塞在 read，relay 的两个 join 永远等不到，线程/socket/busy
/// 计数泄漏。把 shutdown 放到所有退出路径上，对端才能收到 FIN 并关闭。
fn pump(
    src: &mut TcpStream,
    dst: &mut TcpStream,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> std::io::Result<u64> {
    let result = pump_loop(src, dst, on_bytes);
    // 无论正常 EOF 还是错误，都向对端传播关闭；失败无需上报
    let _ = dst.shutdown(std::net::Shutdown::Write);
    result
}

fn pump_loop(
    src: &mut TcpStream,
    dst: &mut TcpStream,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> std::io::Result<u64> {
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
        on_bytes(n as u64);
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

// ---------------------------------------------------------------------------
// 容量估计（P1）：滑动窗口吞吐观测 -> 自动权重
// ---------------------------------------------------------------------------

/// 吞吐窗口长度（秒）。太短抖、太长钝——10s 在"响应负载变化"与
/// "平滑突发"之间折中。
pub const WINDOW_SECS: u64 = 10;
/// 容量观测门槛：窗口吞吐低于此值不视为容量证据（空闲/偶发流量
/// 的吞吐只反映当前分配量，不代表链路容量）。
pub const MIN_CAPACITY_SAMPLE_BPS: f64 = 512.0 * 1024.0;
/// 容量 EMA 平滑系数（新观测权重）。容量估计必须保守。
pub const CAPACITY_EMA_ALPHA: f64 = 0.3;
/// 自动权重下限：防止观测抖动把某出口压到接近 0。
pub const AUTO_WEIGHT_MIN: f64 = 0.25;
/// 自动权重更新周期。
pub const AUTO_WEIGHT_PERIOD: Duration = Duration::from_secs(5);

/// 每出口滑动窗口吞吐计量。时间轴为相对秒（由调用方注入，纯函数可测）。
///
/// 桶粒度 1s；`record` 只累加当前桶，`throughput` 按窗口内实际覆盖
/// 时长归一化——刚开始有流量时不会因"除以整个窗口"而低估。
pub struct ThroughputMeter {
    windows: Vec<std::sync::Mutex<VecDeque<(u64, u64)>>>,
    window_secs: u64,
}

use std::collections::VecDeque;

impl ThroughputMeter {
    pub fn new(n: usize) -> Self {
        Self {
            windows: (0..n).map(|_| std::sync::Mutex::new(VecDeque::new())).collect(),
            window_secs: WINDOW_SECS,
        }
    }

    /// 记录一次转发字节数（`now_secs` 为相对时间轴的秒）。
    pub fn record_at(&self, idx: usize, bytes: u64, now_secs: u64) {
        let mut w = self.windows[idx].lock().unwrap();
        match w.back_mut() {
            Some((sec, total)) if *sec == now_secs => {
                *total = total.saturating_add(bytes);
                return;
            }
            _ => {}
        }
        // 淘汰窗口外旧桶，推入新桶
        while w.front().is_some_and(|(s, _)| *s + self.window_secs <= now_secs) {
            w.pop_front();
        }
        w.push_back((now_secs, bytes));
    }

    /// 窗口吞吐（B/s）。无样本返回 0。
    pub fn throughput_at(&self, idx: usize, now_secs: u64) -> f64 {
        let w = self.windows[idx].lock().unwrap();
        let fresh: Vec<(u64, u64)> = w
            .iter()
            .copied()
            .filter(|(s, _)| *s + self.window_secs > now_secs)
            .collect();
        if fresh.is_empty() {
            return 0.0;
        }
        let bytes: u64 = fresh.iter().map(|(_, b)| b).sum();
        let oldest = fresh[0].0;
        // 覆盖时长：从最早新鲜桶到当前（至少 1s，避免除零）
        let span = (now_secs - oldest + 1).min(self.window_secs);
        bytes as f64 / span as f64
    }
}

/// 自动权重计算的纯逻辑（可单测）。
///
/// 输入每出口的容量 EMA（None = 尚无有效观测）。全部出口都有观测
/// 且最大值 > 0 才产出权重；单出口池返回 None（无调度可言）。
///
/// 返回**相对权重**（容量最大者为 1.0），慢链路相对比例不低于
/// [`AUTO_WEIGHT_MIN`]——绝对值无意义，SWRR 只消费相对比例，
/// 约束必须作用在比例上（对归一化后的绝对值做 clamp 是无效的，
/// 第一版就错在这里，测试抓到）。
pub fn auto_weights(ema: &[Option<f64>]) -> Option<Vec<f64>> {
    if ema.len() < 2 || ema.iter().any(Option::is_none) {
        return None;
    }
    let vals: Vec<f64> = ema.iter().map(|v| v.unwrap()).collect();
    let max = vals.iter().copied().fold(0.0, f64::max);
    if max <= 0.0 {
        return None;
    }
    Some(
        vals.iter()
            .map(|v| (v / max).clamp(AUTO_WEIGHT_MIN, 1.0))
            .collect(),
    )
}

/// 自动权重线程（P1）：周期性把容量估计写入调度器权重。
///
/// 观测纪律：
/// - 只把「高负载（busy>0）且吞吐达 [`MIN_CAPACITY_SAMPLE_BPS`]」的
///   窗口视为容量证据——空闲链路的吞吐只是分配量的镜像，拿它降权
///   会形成自指反馈（SWRR 把流量挪走 → 吞吐下降 → 权重再降 → 归零）；
/// - EMA 平滑；手动设权后 60s 内不覆盖（[`Scheduler::manual_override_active`]）；
/// - 冷却中的出口不更新估计（探测中，数据不可信）。
pub struct AutoWeighter;

impl AutoWeighter {
    pub fn spawn(pool: Arc<EgressPool>) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        std::thread::Builder::new()
            .name("hypernet-auto-weight".into())
            .spawn(move || {
                let n = pool.adapters().len();
                let mut ema: Vec<Option<f64>> = vec![None; n];
                loop {
                    if stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(AUTO_WEIGHT_PERIOD);

                    if pool.scheduler().manual_override_active() {
                        continue;
                    }
                    let busy = pool.scheduler().busy_snapshot();
                    let cooling: Vec<usize> =
                        pool.scheduler().cooling_indices().into_iter().map(|(i, _)| i).collect();
                    for i in 0..n {
                        if cooling.contains(&i) || busy[i] == 0 {
                            continue;
                        }
                        let tput = pool.throughput(i);
                        if tput < MIN_CAPACITY_SAMPLE_BPS {
                            continue;
                        }
                        ema[i] = Some(match ema[i] {
                            Some(e) => CAPACITY_EMA_ALPHA * tput + (1.0 - CAPACITY_EMA_ALPHA) * e,
                            None => tput,
                        });
                    }
                    if let Some(w) = auto_weights(&ema) {
                        for (i, weight) in w.iter().enumerate() {
                            pool.scheduler().set_weight_auto(i, *weight);
                        }
                    }
                }
            })
            .expect("启动自动权重线程失败");
        stop
    }
}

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
///
/// 每读到一段就回调 `on_bytes`（两个方向的字节都算），供吞吐窗口流式记账。
pub fn relay(
    client: &mut TcpStream,
    upstream: &mut TcpStream,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> Result<u64> {
    use std::net::Shutdown;
    let mut c_read = client.try_clone()?;
    let mut c_write = client.try_clone()?;
    let mut u_read = upstream.try_clone()?;
    let mut u_write = upstream.try_clone()?;
    let (up, down) = std::thread::scope(|s| {
        let t1 = s.spawn(|| pump(&mut c_read, &mut u_write, on_bytes).unwrap_or(0));
        let t2 = s.spawn(|| pump(&mut u_read, &mut c_write, on_bytes).unwrap_or(0));
        (t1.join().unwrap(), t2.join().unwrap())
    });
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    Ok(up + down)
}

#[cfg(test)]
mod relay_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    /// 建立一对已连接的 loopback socket：(对端, 本端)。
    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[test]
    fn pump_relays_bytes_then_propagates_eof() {
        let (mut client_peer, mut proxy_client) = pair();
        let (mut proxy_upstream, mut server_peer) = pair();
        server_peer
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let counted = Arc::new(AtomicU64::new(0));
        let counted_in_thread = counted.clone();
        let handle = std::thread::spawn(move || {
            let on_bytes = move |n: u64| {
                counted_in_thread.fetch_add(n, Ordering::Relaxed);
            };
            pump(&mut proxy_client, &mut proxy_upstream, &on_bytes)
        });

        client_peer.write_all(b"hello").unwrap();
        let mut buf = [0u8; 5];
        server_peer.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"hello");

        // 客户端半关闭：pump 读到 EOF 后必须把 FIN 传播给 upstream
        client_peer.shutdown(std::net::Shutdown::Write).unwrap();
        let mut eof = [0u8; 1];
        let n = server_peer.read(&mut eof).expect("upstream 应收到 EOF");
        let total = handle.join().unwrap().unwrap();

        assert_eq!(n, 0, "upstream 读端应看到 FIN");
        assert_eq!(total, 5);
        assert_eq!(counted.load(Ordering::Relaxed), 5);
    }
}
