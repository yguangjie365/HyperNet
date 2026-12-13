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

/// 按 `(PID, 进程创建时间)` 记账，避免 PID 复用错归属（T-07）。
type AppKey = (u32, u64);
/// HN-06：应用代理字节计数器的共享句柄。
///
/// 计数器必须跨出口池重建存活——切换出口只换物理链路，不代表用户已经
/// 下载的字节归零。`EgressPool` 重建时通过该句柄继承旧池累计值。
pub type AppBytesHandle =
    Arc<std::sync::Mutex<std::collections::HashMap<AppKey, (u64, Instant)>>>;
/// 记账条目上限与 TTL：长时间运行后条目数有界，退出进程的旧账最终回收。
const APP_ACCOUNT_CAP: usize = 1024;
const APP_ACCOUNT_TTL: Duration = Duration::from_secs(30 * 60);

/// 单次出口 TCP 连接超时。
///
/// 8s 会让坏链路把一次请求拖到 16s（两条链路串行）；3s 足够完成正常
/// 握手，失败后立即切换下一条链路，避免客户端超时。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// T-24：连接错误是否属于「出口链路故障」，决定是否计入出口冷却。
///
/// 超时、网络不可达(10051)、主机不可达(10065)、地址不可用(10049) 是链路
/// 问题；ConnectionRefused / ConnectionReset 多为目标服务器问题，不能让
/// 出口背锅。提取为纯函数以便单元测试，tcp_connect 与重试路径共用同一判据。
pub(crate) fn is_link_failure(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::TimedOut
        || matches!(e.raw_os_error(), Some(10051) | Some(10065) | Some(10049))
}

pub struct EgressPool {
    adapters: Vec<Adapter>,
    scheduler: Scheduler,
    /// 滑动窗口吞吐计量（容量估计数据源）。
    meter: ThroughputMeter,
    /// 池创建时刻（meter 时间轴原点）。
    started: Instant,
    /// 按客户端进程累计的代理字节（应用加速的真实数据源）。
    ///
    /// 只有经过本代理的流量才在用户态可见——这正是「应用加速」的口径：
    /// 走了代理 = 被加速，没走 = 直连。键为 `(PID, 创建时间)`，防止 PID
    /// 复用后新进程继承旧进程的字节。HN-06：句柄可跨池共享，出口集合
    /// 变更重建池时累计值不归零。
    app_bytes: AppBytesHandle,
    /// v4.66：每出口的上行/下行累计字节（不区分进程，用于链路容量估计与诊断）。
    io_bytes: Vec<(std::sync::atomic::AtomicU64, std::sync::atomic::AtomicU64)>,
    /// v4.67：链路质量采样（RTT/抖动/丢包/置信度），由 HealthProber 写入。
    quality: Arc<crate::link_quality::LinkQualityManager>,
}

impl EgressPool {
    pub fn new(if_indices: &[u32]) -> Result<Self> {
        Self::new_with_app_bytes(if_indices, AppBytesHandle::default())
    }

    /// HN-06：用既有的应用字节计数器重建出口池（切换出口时继承累计值）。
    pub fn new_with_app_bytes(if_indices: &[u32], app_bytes: AppBytesHandle) -> Result<Self> {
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
            app_bytes,
            io_bytes: (0..n)
                .map(|_| {
                    (
                        std::sync::atomic::AtomicU64::new(0),
                        std::sync::atomic::AtomicU64::new(0),
                    )
                })
                .collect(),
            quality: Arc::new(crate::link_quality::LinkQualityManager::new(if_indices)),
        })
    }

    /// 应用字节计数器句柄（重建池时传给 [`Self::new_with_app_bytes`]）。
    pub fn app_bytes_handle(&self) -> AppBytesHandle {
        Arc::clone(&self.app_bytes)
    }

    /// 记录某个客户端进程经本代理转发的字节（应用加速记账）。
    pub fn record_app_bytes(&self, pid: u32, bytes: u64) {
        let key = (pid, crate::clientid::process_start_time(pid));
        if let Ok(mut m) = self.app_bytes.lock() {
            let now = Instant::now();
            let e = m.entry(key).or_insert((0, now));
            e.0 = e.0.saturating_add(bytes);
            e.1 = now;
            // 有界化：超过上限时先丢过期项，仍超限则丢最旧项。
            if m.len() > APP_ACCOUNT_CAP {
                m.retain(|_, (_, seen)| now.duration_since(*seen) <= APP_ACCOUNT_TTL);
                if m.len() > APP_ACCOUNT_CAP {
                    let mut oldest: Vec<(AppKey, Instant)> = m
                        .iter()
                        .map(|(k, (_, seen))| (*k, *seen))
                        .collect();
                    oldest.sort_by_key(|(_, seen)| *seen);
                    for (k, _) in oldest.into_iter().take(m.len() - APP_ACCOUNT_CAP) {
                        m.remove(&k);
                    }
                }
            }
        }
    }

    /// 各客户端进程的累计代理字节（PID → 字节）。
    ///
    /// HN-NEW-03：每次查询都回收过期条目（不再只在超容量时清理），并且
    /// **只输出创建时间与当前一致的进程**——PID 复用后旧进程的历史字节
    /// 不得合并到新进程头上。已退出进程的记录由 TTL 统一回收。
    pub fn app_totals(&self) -> std::collections::HashMap<u32, u64> {
        let Ok(mut m) = self.app_bytes.lock() else {
            return std::collections::HashMap::new();
        };
        let now = Instant::now();
        m.retain(|_, (_, seen)| now.duration_since(*seen) <= APP_ACCOUNT_TTL);
        let mut out = std::collections::HashMap::new();
        for ((pid, start), (bytes, _)) in m.iter() {
            let current = crate::clientid::process_start_time(*pid);
            // 查到创建时间且与记录不符 → PID 已被复用，跳过。
            // 查不到（0）时无法判定（进程已退或偶发权限失败），保守保留输出，
            // 由 TTL 兜底回收，避免正常进程流量因一次查询失败凭空消失。
            if current != 0 && current != *start {
                continue;
            }
            let e = out.entry(*pid).or_insert(0u64);
            *e = e.saturating_add(*bytes);
        }
        out
    }

    pub fn adapters(&self) -> &[Adapter] {
        &self.adapters
    }

    /// 池创建时刻（meter 时间轴原点）。
    pub fn started(&self) -> Instant {
        self.started
    }

    /// 记录一次经 `idx` 出口转发的字节数（relay 结束时调用）。
    ///
    /// 默认计入下行（客户端下载方向）；上行请用 [`Self::record_up`]。
    pub fn record_bytes(&self, idx: usize, bytes: u64) {
        self.record_down(idx, bytes);
    }

    /// v4.66：记录上行字节（客户端 → 目标）。
    pub fn record_up(&self, idx: usize, bytes: u64) {
        if let Some((up, _)) = self.io_bytes.get(idx) {
            up.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }
        self.meter
            .record_at(idx, bytes, self.started.elapsed().as_secs());
    }

    /// v4.66：记录下行字节（目标 → 客户端）。
    pub fn record_down(&self, idx: usize, bytes: u64) {
        if let Some((_, down)) = self.io_bytes.get(idx) {
            down.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }
        self.meter
            .record_at(idx, bytes, self.started.elapsed().as_secs());
    }

    /// v4.66：每出口 (上行累计, 下行累计) 字节。
    pub fn io_totals(&self, idx: usize) -> (u64, u64) {
        self.io_bytes.get(idx).map_or((0, 0), |(up, down)| {
            (
                up.load(std::sync::atomic::Ordering::Relaxed),
                down.load(std::sync::atomic::Ordering::Relaxed),
            )
        })
    }

    /// v4.67：链路质量管理器（HealthProber 采样写入，UI/调度只读）。
    pub fn quality(&self) -> &Arc<crate::link_quality::LinkQualityManager> {
        &self.quality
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

    /// 调度下一个出口，跳过 `exclude` 中已失败的索引（复审 N-18）。
    ///
    /// 连接失败重试时使用，保证 n 次重试覆盖 n 个不同出口，而不是被
    /// 高权重坏出口反复命中。排除为空或排除后无候选时回退为普通 `pick`。
    pub fn pick_excluding(&self, exclude: &[usize]) -> (usize, &Adapter) {
        let idx = self.scheduler.pick_excluding(exclude);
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
            // N-18：链路级失败计入出口健康（连续失败 → 冷却退避）。
            // 超时、网络不可达(10051)、主机不可达(10065)、地址不可用(10049)
            // 说明出口链路本身有问题；ConnectionRefused/Reset 多为目标端口
            // 或服务器问题，不应让整条链路背锅。
            if is_link_failure(&e) {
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

    /// v4.67：带 RTT 的探测。返回 `(rtt_ms, ok)`，供链路质量管理器采样。
    /// 逐目标计时，任一成功即返回该目标耗时；全部失败时 rtt 为 None。
    pub fn probe_rtt(&self, idx: usize, timeout: Duration) -> (Option<f64>, bool) {
        let targets = [
            SocketAddrV4::new(std::net::Ipv4Addr::new(223, 5, 5, 5), 53),
            SocketAddrV4::new(std::net::Ipv4Addr::new(114, 114, 114, 114), 53),
        ];
        let adapter = match self.adapters.get(idx) {
            Some(a) => a,
            None => return (None, false),
        };
        let src = match adapter.ipv4 {
            Some(v) => v,
            None => return (None, false),
        };
        for target in targets {
            let sock = match Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)) {
                Ok(s) => s,
                Err(_) => continue,
            };
            if sock.bind(&SockAddr::from(SocketAddrV4::new(src, 0))).is_err() {
                continue;
            }
            if set_unicast_if(&sock, adapter.if_index, ByteOrder::Network).is_err() {
                continue;
            }
            let t0 = Instant::now();
            if sock.connect_timeout(&SockAddr::from(target), timeout).is_ok() {
                return (Some(t0.elapsed().as_secs_f64() * 1000.0), true);
            }
        }
        (None, false)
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
mod link_failure_tests {
    use super::*;
    use std::io::Error;

    #[test]
    fn t24_refused_and_reset_are_not_link_failures() {
        // T-24：refused/reset 属目标侧问题，不能计入出口冷却误伤好链路。
        assert!(!is_link_failure(&Error::from_raw_os_error(10061))); // ConnectionRefused
        assert!(!is_link_failure(&Error::from_raw_os_error(10054))); // ConnectionReset
    }

    #[test]
    fn t24_timeout_and_unreachable_are_link_failures() {
        assert!(is_link_failure(&Error::new(ErrorKind::TimedOut, "timeout")));
        assert!(is_link_failure(&Error::from_raw_os_error(10051))); // NetworkUnreachable
        assert!(is_link_failure(&Error::from_raw_os_error(10065))); // HostUnreachable
        assert!(is_link_failure(&Error::from_raw_os_error(10049))); // AddrNotAvailable
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    fn q(health: f64, conf: f64) -> Option<crate::link_quality::LinkQuality> {
        Some(crate::link_quality::LinkQuality {
            if_index: 1,
            rtt_ms: 20.0,
            jitter_ms: 1.0,
            loss_rate: 0.0,
            up_bps: 0.0,
            down_bps: 0.0,
            health_score: health,
            confidence: conf,
        })
    }

    #[test]
    fn quality_fusion_skips_low_confidence() {
        // v4.67：样本不足时不能用质量分误伤容量。
        let ema = vec![Some(100.0), Some(100.0)];
        let out = apply_quality_to_capacity(&ema, &[q(0.0, 0.1), q(0.0, 0.9)]);
        assert_eq!(out[0], Some(100.0), "低置信度不改容量");
        assert_eq!(out[1], Some(50.0), "高置信度质量 0 → 降到 0.5 倍");
    }

    #[test]
    fn quality_fusion_never_zeroes_capacity() {
        let ema = vec![Some(80.0)];
        let out = apply_quality_to_capacity(&ema, &[q(0.0, 1.0)]);
        assert_eq!(out[0], Some(40.0), "最差质量也只降到 0.5 倍，不归零");
    }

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
        // HypoMux 50/50：100:1 → mixed [0.745, 0.255]，归一化后慢链路 0.342，
        // 被 minWeight=0.5 抬升 → [1.0, 0.5]。保底确保慢链路不被饿死。
        let w = auto_weights(&[Some(100.0), Some(1.0)]).unwrap();
        assert!((w[0] - 1.0).abs() < 1e-9, "最快链路权重 = 1.0");
        assert!((w[1] - AUTO_WEIGHT_MIN).abs() < 1e-9, "慢链路比例应被抬到 minWeight");
        assert!(w[0] > w[1], "快链路权重仍应显著更高");

        // 2:1 → mixed [0.583, 0.417]：比例被 50% 保底压缩到 1.4（不再等于容量比）。
        let w = auto_weights(&[Some(2.0), Some(1.0)]).unwrap();
        assert!((w[0] / w[1] - 1.4).abs() < 0.02, "50% 保底应压缩极端比例: {w:?}");
        assert!(w[0] > w[1], "快链路仍应更高");
    }

    #[test]
    fn adaptive_allocator_guards_throughput_drop_and_cools_down() {
        let mut a = AdaptiveAllocator::new(2);
        let now = Instant::now();
        // 建立基准并允许一次调整。
        assert!(!a.observe(&[Some(100.0), Some(50.0)], 150.0, now));
        // 吞吐骤降 50% → 回退均分 + 冷却。
        assert!(a.observe(&[Some(100.0), Some(50.0)], 70.0, now + Duration::from_secs(1)));
        let shares = a.shares_for_test();
        assert!((shares[0] - shares[1]).abs() < 1e-9, "守卫期应回退均分: {shares:?}");
        // 冷却期内即使吞吐恢复也不调整。
        assert!(a.observe(&[Some(100.0), Some(50.0)], 150.0, now + Duration::from_secs(2)));
        // 冷却结束后恢复调整。
        assert!(!a.observe(
            &[Some(100.0), Some(50.0)],
            150.0,
            now + THROUGHPUT_COOLDOWN + Duration::from_secs(1)
        ));
    }

    #[test]
    fn adaptive_allocator_caps_step_size() {
        let mut a = AdaptiveAllocator::new(2);
        let now = Instant::now();
        a.observe(&[Some(100.0), Some(50.0)], 150.0, now);
        let before = a.shares_for_test().to_vec();
        a.observe(&[Some(1.0), Some(100.0)], 101.0, now + Duration::from_secs(1));
        let after = a.shares_for_test();
        for i in 0..2 {
            assert!(
                (after[i] - before[i]).abs() <= MAX_WEIGHT_STEP + 1e-9,
                "单次调整不得超过 {MAX_WEIGHT_STEP}: {} → {}",
                before[i], after[i]
            );
        }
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
/// 容量 EMA 快涨时间常数（net-merge `sched.go`：τ=2s）。
/// 链路变快时迅速跟进，避免低估刚恢复的链路。
pub const CAPACITY_TAU_RISE_SECS: f64 = 2.0;
/// 容量 EMA 慢落时间常数（net-merge `sched.go`：τ=30s）。
/// 链路变慢时保守下降，避免一次突发把好链路打入冷宫。
pub const CAPACITY_TAU_FALL_SECS: f64 = 30.0;
/// 容量 EMA 上涨系数（由 τ=2s 与 5s 周期推出：1-exp(-5/2)≈0.918）。
pub const CAPACITY_EMA_ALPHA_RISE: f64 = 0.918;
/// 容量 EMA 下降系数（由 τ=30s 与 5s 周期推出：1-exp(-5/30)≈0.154）。
pub const CAPACITY_EMA_ALPHA_FALL: f64 = 0.154;
/// 自动权重下限（net-merge `minWeight=0.5`）：慢链路仍获约 1/3 新连接，
/// 防止一次不巧的早期采样把链路永久饿死；0.25 实测过长恢复期。
pub const AUTO_WEIGHT_MIN: f64 = 0.5;
/// 自动权重更新周期。
pub const AUTO_WEIGHT_PERIOD: Duration = Duration::from_secs(5);
/// HypoMux `adaptive_allocation.go`：保底均分占比（另 50% 按观测速率）。
pub const UNIFORM_SHARE: f64 = 0.5;
/// 吞吐相对基准下降超过此比例 → 回退均分并冷却（HypoMux 的 0.9）。
pub const THROUGHPUT_GUARD_RATIO: f64 = 0.9;
/// 吞吐守卫冷却时长（HypoMux 的 30s）。
pub const THROUGHPUT_COOLDOWN: Duration = Duration::from_secs(30);
/// 单次权重调整步长上限（HypoMux 的 0.05）。
pub const MAX_WEIGHT_STEP: f64 = 0.05;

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

/// 自动权重目标计算（HypoMux `adaptive_allocation.go` 的 50/50 混合，可单测）。
///
/// `target[i] = 0.5/N + 0.5 × rate[i]/Σrate`：
/// - 一半预算始终均分，每条出口在稳态至少拿到 `1/(2N)`；
/// - 另一半按观测速率分配，快链路拿到更多但不会挤占慢链路的保底。
///
/// 返回**相对权重**（最大者为 1.0），慢链路相对比例不低于
/// [`AUTO_WEIGHT_MIN`]。绝对值无意义，SWRR 只消费相对比例，
/// 约束必须作用在比例上（对归一化后的绝对值做 clamp 无效）。
/// v4.67：把链路质量分融合进容量估计（仅高置信度样本生效）。
///
/// - `confidence < 0.3` 或 `health_score` 非有限：不改容量（样本不足不可误伤）；
/// - 质量差（health_score 低）按 `[QUALITY_MIN_FACTOR, 1.0]` 线性降权；
/// - 不直接置零，配合 AdaptiveAllocator 的步长封顶实现平滑降权。
pub const QUALITY_MIN_FACTOR: f64 = 0.5;
pub const QUALITY_MIN_CONFIDENCE: f64 = 0.3;

pub fn apply_quality_to_capacity(
    ema: &[Option<f64>],
    quality: &[Option<crate::link_quality::LinkQuality>],
) -> Vec<Option<f64>> {
    ema.iter()
        .enumerate()
        .map(|(i, v)| {
            let cap = match v { Some(c) => *c, None => return None };
            let q = match quality.get(i).and_then(|q| q.as_ref()) {
                Some(q) => q,
                None => return Some(cap),
            };
            if !q.confidence.is_finite() || q.confidence < QUALITY_MIN_CONFIDENCE
                || !q.health_score.is_finite()
            {
                return Some(cap);
            }
            let factor = QUALITY_MIN_FACTOR
                + (1.0 - QUALITY_MIN_FACTOR) * q.health_score.clamp(0.0, 1.0);
            Some(cap * factor)
        })
        .collect()
}

pub fn auto_weights(ema: &[Option<f64>]) -> Option<Vec<f64>> {
    if ema.len() < 2 || ema.iter().any(Option::is_none) {
        return None;
    }
    let vals: Vec<f64> = ema.iter().map(|v| v.unwrap()).collect();
    let total: f64 = vals.iter().sum();
    if total <= 0.0 {
        return None;
    }
    let n = vals.len() as f64;
    let mixed: Vec<f64> = vals
        .iter()
        .map(|&v| UNIFORM_SHARE / n + (1.0 - UNIFORM_SHARE) * v / total)
        .collect();
    let max = mixed.iter().copied().fold(0.0, f64::max);
    if max <= 0.0 {
        return None;
    }
    Some(mixed.iter().map(|&v| (v / max).clamp(AUTO_WEIGHT_MIN, 1.0)).collect())
}

/// 自适应分配状态机（HypoMux `adaptiveAllocation`）。
///
/// 在纯目标权重之上叠加三项保护：
/// 1. **步长封顶**：单次调整不超过 [`MAX_WEIGHT_STEP`]，不追瞬时噪声；
/// 2. **吞吐守卫**：总吞吐跌破基准的 90% 时回退均分并冷却 30s——
///    权重改动本身可能有害，用真实吞吐验证后再继续；
/// 3. **需求不足不调整**：观测样本不足时保持均分。
#[derive(Debug)]
pub struct AdaptiveAllocator {
    shares: Vec<f64>,
    reference: f64,
    cooldown_until: Option<Instant>,
    allocations: usize,
}

impl AdaptiveAllocator {
    pub fn new(n: usize) -> Self {
        Self {
            shares: vec![1.0 / n.max(1) as f64; n],
            reference: 0.0,
            cooldown_until: None,
            allocations: 0,
        }
    }

    fn uniform(&mut self) {
        let n = self.shares.len().max(1) as f64;
        for s in self.shares.iter_mut() {
            *s = 1.0 / n;
        }
    }

    /// 一次观测调整。返回是否处于冷却（供上层跳过自动覆盖）。
    ///
    /// `rates`：每出口近期容量 EMA；`total_rate`：当前总吞吐基准；
    /// `now`：调用时刻。样本不齐或全零时回退均分。
    pub fn observe(&mut self, rates: &[Option<f64>], total_rate: f64, now: Instant) -> bool {
        if self.shares.len() < 2 {
            return false;
        }
        if rates.len() != self.shares.len() || rates.iter().any(Option::is_none) || total_rate <= 0.0
        {
            self.uniform();
            self.reference = 0.0;
            return false;
        }
        if self.cooldown_until.is_some_and(|t| t > now) {
            self.uniform();
            return true;
        }
        self.cooldown_until = None;

        // 吞吐守卫：先建立基准，之后跌幅超过阈值即回退 + 冷却。
        if self.reference <= 0.0 {
            self.reference = total_rate;
        } else if total_rate < self.reference * THROUGHPUT_GUARD_RATIO {
            self.uniform();
            self.cooldown_until = Some(now + THROUGHPUT_COOLDOWN);
            self.reference = 0.0;
            return true;
        } else {
            // 基准慢跟随上升，避免一次突增抬高门槛。
            self.reference += 0.2 * (total_rate - self.reference);
        }

        let Some(target) = auto_weights(rates) else {
            self.uniform();
            return false;
        };
        let max_change = self
            .shares
            .iter()
            .zip(&target)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f64, f64::max);
        if max_change < 0.02 {
            return false;
        }
        let step = (MAX_WEIGHT_STEP / max_change).min(1.0);
        for (a, b) in self.shares.iter_mut().zip(&target) {
            *a += step * (b - *a);
        }
        self.allocations += 1;
        false
    }

    /// 归一化到"最快者=1.0"的相对权重，供 SWRR 消费。
    pub fn weights(&self) -> Vec<f64> {
        let max = self.shares.iter().copied().fold(0.0, f64::max);
        if max <= 0.0 {
            return vec![1.0; self.shares.len()];
        }
        self.shares
            .iter()
            .map(|s| (s / max).clamp(AUTO_WEIGHT_MIN, 1.0))
            .collect()
    }

    #[cfg(test)]
    pub fn shares_for_test(&self) -> &[f64] {
        &self.shares
    }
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
                let mut allocator = AdaptiveAllocator::new(n);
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
                        // 快涨慢 decay：上升用 τ=2s，下降用 τ=30s。
                        ema[i] = Some(match ema[i] {
                            Some(e) if tput < e => {
                                CAPACITY_EMA_ALPHA_FALL * tput
                                    + (1.0 - CAPACITY_EMA_ALPHA_FALL) * e
                            }
                            Some(e) => {
                                CAPACITY_EMA_ALPHA_RISE * tput
                                    + (1.0 - CAPACITY_EMA_ALPHA_RISE) * e
                            }
                            None => tput,
                        });
                    }
                    // v4.67：仅在质量样本可信时按 health_score 降权，样本不足不改。
                    let quality: Vec<Option<crate::link_quality::LinkQuality>> = (0..n)
                        .map(|i| pool.quality().snapshot(i))
                        .collect();
                    let adjusted = apply_quality_to_capacity(&ema, &quality);
                    let total: f64 = adjusted.iter().map(|v| v.unwrap_or(0.0)).sum();
                    // observe 内部已处理吞吐守卫（回退均分 + 冷却）与步长封顶。
                    allocator.observe(&adjusted, total, Instant::now());
                    for (i, weight) in allocator.weights().iter().enumerate() {
                        pool.scheduler().set_weight_auto(i, *weight);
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
                        // v4.67：探测结果连 RTT 一起写入链路质量管理器。
                        let (rtt, ok) = pool.probe_rtt(idx, PROBE_TIMEOUT);
                        pool.quality().record(
                            idx,
                            crate::link_quality::QualitySample::probe(rtt, ok),
                        );
                        if ok {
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
