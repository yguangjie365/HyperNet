//! 数据面生命周期托管：tun2socks 子进程 + TUN 网络配置 + 崩溃监控。
//!
//! 所有权分工（P0-3 结论）：
//! - **tun2socks**（Go 独立进程）：创建 Wintun 适配器、独占 session、读包
//! - **Core**（本进程）：内置 SOCKS5 出口分流代理；为适配器配 IP/`/1` 路由；监控子进程
//!
//! ## 崩溃安全（本模块存在的理由）
//!
//! tun2socks 意外退出时，适配器随之销毁——如果 `/1` 路由还指着它，
//! 全机流量会被导向一个不存在的接口，**用户立刻断网**。
//! 监控线程每秒轮询子进程，检测到异常退出立即回滚 IP 与路由。
//!
//! ## 停止顺序（P0-3 教训）
//!
//! 必须**先回滚网络配置、再杀 tun2socks**。反过来适配器先消失，
//! 删除路由时内核已经没有这个接口，只能靠系统自愈（不可靠）。

use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use hypernet_nics::{route, route2};
use hypernet_proxy::EgressPool;

use crate::logging;

/// 数据面配置（来自 RPC `engine.tunnel.start` 的参数）。
pub struct TunnelConfig {
    pub tun_name: String,
    pub tun_ip: Ipv4Addr,
    pub if_indices: Vec<u32>,
    pub proxy_port: u16,
    /// 显式指定 tun2socks 路径；缺省依次查 `HYPERNET_TUN2SOCKS` 环境变量、
    /// Core 同目录、`%USERPROFILE%\go\bin\tun2socks.exe`。
    pub tun2socks_path: Option<String>,
    /// 是否允许用户任意路径（仅控制台模式）。
    ///
    /// 服务模式以 LocalSystem 运行，显式路径必须位于 Core 安装目录或
    /// `HYPERNET_TUN2SOCKS_DIR` 受控目录，否则本地用户可借 RPC 执行任意
    /// 可执行文件（复审 R7）。
    pub allow_user_tun2socks: bool,
}

/// 数据面运行状态快照（RPC `engine.tunnel.status` 的响应体）。
#[derive(Clone)]
pub struct TunnelStatus {
    pub running: bool,
    pub tun_name: String,
    /// 运行中的 TUN 适配器地址（来自状态快照而非配置；未运行为 None）。
    pub tun_ip: Option<Ipv4Addr>,
    pub if_index: Option<u32>,
    pub tun2socks_pid: Option<u32>,
    pub proxy_port: Option<u16>,
    pub error: Option<String>,
    /// 出口池健康快照；数据面从未启动时为 None。
    pub egress: Option<Vec<hypernet_protocol::EgressHealthResult>>,
}

/// 内置代理独立模式（E1 系统代理）的状态。
#[derive(Clone)]
pub struct ProxyStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub egress: Option<Vec<hypernet_protocol::EgressHealthResult>>,
}

struct ProxyHandle {
    port: u16,
    /// 创建时代理用的出口集合。重启数据面时若出口选择变了，代理必须
    /// 重建——只比较端口会让新出口集合静默失效（审查 H2）。
    if_indices: Vec<u32>,
    pool: std::sync::Arc<EgressPool>,
    /// 主动探测线程的停止信号（P1）。代理目前与数据面同生命周期，
    /// 服务退出时置位即可，不做精细回收。
    prober_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// 自动权重线程的停止信号（P1）。
    weighter_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// accept 循环停止信号 + 监听器句柄：重建代理时停旧线程、关旧端口。
    accept_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    listener: std::sync::Arc<TcpListener>,
}

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Stopped,
    /// start() 执行中（适配器等待 + DAD 最长可达 ~75s）。
    /// 该阶段拒绝并发 start/stop（审查 MJ-2：原来只在入口检查
    /// Stopped 后立刻释放锁，两个并发 start 会各自拉起一份 tun2socks）。
    Starting,
    Running,
}

struct TunnelState {
    phase: Phase,
    tun_name: String,
    if_index: Option<u32>,
    /// 当前配置的 TUN IPv4；健康检查用于确认适配器地址仍然存在。
    tun_ip: Option<Ipv4Addr>,
    /// 删除路由必须用与添加时相同的 LUID，所以保留下来。
    luid: Option<u64>,
    tun2socks_pid: Option<u32>,
    proxy: Option<ProxyHandle>,
    error: Option<String>,
    /// 已登记的网络配置，回滚时按逆序撤销。
    nte_ctx: Option<u32>,
    routes: Vec<(Ipv4Addr, u8, Ipv4Addr)>,
}

struct Inner {
    state: Mutex<TunnelState>,
    /// HN-03：出口池重配置事务锁。`ensure_proxy` 的「检查—构造新池—停旧池—
    /// 绑端口—发布状态」必须整体串行；否则两次并发的 `set_link_indices`
    /// 会交错执行，后一次可能停掉前一次刚发布的代理或端口绑定失败，
    /// 造成 UI 勾选与 Core 实际出口池不一致。
    reconfig: Mutex<()>,
    /// 单独一把锁：监控线程 try_wait 与 stop 的 kill 都要碰 Child，
    /// 但都是短暂持锁，互不阻塞。
    child: Mutex<Option<Child>>,
    /// 网络配置是否已回滚。回滚幂等，但避免重复执行。
    net_rolled_back: AtomicBool,
    /// true = stop() 主动停止；false = 子进程意外退出。
    stop_requested: AtomicBool,
    /// 运行代次（RISK-01）：每次 start 递增，watcher 持自己的代次，
    /// 循环内不匹配即退出——避免快速 stop→start 后旧 watcher 继续
    /// 观察并干扰新实例（Inner 在进程内复用，旧 watcher 的 Arc 指向同一对象）。
    generation: AtomicU64,
}

/// 数据面生命周期管理器。线程安全；放在 [`crate::state::CoreState`] 中全局共享。
pub struct TunnelManager {
    inner: Arc<Inner>,
}

impl TunnelManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(TunnelState {
                    phase: Phase::Stopped,
                    tun_name: String::new(),
                    if_index: None,
                    tun_ip: None,
                    luid: None,
                    tun2socks_pid: None,
                    proxy: None,
                    error: None,
                    nte_ctx: None,
                    routes: Vec::new(),
                }),
                reconfig: Mutex::new(()),
                child: Mutex::new(None),
                net_rolled_back: AtomicBool::new(false),
                stop_requested: AtomicBool::new(false),
                generation: AtomicU64::new(0),
            }),
        }
    }

    /// 启动数据面：内置代理（如未启动）→ tun2socks → attach 网络配置 → 监控。
    ///
    /// 任何一步失败都会清理已完成的步骤：网络资源（IP/路由）成功即登记，
    /// 统一回滚；tun2socks 子进程由 cleanup 强制终止（不依赖 watcher）。
    pub fn start(&self, cfg: &TunnelConfig) -> Result<TunnelStatus> {
        // RISK-01R：本次启动的代次，在 Starting 状态转换内分配。
        // 其余两个分支都 bail! 返回，因此到这里必然已赋值。
        let my_gen: u64;
        // ---- 占位：防并发 start（MJ-2）----
        {
            let mut g = self.inner.state.lock().unwrap();
            match g.phase {
                Phase::Running => bail!(
                    "数据面已在运行（tun={}，如需重启请先 engine.tunnel.stop）",
                    g.tun_name
                ),
                Phase::Starting => bail!("数据面正在启动中，请等待当前启动完成"),
                Phase::Stopped => {
                    // RISK-01R：代次递增必须与 stop_requested 复位同临界区，
                    // 且发生在 Starting 阶段——旧 watcher 在新实例创建子进程
                    // 之前就已失效。若推迟到启动成功后再递增，旧 watcher 在
                    // 整个启动窗口内仍可通过 generation 检查并读到复位的
                    // stop_requested=false。
                    my_gen = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
                    // 取消标志的复位必须和 Starting 状态在同一把锁内完成，
                    // 否则 stop() 可能在这两步之间置位又被覆盖（复审 R4）。
                    self.inner.stop_requested.store(false, Ordering::SeqCst);
                    self.inner.net_rolled_back.store(false, Ordering::SeqCst);
                    g.phase = Phase::Starting;
                    g.error = None;
                }
            }
        }

        let result = self.start_inner(cfg, my_gen);
        if result.is_err() {
            // 复位 Starting（start_inner 内部已完成网络/子进程清理）
            let mut g = self.inner.state.lock().unwrap();
            if g.phase == Phase::Starting {
                g.phase = Phase::Stopped;
                g.if_index = None;
                g.tun_ip = None;
                g.luid = None;
                g.tun2socks_pid = None;
                g.nte_ctx = None;
                g.routes.clear();
            }
        }
        result
    }

    /// start 的实际执行体。失败时必须先 cleanup（rollback + kill）再返回 Err。
    fn start_inner(&self, cfg: &TunnelConfig, my_gen: u64) -> Result<TunnelStatus> {
        // v4.82（R4-01）：上次进程异常退出可能在系统路由表留下指向同名适配器
        // 的 /1 路由（内存回滚表随进程消失）。启动前先按适配器名做孤儿清理，
        // 否则即便本次启动成功，残留路由也会把一部分流量继续导进黑洞。
        cleanup_orphan_tunnel_routes(&cfg.tun_name);
        // ---- 1. 内置代理（幂等：端口与出口集合相同则复用）----
        self.ensure_proxy(&cfg.if_indices, cfg.proxy_port, false)?;
        if self.cancelled() {
            bail!("数据面启动已取消");
        }

        // 预检（安全护栏）：在接管系统路由之前，先确认本地代理真的能通过
        // 出口转发。代理实例可能因上一次运行的异常而处于“能握手、CONNECT
        // 即断”的状态；若直接安装 /1 路由，会把整机 IPv4（含 Agent 程序）
        // 黑洞。预检失败先重建代理再试一次，仍失败则拒绝启动。
        match self.proxy_health_check(cfg.proxy_port) {
            ProxyHealth::Healthy => {}
            ProxyHealth::TargetUnreachable(e) => {
                // 握手成功说明代理与出口正常；只是探测目标被防火墙拦了。
                logging::warn(format!("探测目标不可达（不阻断启动）: {e}"));
            }
            ProxyHealth::ProxyBroken(e) => {
                logging::warn(format!("代理预检失败，重建代理后重试: {e}"));
                self.ensure_proxy(&cfg.if_indices, cfg.proxy_port, true)
                    .context("重建内置代理失败")?;
                match self.proxy_health_check(cfg.proxy_port) {
                    ProxyHealth::Healthy => {}
                    ProxyHealth::TargetUnreachable(e) => {
                        logging::warn(format!("重建后探测目标仍不可达（不阻断启动）: {e}"));
                    }
                    ProxyHealth::ProxyBroken(e) => {
                        bail!("代理预检失败，拒绝启动数据面（避免接管路由后断网）: {e}");
                    }
                }
            }
        }
        logging::info(format!("代理预检通过（127.0.0.1:{}）", cfg.proxy_port));
        if self.cancelled() {
            bail!("数据面启动已取消");
        }

        // ---- 2. tun2socks 子进程 ----
        let exe = resolve_tun2socks(
            cfg.tun2socks_path.as_deref(),
            cfg.allow_user_tun2socks,
        )?;
        logging::info(format!("启动 tun2socks: {exe}"));
        let child = Command::new(&exe)
            .args([
                "--device",
                &format!("tun://{}", cfg.tun_name),
                "--proxy",
                &format!("socks5://127.0.0.1:{}", cfg.proxy_port),
                "--loglevel",
                "info",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("启动 tun2socks 失败: {exe}"))?;
        let pid = child.id();

        // spawn 成功即登记（审查 MJ-3）：此后任何失败路径都走统一 cleanup，
        // 不再依赖后续分支各自 kill——原来 wait_adapter 失败时子进程直接泄漏
        *self.inner.child.lock().unwrap() = Some(child);

        // stderr 接进 Core 日志：tun2socks 的运行日志对排查不可替代
        if let Some(stderr) = {
            let mut g = self.inner.child.lock().unwrap();
            match g.as_mut() {
                Some(c) => c.stderr.take(),
                None => None,
            }
        } {
            thread_read_stderr(stderr);
        }

        // ---- 3. 等适配器出现 ----
        let started = Instant::now();
        let if_index = match wait_adapter(
            &cfg.tun_name,
            Duration::from_secs(60),
            &self.inner.stop_requested,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.cleanup_failed_start();
                return Err(e.context("等待 tun2socks 创建适配器超时（进程是否启动失败？）"));
            }
        };
        logging::info(format!(
            "适配器 {} 已出现 IfIndex={if_index}（等待 {}ms）",
            cfg.tun_name,
            started.elapsed().as_millis()
        ));

        // ---- 4. 网络配置（每步成功即登记，失败统一回滚——审查 MJ-4）----
        let luid = match route::if_index_to_luid(if_index) {
            Ok(v) => v,
            Err(e) => {
                self.cleanup_failed_start();
                return Err(e);
            }
        };
        // LUID 立即登记：路由回滚依赖它。若等到全部成功后才写入，
        // 第二条路由失败时 rollback 会因“LUID 未知”删不掉第一条（复审 R4）。
        self.inner.state.lock().unwrap().luid = Some(luid);

        let ctx = match route::add_ipv4(if_index, cfg.tun_ip, 24) {
            Ok(v) => v,
            Err(e) => {
                self.cleanup_failed_start();
                return Err(e);
            }
        };
        // IP 添加成功立即登记：后续任何失败都能撤销它
        self.inner.state.lock().unwrap().nte_ctx = Some(ctx);
        if self.cancelled() {
            self.cleanup_failed_start();
            bail!("数据面启动已取消");
        }

        if let Err(e) = hypernet_nics::wait_ipv4_preferred_cancellable(
            if_index,
            Duration::from_secs(15),
            &self.inner.stop_requested,
        ) {
            self.cleanup_failed_start();
            return Err(e);
        }
        logging::info(format!("IPv4 {} 已就绪（DAD 完成）", cfg.tun_ip));

        // 路由逐条登记：第二条失败时第一条已在登记表，回滚能删干净
        if let Err(e) = add_split_routes(
            luid,
            cfg.tun_ip,
            &|dest, prefix, hop| {
                self.inner.state.lock().unwrap().routes.push((dest, prefix, hop));
            },
            &self.inner.stop_requested,
        ) {
            self.cleanup_failed_start();
            return Err(e);
        }

        if self.cancelled() {
            self.cleanup_failed_start();
            bail!("数据面启动已取消");
        }

        // ---- 5. 更新状态 + 启动监控 ----
        {
            let mut g = self.inner.state.lock().unwrap();
            g.phase = Phase::Running;
            g.tun_name = cfg.tun_name.clone();
            g.if_index = Some(if_index);
            g.tun_ip = Some(cfg.tun_ip);
            g.luid = Some(luid);
            g.tun2socks_pid = Some(pid);
            g.error = None;
        }
        self.inner.net_rolled_back.store(false, Ordering::SeqCst);

        // RISK-01R：代次已在 Starting 转换时分配（见 start 开头）。
        let inner = self.inner.clone();
        std::thread::spawn(move || watcher(inner, my_gen));

        logging::info(format!(
            "数据面已启动 tun={} IfIndex={if_index} tun2socks_pid={pid} 代理=127.0.0.1:{}",
            cfg.tun_name, cfg.proxy_port
        ));
        Ok(self.status())
    }

    /// 启动是否已被请求取消（stop/服务退出在 Starting 阶段置位）。
    fn cancelled(&self) -> bool {
        self.inner.stop_requested.load(Ordering::SeqCst)
    }

    /// 启动失败统一清理：回滚已登记的网络资源 + 终止 tun2socks（审查 MJ-3/MJ-4）。
    ///
    /// v4.82（R4-01）：取消场景使用强制回滚——`stop()` 超时路径可能已先做过
    /// 一轮清理并把幂等门置位，若这里仍走幂等版本，竞态中新登记的路由会漏删。
    fn cleanup_failed_start(&self) {
        if self.cancelled() {
            rollback_net_forced(&self.inner);
        } else {
            rollback_net(&self.inner);
        }
        let mut g = self.inner.child.lock().unwrap();
        if let Some(mut child) = g.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// 停止数据面：**先回滚网络，再杀 tun2socks**（顺序不能反）。
    ///
    /// Starting 阶段不再是直接拒绝（复审 R4）：置取消标志并等待启动流程
    /// 自行回滚（启动各步骤每 150~300ms 检查一次），最短时间内返回；
    /// 若启动恰好完成，则继续走正常停止流程。
    pub fn stop(&self) -> Result<TunnelStatus> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let phase = {
                let g = self.inner.state.lock().unwrap();
                g.phase
            };
            match phase {
                Phase::Running => break,
                Phase::Starting => {
                    self.inner.stop_requested.store(true, Ordering::SeqCst);
                    if Instant::now() >= deadline {
                        // v4.82（R4-01）：原来只 bail，把回滚责任留给可能已卡死的
                        // 启动线程；进程退出后内存里的路由登记表一起消失，/1 路由
                        // 会残留在磁盘上造成整机断网。这里改为先强制清理再报错。
                        logging::error(
                            "启动流程未在 5s 内响应取消，执行强制清理（R4-01）后返回",
                        );
                        self.force_cleanup();
                        bail!(
                            "启动流程未在 5s 内退出，已强制清理网络配置；请检查是否仍有残留"
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Phase::Stopped => {
                    // 启动已自行回滚（或本来就未运行）：幂等返回当前状态
                    return Ok(self.status());
                }
            }
        }
        self.inner.stop_requested.store(true, Ordering::SeqCst);

        // 1. 回滚网络配置（此时适配器还活着，路由删得干净）
        self.rollback_net();

        // 2. 杀 tun2socks
        let mut guard = self.inner.child.lock().unwrap();
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        drop(guard);

        // 3. 状态复位（代理保持运行，下次 start 复用）
        //
        // ⚠️ 状态更新必须放在独立作用域：std::sync::Mutex 不可重入，
        // 持有锁调 self.status()（内部再拿同一把锁）= 同线程自死锁。
        // 第一次实测就栽在这里——"数据面已停止"之后 CLI 永远收不到响应。
        {
            let mut g = self.inner.state.lock().unwrap();
            g.phase = Phase::Stopped;
            g.if_index = None;
            g.tun_ip = None;
            g.luid = None;
            g.tun2socks_pid = None;
            g.nte_ctx = None;
            g.routes.clear();
        }
        logging::info("数据面已停止");
        Ok(self.status())
    }

    /// 强制 best-effort 清理（v4.82 R4-01）。
    ///
    /// 给两条"常规路径来不及回滚"的出口兜底：
    /// 1. `stop()` 在 Starting 阶段等待 5s 超时——启动线程可能卡在某个阻塞
    ///    调用里，它登记的 IP/路由只在本进程内存中，进程随后退出就无据可查；
    /// 2. 进程/服务退出时 `stop()` 返回 Err——调用方必须再调一次本函数，
    ///    不能只记一行日志就放行。
    ///
    /// 与 `rollback_net` 的区别：忽略幂等门，并在两次 drain 之间留出调度
    /// 窗口，兜住启动线程在竞态中刚登记的路由。返回是否做了实际清理。
    pub fn force_cleanup(&self) -> bool {
        let mut did = false;
        // 先杀 tun2socks：让卡在 wait_adapter / 子进程相关调用里的启动线程尽快退出。
        if let Some(mut child) = self.inner.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
            did = true;
            logging::warn("强制清理：已终止 tun2socks 子进程");
        }
        for round in 0..2 {
            if rollback_net_forced(&self.inner) {
                did = true;
            }
            if round == 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        {
            let mut g = self.inner.state.lock().unwrap();
            if g.phase != Phase::Stopped {
                did = true;
            }
            g.phase = Phase::Stopped;
            g.if_index = None;
            g.tun_ip = None;
            g.luid = None;
            g.tun2socks_pid = None;
            g.nte_ctx = None;
            g.routes.clear();
        }
        if did {
            logging::error("已执行强制清理：请检查路由表与 HyperNet 适配器是否还有残留");
        }
        did
    }

    pub fn status(&self) -> TunnelStatus {
        let g = self.inner.state.lock().unwrap();
        let egress = g.proxy.as_ref().map(|p| {
            let busy = p.pool.scheduler().busy_snapshot();
            let health = p.pool.scheduler().health_snapshot();
            p.pool
                .adapters()
                .iter()
                .enumerate()
                .map(|(i, a)| hypernet_protocol::EgressHealthResult {
                    if_index: a.if_index,
                    name: a.name.clone(),
                    ipv4: a.ipv4.map(|v| v.to_string()),
                    busy: busy.get(i).copied().unwrap_or(0),
                    consec_fail: health.get(i).map(|h| h.consec_fail).unwrap_or(0),
                    cooling: health.get(i).map(|h| h.cooling).unwrap_or(false),
                    cooldown_left_ms: health.get(i).map(|h| h.cooldown_left_ms).unwrap_or(0),
                    bytes_per_sec: p.pool.throughput(i),
                    upload_bytes: p.pool.io_totals(i).0,
                    download_bytes: p.pool.io_totals(i).1,
                    rtt_ms: p.pool.quality().snapshot(i).map(|q| q.rtt_ms).unwrap_or(0.0),
                    loss_rate: p.pool.quality().snapshot(i).map(|q| q.loss_rate).unwrap_or(0.0),
                    health_score: p.pool.quality().snapshot(i).map(|q| q.health_score).unwrap_or(0.5),
                    confidence: p.pool.quality().snapshot(i).map(|q| q.confidence).unwrap_or(0.0),
                })
                .collect()
        });
        TunnelStatus {
            running: g.phase == Phase::Running,
            tun_name: g.tun_name.clone(),
            tun_ip: g.tun_ip,
            if_index: g.if_index,
            tun2socks_pid: g.tun2socks_pid,
            proxy_port: g.proxy.as_ref().map(|p| p.port),
            error: g.error.clone(),
            egress,
        }
    }

    /// 回滚网络配置（幂等）。
    fn rollback_net(&self) {
        rollback_net(&self.inner);
    }

    /// 停止出口健康探测线程（进程关闭时调用；代理本身保持运行以便复用）。
    pub fn stop_prober(&self) {
        let g = self.inner.state.lock().unwrap();
        if let Some(p) = g.proxy.as_ref() {
            p.prober_stop.store(true, Ordering::SeqCst);
            p.weighter_stop.store(true, Ordering::SeqCst);
        }
    }

    /// 代理是否在运行及其端口（应用加速统计的口径来源）。
    pub fn proxy_snapshot(&self) -> (bool, u16) {
        let g = self.inner.state.lock().unwrap();
        match g.proxy.as_ref() {
            Some(p) => (true, p.port),
            None => (false, 0),
        }
    }

    /// 各客户端进程经代理转发的累计字节（PID → 字节）。
    pub fn app_totals(&self) -> std::collections::HashMap<u32, u64> {
        let g = self.inner.state.lock().unwrap();
        g.proxy
            .as_ref()
            .map(|p| p.pool.app_totals())
            .unwrap_or_default()
    }

    /// 仅启动内置代理（E1 系统代理模式）：不创建 TUN、不修改路由。
    ///
    /// 与 TUN 模式共用预检：代理必须真的能 CONNECT 成功才对外宣告可用，
    /// 避免系统代理指向一个“能握手、不能转发”的端口。
    pub fn start_proxy(&self, if_indices: &[u32], port: u16) -> Result<ProxyStatus> {
        {
            let g = self.inner.state.lock().unwrap();
            if g.phase != Phase::Stopped {
                bail!("数据面运行中，代理随数据面管理；请先停止数据面");
            }
        }
        self.ensure_proxy(if_indices, port, false)?;
        match self.proxy_health_check(port) {
            ProxyHealth::Healthy => {}
            ProxyHealth::TargetUnreachable(e) => {
                logging::warn(format!("系统代理探测目标不可达（不阻断启用）: {e}"));
            }
            ProxyHealth::ProxyBroken(e) => {
                logging::warn(format!("系统代理预检失败，重建代理后重试: {e}"));
                self.ensure_proxy(if_indices, port, true)
                    .context("重建内置代理失败")?;
                match self.proxy_health_check(port) {
                    ProxyHealth::Healthy => {}
                    ProxyHealth::TargetUnreachable(e) => {
                        logging::warn(format!("重建后探测目标仍不可达（不阻断启用）: {e}"));
                    }
                    ProxyHealth::ProxyBroken(e) => {
                        self.stop_proxy_inner();
                        bail!("系统代理预检失败，拒绝启用（避免系统代理指向不可用端口）: {e}");
                    }
                }
            }
        }
        logging::info(format!("系统代理模式已启动 127.0.0.1:{port}"));
        Ok(self.proxy_status())
    }

    /// 数据面运行中在线更换出口子集（M-01）。
    ///
    /// 用户在设置页拨动链路开关时，`set_link_indices` 会重调 `TUNNEL_START`。
    /// 旧实现里 `start()` 对 `Phase::Running` 无条件拒绝，导致 TUN 模式下
    /// 链路勾选静默失效——"禁用 LAN"后下载仍绑 LAN。这里提供幂等的在线
    /// 重建路径：只重建内置代理池（ensure_proxy 会自动停旧池/启新池），
    /// 不触碰 tun2socks 子进程与系统路由，因此无需管理员、不会断网。
    /// watcher 每次按 port 快照 + CONNECT 探测，会自动跟随新池。
    ///
    /// 仅在 `Phase::Running` 可用；出口集合未变时 `ensure_proxy` 幂等返回。
    pub fn update_egress(&self, if_indices: &[u32], port: u16) -> Result<TunnelStatus> {
        {
            let g = self.inner.state.lock().unwrap();
            if g.phase != Phase::Running {
                bail!("数据面未运行，无法在线更换出口（请先启动数据面）");
            }
            if let Some(p) = &g.proxy {
                if p.port != port {
                    bail!(
                        "请求的代理端口 {port} 与运行中端口 {} 冲突，拒绝在线更换出口",
                        p.port
                    );
                }
            }
        }
        self.ensure_proxy(if_indices, port, false)?;
        Ok(self.status())
    }

    /// 停止内置代理（仅代理独立模式；数据面运行中需先停数据面）。
    pub fn stop_proxy(&self) -> Result<ProxyStatus> {
        {
            let g = self.inner.state.lock().unwrap();
            if g.phase != Phase::Stopped {
                bail!("数据面运行中，请先停止数据面再关闭代理");
            }
        }
        self.stop_proxy_inner();
        Ok(self.proxy_status())
    }

    /// 数据面（TUN/路由接管）是否处于运行态。
    ///
    /// 与 `proxy_status().running` 的区别：后者等价于「内置代理句柄存在」。
    /// `ensure_proxy` 在线重建出口池时会先 `take()` 旧句柄、bind 成功后
    /// 再发布新句柄，这段百毫秒窗口里 `proxy_status().running == false`
    /// 而本函数仍返回 `true`。download.start 必须用本函数区分
    /// 「重建中（可重试）」与「从未启动（兼容直连）」。
    pub fn data_plane_running(&self) -> bool {
        self.inner.state.lock().unwrap().phase == Phase::Running
    }

    /// 下载引擎可用的出口源 IP 列表（curl `--interface` 绑定用）。
    ///
    /// 仅在代理/数据面运行且有健康出口时返回 Some；排除处于冷却退避
    /// 的出口（连续失败健康归因），避免把分块绑到坏链路上。
    /// 空池或代理未启动返回 None——引擎回退直连（默认路由）。
    pub fn egress_source_ips(&self) -> Option<Vec<String>> {
        let g = self.inner.state.lock().unwrap();
        let proxy = g.proxy.as_ref()?;
        let health = proxy.pool.scheduler().health_snapshot();
        let ips: Vec<String> = proxy
            .pool
            .adapters()
            .iter()
            .enumerate()
            .filter(|(i, a)| {
                a.ipv4.is_some() && !health.get(*i).map(|h| h.cooling).unwrap_or(false)
            })
            .filter_map(|(_, a)| a.ipv4.map(|v| v.to_string()))
            .collect();
        if ips.is_empty() {
            None
        } else {
            Some(ips)
        }
    }

    /// 查询内置代理状态（代理独立模式与隧道模式共用）。
    pub fn proxy_status(&self) -> ProxyStatus {
        let g = self.inner.state.lock().unwrap();
        match g.proxy.as_ref() {
            Some(p) => {
                let busy = p.pool.scheduler().busy_snapshot();
                let health = p.pool.scheduler().health_snapshot();
                let egress = p
                    .pool
                    .adapters()
                    .iter()
                    .enumerate()
                    .map(|(i, a)| hypernet_protocol::EgressHealthResult {
                        if_index: a.if_index,
                        name: a.name.clone(),
                        ipv4: a.ipv4.map(|v| v.to_string()),
                        busy: busy.get(i).copied().unwrap_or(0),
                        consec_fail: health.get(i).map(|h| h.consec_fail).unwrap_or(0),
                        cooling: health.get(i).map(|h| h.cooling).unwrap_or(false),
                        cooldown_left_ms: health.get(i).map(|h| h.cooldown_left_ms).unwrap_or(0),
                        bytes_per_sec: p.pool.throughput(i),
                        upload_bytes: p.pool.io_totals(i).0,
                        download_bytes: p.pool.io_totals(i).1,
                        rtt_ms: p.pool.quality().snapshot(i).map(|q| q.rtt_ms).unwrap_or(0.0),
                        loss_rate: p.pool.quality().snapshot(i).map(|q| q.loss_rate).unwrap_or(0.0),
                        health_score: p.pool.quality().snapshot(i).map(|q| q.health_score).unwrap_or(0.5),
                        confidence: p.pool.quality().snapshot(i).map(|q| q.confidence).unwrap_or(0.0),
                    })
                    .collect();
                ProxyStatus {
                    running: true,
                    port: Some(p.port),
                    egress: Some(egress),
                }
            }
            None => ProxyStatus {
                running: false,
                port: None,
                egress: None,
            },
        }
    }

    fn stop_proxy_inner(&self) {
        if let Some(old) = self.inner.state.lock().unwrap().proxy.take() {
            old.accept_stop.store(true, Ordering::SeqCst);
            old.prober_stop.store(true, Ordering::SeqCst);
            old.weighter_stop.store(true, Ordering::SeqCst);
            drop(old.listener);
            std::thread::sleep(Duration::from_millis(100));
            logging::info("系统代理模式已停止");
        }
    }

    /// 通过本地代理做一次真实 SOCKS5 CONNECT 健康检查（不经过 TUN）。
    ///
    /// 这是启动预检与运行时看门狗的共同入口：只有代理真的能把 TCP
    /// 连接送出去，才允许安装 `/1` 路由。
    fn proxy_health_check(&self, port: u16) -> ProxyHealth {
        proxy_health_with_targets(port, &probe_targets(), Duration::from_secs(6))
    }

    /// 启动内置代理。
    ///
    /// 复用条件：端口与**出口集合**都未变。出口集合变了必须重建——
    /// 否则用户改链路配置后重启数据面，流量仍走旧出口（审查 H2）。
    /// `force=true` 用于预检失败后强制重建（代理实例可能已损坏）。
    fn ensure_proxy(&self, if_indices: &[u32], port: u16, force: bool) -> Result<()> {
        // HN-03：整个重建事务串行化。guard 覆盖到函数结束（含发布状态），
        // 保证并发链路切换按到达顺序依次生效，不会出现两个新池交错。
        let _reconfig = self.inner.reconfig.lock().unwrap();
        // 1. 判定复用 / 冲突 / 重建
        {
            let g = self.inner.state.lock().unwrap();
            if let Some(p) = &g.proxy {
                if p.port != port {
                    bail!("代理已在 {} 端口运行，与请求的 {port} 冲突", p.port);
                }
                if !force && p.if_indices == if_indices {
                    return Ok(());
                }
                // force，或端口同、出口不同 → 走下面的重建
            }
        }

        // 2. 先构造新出口池（N-15）：这是最常见的失败源（无效/已下线 if_index）。
        //    必须在停旧代理之前完成——否则重建失败会让原本可用的代理也没了，
        //    E1 模式直接失效且需人工重启。
        //    HN-06：继承旧池的应用字节计数器，切换出口不会让「应用加速」归零。
        let inherited_app_bytes = self
            .inner
            .state
            .lock()
            .unwrap()
            .proxy
            .as_ref()
            .map(|p| p.pool.app_bytes_handle());
        let pool = Arc::new(match inherited_app_bytes {
            Some(handle) => EgressPool::new_with_app_bytes(if_indices, handle)?,
            None => EgressPool::new(if_indices)?,
        });

        // 3. 停掉旧代理（若有）：停线程、关监听、清状态
        if let Some(old) = self.inner.state.lock().unwrap().proxy.take() {
            old.accept_stop.store(true, Ordering::SeqCst);
            old.prober_stop.store(true, Ordering::SeqCst);
            old.weighter_stop.store(true, Ordering::SeqCst);
            drop(old.listener); // 释放 Arc；accept 线程在退出循环时释放自己那份
            logging::info(if force {
                "代理预检失败，重建内置代理与调度状态"
            } else {
                "出口集合变更，重建内置代理与调度状态"
            });
            // 给 accept/prober/weighter 线程一点时间退出，避免端口半关状态
            std::thread::sleep(Duration::from_millis(100));
        }

        // 4. 创建新代理监听（pool 已就绪；同端口必须先停旧代理才能重新 bind）
        let listener = match TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)) {
            Ok(l) => Arc::new(l),
            Err(e) => {
                // 审查①：数据面运行中在线重建代理时，第 3 步已停掉旧监听；
                // bind 再失败，`/1` 路由仍指向已消失的代理端口 = 全机流量黑洞。
                // 立即走断网保险回滚（与 watcher 同路径），而不是把错误抛给
                // 上层后停留在 Running+无代理状态。
                let running = self.inner.state.lock().unwrap().phase == Phase::Running;
                if running {
                    fail_and_rollback(
                        &self.inner,
                        format!(
                            "运行中重建代理失败（127.0.0.1:{port} bind: {e}），已自动回滚退回直连"
                        ),
                    );
                }
                return Err(
                    anyhow::Error::new(e).context(format!("代理监听 127.0.0.1:{port} 失败"))
                );
            }
        };
        // 非阻塞轮询 accept：stop 置位后线程能在 20ms 内退出（阻塞式
        // accept 会让旧监听器在线程里卡到下一个连接进来才关）。
        listener
            .set_nonblocking(true)
            .context("代理监听器无法设为非阻塞")?;
        let accept_stop = Arc::new(AtomicBool::new(false));
        {
            let listener = listener.clone();
            let stop = accept_stop.clone();
            let pool_for_accept = pool.clone();
            std::thread::spawn(move || {
                let pool = pool_for_accept;
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((c, _)) => {
                            let pool = pool.clone();
                            std::thread::spawn(move || {
                                hypernet_proxy::detect_and_handle(c, pool)
                            });
                        }                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(e) => {
                            logging::warn(format!("代理 accept 失败: {e}"));
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
            });
        }

        // P1：冷却出口的主动探测线程（提前发现链路恢复，减少真实流量试探成本）
        let prober_stop = hypernet_proxy::HealthProber::spawn(pool.clone());
        // P1：容量估计自动权重线程（高负载吞吐观测 -> EMA -> SWRR 权重）
        let weighter_stop = hypernet_proxy::AutoWeighter::spawn(pool.clone());
        logging::info(format!(
            "内置代理已监听 127.0.0.1:{port}（出口 {:?}，探测/自动权重线程已启动）",
            if_indices
        ));
        let mut g = self.inner.state.lock().unwrap();
        g.proxy = Some(ProxyHandle {
            port,
            if_indices: if_indices.to_vec(),
            pool: pool.clone(),
            prober_stop,
            weighter_stop,
            accept_stop,
            listener,
        });
        Ok(())
    }
}

/// tun2socks 路径解析：显式指定 > 环境变量 > Core 同目录 > 默认用户路径。
///
/// 服务模式下显式路径必须指向 `tun2socks.exe` 且位于受控目录（复审 R7）：
/// 否则本地用户可借 RPC 让 LocalSystem 执行任意可执行文件。
fn resolve_tun2socks(explicit: Option<&str>, allow_user_path: bool) -> Result<String> {
    if let Some(p) = explicit {
        let path = std::path::Path::new(p);
        if !path.exists() {
            bail!("指定的 tun2socks 路径不存在: {p}");
        }
        if !is_tun2socks_name(path) {
            bail!("tun2socks 路径必须指向 tun2socks.exe: {p}");
        }
        if !allow_user_path && !is_trusted_tun2socks_dir(path) {
            bail!(
                "服务模式下 tun2socks 必须位于 Core 安装目录或 \
                 HYPERNET_TUN2SOCKS_DIR 指定的受控目录: {p}"
            );
        }
        return Ok(p.to_string());
    }
    if let Ok(p) = std::env::var("HYPERNET_TUN2SOCKS") {
        let path = std::path::Path::new(&p);
        if path.exists() && is_tun2socks_name(path) {
            // v4.82（R4-02）：环境变量入口必须与显式路径同等待遇。服务模式
            // 下若只校验「存在且叫 tun2socks.exe」，指向 %TEMP% 即可绕过
            // 受信目录约束（设置服务环境变量已需管理员，属纵深防御缺口）。
            if !allow_user_path && !is_trusted_tun2socks_dir(path) {
                logging::warn(format!(
                    "HYPERNET_TUN2SOCKS 指向非受信目录，服务模式拒绝: {p}（改用默认路径）"
                ));
            } else {
                return Ok(p);
            }
        } else {
            logging::warn(format!(
                "HYPERNET_TUN2SOCKS 指向的文件不存在或不是 tun2socks.exe: {p}，改用默认路径"
            ));
        }
    }
    // 安装包/构建产物同目录优先：服务模式下这是默认的受控位置
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("tun2socks.exe");
            if candidate.exists() {
                return Ok(candidate.to_string_lossy().into_owned());
            }
        }
    }
    let default = std::env::var("USERPROFILE")
        .map(|u| format!("{u}\\go\\bin\\tun2socks.exe"))
        .context("无法确定 %USERPROFILE%")?;
    if std::path::Path::new(&default).exists() {
        return Ok(default);
    }
    bail!(
        "找不到 tun2socks.exe。请把它放到 Core 同目录，或设置 \
         HYPERNET_TUN2SOCKS / HYPERNET_TUN2SOCKS_DIR"
    );
}

fn is_tun2socks_name(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("tun2socks.exe"))
        .unwrap_or(false)
}

fn path_eq(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// 路径是否位于 Core 同目录或 `HYPERNET_TUN2SOCKS_DIR` 列表中的受控目录。
fn is_trusted_tun2socks_dir(path: &std::path::Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(parent) = parent.canonicalize() else {
        return false;
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(dir) = dir.canonicalize() {
                if path_eq(&parent, &dir) {
                    return true;
                }
            }
        }
    }
    if let Ok(dirs) = std::env::var("HYPERNET_TUN2SOCKS_DIR") {
        for dir in dirs.split(';').map(str::trim).filter(|d| !d.is_empty()) {
            if let Ok(dir) = std::path::Path::new(dir).canonicalize() {
                if path_eq(&parent, &dir) {
                    return true;
                }
            }
        }
    }
    false
}

/// 轮询等待按名字找到适配器。超时列出 Wintun 候选辅助定位。
///
/// **精确匹配**（审查 MJ-6）：适配器名来自 RPC 参数，空字符串或宽松
/// `contains` 会命中枚举到的第一个任意网卡——随后 IP/`/1` 路由被配置到
/// 错误网卡，可能立即断网。tun2socks 创建的适配器名就是 `--device` 原名。
///
/// `cancel` 置位时立即返回，避免服务停止要等满 60s（复审 R4）。
fn wait_adapter(name: &str, timeout: Duration, cancel: &AtomicBool) -> Result<u32> {
    let started = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            bail!("数据面启动已取消");
        }
        if let Ok(list) = hypernet_nics::enumerate_adapters() {
            if let Some(a) = list
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name))
            {
                return Ok(a.if_index);
            }
        }
        if started.elapsed() > timeout {
            let cands: Vec<String> = hypernet_nics::enumerate_adapters()
                .unwrap_or_default()
                .into_iter()
                .filter(|a| {
                    let s = format!("{} {}", a.name, a.description).to_ascii_lowercase();
                    s.contains("wintun") || s.contains(name)
                })
                .map(|a| format!("{} (if={})", a.name, a.if_index))
                .collect();
            if cands.is_empty() {
                bail!("{timeout:?} 内未找到适配器 {name}，系统里也没有 Wintun 相关适配器");
            }
            bail!("{timeout:?} 内未找到 {name}；疑似候选: {}", cands.join(" | "));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// 加两条 `/1` 路由（on-link 优先，失败回退 TUN 自身 IP）。
///
/// 每条成功后立即回调 `register` 登记到回滚表（审查 MJ-4）：第二条失败时
/// 第一条已在登记表，`rollback_net` 能删干净——原来已加路由只存在于
/// 局部变量中，失败即丢失，残留路由会让整机流量被黑洞且无法自愈。
///
/// `cancel` 置位时立即中止，已登记的路由由调用方统一回滚（复审 R4）。
fn add_split_routes(
    luid: u64,
    tun_ip: Ipv4Addr,
    register: &dyn Fn(Ipv4Addr, u8, Ipv4Addr),
    cancel: &AtomicBool,
) -> Result<()> {
    for (dest, prefix) in route::split_default_routes() {
        if cancel.load(Ordering::SeqCst) {
            bail!("数据面启动已取消");
        }
        let mut chosen = None;
        let mut last_err = String::new();
        for hop in [Ipv4Addr::UNSPECIFIED, tun_ip] {
            for _ in 0..4u32 {
                if cancel.load(Ordering::SeqCst) {
                    bail!("数据面启动已取消");
                }
                match route2::add_route(luid, dest, prefix, hop, 1, route2::PROTO_NETMGMT) {
                    Ok(()) => {
                        chosen = Some(hop);
                        break;
                    }
                    Err(e) => {
                        last_err = format!("{e:#}");
                        std::thread::sleep(Duration::from_millis(300));
                    }
                }
            }
            if chosen.is_some() {
                break;
            }
        }
        let hop = chosen.ok_or_else(|| {
            anyhow::anyhow!("添加路由 {dest}/{prefix} 失败: {last_err}")
        })?;
        register(dest, prefix, hop);
        logging::info(format!(
            "路由 {dest}/{prefix} via {hop} luid=0x{luid:016x} 已添加"
        ));
    }
    Ok(())
}

/// 代理健康检查结果。
///
/// T-02：必须区分「本地代理坏了」与「探测目标不可达」。此前把两者都当作
/// 代理故障，禁 TCP/53 但 443 可用的网络会永久拒绝启动 E1/E2，并让运行中的
/// TUN 看门狗反复自动回滚。
#[derive(Debug, Clone)]
enum ProxyHealth {
    /// SOCKS5 CONNECT 成功，代理与出口均可用。
    Healthy,
    /// 代理握手成功但所有目标 CONNECT 失败：只说明目标不可达，不判代理损坏。
    TargetUnreachable(String),
    /// 连本地代理或 SOCKS5 握手失败：代理本身不可用。
    ProxyBroken(String),
}

/// 代理健康检查目标，可用 `HYPERNET_PROBE_TARGETS=ip:port,ip:port` 覆盖。
///
/// 默认同时包含 443 与 53：只放 53 会在禁 TCP/53 的公共网络上误判；
/// 只放 1.1.1.1:443 在部分网络不可达。任意一个成功即认为通路可用。
fn probe_targets() -> Vec<SocketAddrV4> {
    const DEFAULT: &[&str] = &[
        "223.5.5.5:443",
        "114.114.114.114:443",
        "223.5.5.5:53",
        "114.114.114.114:53",
    ];
    let configured = std::env::var("HYPERNET_PROBE_TARGETS").unwrap_or_default();
    parse_probe_targets(if configured.trim().is_empty() {
        DEFAULT.to_vec()
    } else {
        configured.split(',').collect()
    })
}

fn parse_probe_targets(raw: Vec<&str>) -> Vec<SocketAddrV4> {
    let mut out: Vec<SocketAddrV4> = raw
        .iter()
        .filter_map(|s| match s.trim().parse::<SocketAddrV4>() {
            Ok(v) => Some(v),
            Err(_) => {
                logging::warn(format!("忽略无效的 HYPERNET_PROBE_TARGETS 项: {s}"));
                None
            }
        })
        .collect();
    if out.is_empty() {
        out = ["223.5.5.5:443", "114.114.114.114:443", "223.5.5.5:53"]
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();
    }
    out
}

/// 通过 `127.0.0.1:port` 的 SOCKS5 代理对目标做一次完整 CONNECT，并分类失败原因。
fn proxy_health_with_targets(
    port: u16,
    targets: &[SocketAddrV4],
    timeout: Duration,
) -> ProxyHealth {
    use std::io::{Read, Write};

    let proxy = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let mut last_err = String::from("无探测目标");
    let mut handshake_ok = false;
    for target in targets {
        let mut stream = match TcpStream::connect_timeout(&proxy, timeout) {
            Ok(s) => s,
            Err(e) => {
                last_err = format!("连接本地代理失败: {e}");
                continue;
            }
        };
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        if stream.write_all(&[0x05, 0x01, 0x00]).is_err() {
            last_err = "写 SOCKS5 握手失败".into();
            continue;
        }
        let mut greeting = [0u8; 2];
        match stream.read_exact(&mut greeting) {
            Ok(()) if greeting == [0x05, 0x00] => handshake_ok = true,
            Ok(()) => {
                last_err = format!("SOCKS5 握手被拒: {greeting:?}");
                continue;
            }
            Err(e) => {
                last_err = format!("读 SOCKS5 握手失败: {e}");
                continue;
            }
        }

        let mut request = Vec::with_capacity(10);
        request.extend_from_slice(&[0x05, 0x01, 0x00, 0x01]);
        request.extend_from_slice(&target.ip().octets());
        request.extend_from_slice(&target.port().to_be_bytes());
        if stream.write_all(&request).is_err() {
            last_err = "写 CONNECT 请求失败".into();
            continue;
        }

        let mut reply = [0u8; 10];
        match stream.read_exact(&mut reply) {
            Ok(()) if reply[0] == 0x05 && reply[1] == 0x00 => return ProxyHealth::Healthy,
            Ok(()) => {
                last_err = format!("CONNECT 被拒: REP={}", reply[1]);
                continue;
            }
            Err(e) => {
                last_err = format!("读 CONNECT 应答失败: {e}");
                continue;
            }
        }
    }
    if handshake_ok {
        ProxyHealth::TargetUnreachable(last_err)
    } else {
        ProxyHealth::ProxyBroken(last_err)
    }
}

/// 兼容旧单测：任何失败都返回 Err，由调用方决定如何降级。
#[cfg(test)]
fn proxy_connect_check(
    port: u16,
    targets: &[SocketAddrV4],
    timeout: Duration,
) -> Result<()> {
    match proxy_health_with_targets(port, targets, timeout) {
        ProxyHealth::Healthy => Ok(()),
        ProxyHealth::TargetUnreachable(e) | ProxyHealth::ProxyBroken(e) => bail!("{e}"),
    }
}

/// 是否为 TUN 接管使用的两条 /1 分割路由（0.0.0.0/1 与 128.0.0.0/1）。
/// 孤儿清理只碰这两条：绝不按范围误删用户的其它路由。
fn is_tunnel_split_route(dest: Ipv4Addr, prefix: u8) -> bool {
    prefix == 1
        && (dest.is_unspecified() || dest == Ipv4Addr::new(128, 0, 0, 0))
}

/// 启动前清理上次异常退出遗留的 TUN 分割路由（v4.82 R4-01）。
///
/// 仅当同名适配器仍存在时执行；只删该适配器 LUID 上的 /1 路由。
/// 任何失败都只记日志——清理是尽力而为，不能阻断正常启动。
fn cleanup_orphan_tunnel_routes(tun_name: &str) {
    let Ok(list) = hypernet_nics::enumerate_adapters() else {
        return;
    };
    let Some(a) = list.iter().find(|a| a.name.eq_ignore_ascii_case(tun_name)) else {
        return;
    };
    let Ok(luid) = route::if_index_to_luid(a.if_index) else {
        return;
    };
    let Ok(routes) = route2::dump_routes() else {
        return;
    };
    let stale: Vec<(Ipv4Addr, u8, Ipv4Addr)> = routes
        .iter()
        .filter(|r| r.interface_luid == luid && is_tunnel_split_route(r.destination, r.prefix_length))
        .map(|r| (r.destination, r.prefix_length, r.next_hop))
        .collect();
    if stale.is_empty() {
        return;
    }
    logging::warn(format!(
        "发现上次遗留的 TUN 路由 {} 条（适配器 {tun_name}），启动前清理",
        stale.len()
    ));
    for (dest, prefix, hop) in stale {
        match route2::delete_route(luid, dest, prefix, hop, route2::PROTO_NETMGMT) {
            Ok(()) => logging::info(format!("已清理遗留路由 {dest}/{prefix}")),
            Err(e) => logging::warn(format!("清理遗留路由 {dest}/{prefix} 失败: {e}")),
        }
    }
}

/// 回滚网络配置（幂等，重复调用安全）。
fn rollback_net(inner: &Arc<Inner>) {
    if inner.net_rolled_back.swap(true, Ordering::SeqCst) {
        return;
    }
    rollback_net_drain(inner);
}

/// 强制回滚（v4.82 R4-01）：忽略 `net_rolled_back` 幂等门，按当前内存登记
/// 状态再清一遍。用于 stop() 在 Starting 阶段超时后的兜底——启动线程可能
/// 在常规回滚之后才登记/添加新路由，普通幂等回滚会直接跳过。
fn rollback_net_forced(inner: &Arc<Inner>) -> bool {
    inner.net_rolled_back.store(true, Ordering::SeqCst);
    rollback_net_drain(inner)
}

/// 真正执行撤销：撤销已登记的 IP 与路由，返回是否做了实际清理。
fn rollback_net_drain(inner: &Arc<Inner>) -> bool {
    let mut drained = false;
    let mut g = inner.state.lock().unwrap();
    if let Some(ctx) = g.nte_ctx.take() {
        drained = true;
        if let Err(e) = route::remove_ipv4(ctx) {
            logging::warn(format!("撤销 IP 失败 (ctx={ctx}): {e}"));
        } else {
            logging::info("IP 已撤销");
        }
    }
    let luid = g.luid;
    for (dest, prefix, hop) in g.routes.drain(..) {
        drained = true;
        let luid = match luid {
            Some(v) => v,
            None => {
                logging::warn(format!("无法删除路由 {dest}/{prefix}: LUID 未知"));
                continue;
            }
        };
        if let Err(e) = route2::delete_route(luid, dest, prefix, hop, route2::PROTO_NETMGMT) {
            logging::warn(format!("删除路由 {dest}/{prefix} 失败: {e}"));
        } else {
            logging::info(format!("路由 {dest}/{prefix} 已删除"));
        }
    }
    g.luid = None;
    drained
}

/// 监控线程：每秒轮询子进程；每 3s 检查适配器/路由/代理健康。
///
/// 任何一项连续 2 次失败都立即回滚网络并停止数据面——这是 TUN 全局
/// 接管场景的“断网保险”：代理一旦不能转发，/1 路由会把整机流量黑洞，
/// 必须在数秒内退回直连。
fn watcher(inner: Arc<Inner>, my_gen: u64) {
    let mut tick: u64 = 0;
    let mut health_failures: u32 = 0;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        // RISK-01：代次已变 = 本 watcher 所属实例已被 stop/重启取代，立即退出。
        // 必须先检查代次再检查 stop_requested：后者是共享标志，新实例 start
        // 会把它复位为 false，旧 watcher 会误判为"继续运行"。
        if inner.generation.load(Ordering::SeqCst) != my_gen {
            return;
        }
        if inner.stop_requested.load(Ordering::SeqCst) {
            return; // stop()/取消已接管
        }
        tick += 1;

        let exited = {
            let mut g = inner.child.lock().unwrap();
            match g.as_mut() {
                Some(c) => c.try_wait().ok().flatten(),
                None => return, // 已被 stop() 接管
            }
        };
        if let Some(status) = exited {
            if !inner.stop_requested.load(Ordering::SeqCst) {
                logging::error(format!("tun2socks 异常退出: {status}，自动回滚网络配置"));
                rollback_net(&inner);
                let mut g = inner.state.lock().unwrap();
                g.phase = Phase::Stopped;
                g.if_index = None;
                g.tun_ip = None;
                g.luid = None;
                g.tun2socks_pid = None;
                g.nte_ctx = None;
                g.routes.clear();
                g.error = Some(format!("tun2socks 意外退出: {status}"));
            }
            return;
        }

        if tick % 3 != 0 {
            continue;
        }

        // 快照后释放锁：健康检查可能耗时数秒（代理 CONNECT）
        let snapshot = {
            let g = inner.state.lock().unwrap();
            if g.phase != Phase::Running {
                return;
            }
            (
                g.if_index,
                g.tun_ip,
                g.luid,
                g.tun_name.clone(),
                g.routes.clone(),
                g.proxy.as_ref().map(|p| p.port),
            )
        };

        let mut failure: Option<String> = None;

        if let (Some(if_index), Some(tun_ip)) = (snapshot.0, snapshot.1) {
            if let Ok(adapters) = hypernet_nics::enumerate_adapters() {
                let healthy = adapters.iter().any(|a| {
                    a.if_index == if_index
                        && a.ipv4 == Some(tun_ip)
                        && a.dad_state == Some(4)
                });
                if !healthy {
                    failure = Some(format!(
                        "TUN 适配器 {if_index}（{tun_ip}）不存在或地址未就绪"
                    ));
                }
            }
            if failure.is_none() {
                if let Ok(routes) = route2::dump_routes() {
                    if let Some(luid) = snapshot.2 {
                        for (dest, prefix, _hop) in &snapshot.4 {
                            let found = routes.iter().any(|r| {
                                r.destination == *dest
                                    && r.prefix_length == *prefix
                                    && r.interface_luid == luid
                            });
                            if !found {
                                failure = Some(format!("路由 {dest}/{prefix} 丢失"));
                                break;
                            }
                        }
                    }
                }
            }
        }

        if failure.is_none() {
            match snapshot.5 {
                // 审查①：Running 数据面必有内置代理——/1 路由把全机流量送进
                // 它，缺失即黑洞。ensure_proxy 在线重建的瞬态窗口（约百毫秒）
                // 由下方 2 次累计机制容忍；持续缺失则回滚退回直连。
                None => {
                    failure = Some("数据面运行中但内置代理缺失".to_string());
                }
                Some(port) => {
                    match proxy_health_with_targets(port, &probe_targets(), Duration::from_secs(5)) {
                        ProxyHealth::Healthy => {}
                        // T-02：目标不可达不等于代理损坏，不累计健康失败、不回滚路由。
                        ProxyHealth::TargetUnreachable(e) => {
                            logging::warn(format!("探测目标不可达（忽略）: {e}"));
                        }
                        ProxyHealth::ProxyBroken(e) => {
                            failure = Some(format!("本地代理健康检查失败: {e}"));
                        }
                    }
                }
            }
        }

        match failure {
            None => {
                if health_failures > 0 {
                    logging::info("数据面健康检查恢复正常");
                }
                health_failures = 0;
            }
            Some(why) => {
                health_failures += 1;
                logging::warn(format!(
                    "数据面健康检查失败({health_failures}/2): {why}（tun={}）",
                    snapshot.3
                ));
                if health_failures >= 2 {
                    fail_and_rollback(
                        &inner,
                        format!("数据面健康检查失败，已自动回滚: {why}"),
                    );
                    return;
                }
            }
        }
    }
}

/// 看门狗失败时的紧急回滚：停路由、杀子进程、标记错误。
///
/// 与 `stop()` 共用回滚路径；若 `stop_requested` 已被置位（用户主动停止），
/// 直接返回，避免覆盖正常停止的状态。
fn fail_and_rollback(inner: &Arc<Inner>, reason: String) {
    if inner.stop_requested.swap(true, Ordering::SeqCst) {
        return;
    }
    logging::error(reason.clone());
    rollback_net(inner);
    if let Some(mut child) = inner.child.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let mut g = inner.state.lock().unwrap();
    g.phase = Phase::Stopped;
    g.if_index = None;
    g.tun_ip = None;
    g.luid = None;
    g.tun2socks_pid = None;
    g.nte_ctx = None;
    g.routes.clear();
    g.error = Some(reason);
}

/// 把 tun2socks 的 stderr 接进 Core 日志（带前缀，与 Core 自身日志区分）。
fn thread_read_stderr(stderr: std::process::ChildStderr) {
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            match line {
                Ok(l) => logging::info(format!("[tun2socks] {l}")),
                Err(_) => break,
            }
        }
        logging::info("[tun2socks] stderr 已结束");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orphan_cleanup_only_matches_tunnel_split_routes() {
        // v4.82（R4-01）：孤儿清理只允许命中 0.0.0.0/1 与 128.0.0.0/1。
        assert!(is_tunnel_split_route(std::net::Ipv4Addr::UNSPECIFIED, 1));
        assert!(is_tunnel_split_route(std::net::Ipv4Addr::new(128, 0, 0, 0), 1));
        // 不能误伤默认路由 / 其它前缀 / 正常网段
        assert!(!is_tunnel_split_route(std::net::Ipv4Addr::UNSPECIFIED, 0));
        assert!(!is_tunnel_split_route(std::net::Ipv4Addr::new(128, 0, 0, 0), 2));
        assert!(!is_tunnel_split_route(std::net::Ipv4Addr::new(192, 168, 1, 0), 24));
    }

    #[test]
    fn tun2socks_path_must_be_named_tun2socks_exe() {
        assert!(is_tun2socks_name(std::path::Path::new(
            r"C:\Tools\tun2socks.exe"
        )));
        assert!(is_tun2socks_name(std::path::Path::new(
            r"C:\Tools\TUN2SOCKS.EXE"
        )));
        assert!(!is_tun2socks_name(std::path::Path::new(
            r"C:\Windows\System32\cmd.exe"
        )));
        assert!(!is_tun2socks_name(std::path::Path::new(
            r"C:\Tools\tun2socks"
        )));
    }

    /// 启动一个最小 SOCKS5 服务端，CONNECT 应答由 `rep` 决定。
    fn mock_socks5(rep: u8) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut greeting = [0u8; 3];
            s.read_exact(&mut greeting).unwrap();
            s.write_all(&[0x05, 0x00]).unwrap();
            let mut head = [0u8; 4];
            s.read_exact(&mut head).unwrap();
            let mut addr = [0u8; 6]; // IPv4 + port
            s.read_exact(&mut addr).unwrap();
            let mut reply = vec![0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
            s.write_all(&mut reply).unwrap();
        });
        port
    }

    #[test]
    fn proxy_health_check_passes_when_connect_succeeds() {
        let port = mock_socks5(0x00);
        let targets = [SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 443)];
        assert!(proxy_connect_check(port, &targets, Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn proxy_health_check_fails_when_connect_rejected() {
        let port = mock_socks5(0x05);
        let targets = [SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 443)];
        assert!(proxy_connect_check(port, &targets, Duration::from_secs(2)).is_err());
    }

    #[test]
    fn connect_rejection_is_target_unreachable_not_proxy_broken() {
        let port = mock_socks5(0x05);
        let targets = [SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 443)];
        assert!(matches!(
            proxy_health_with_targets(port, &targets, Duration::from_secs(2)),
            ProxyHealth::TargetUnreachable(_)
        ));
    }

    #[test]
    fn probe_targets_default_covers_443_and_53() {
        let targets = parse_probe_targets(vec![]);
        assert!(targets.iter().any(|t| t.port() == 443));
        assert!(targets.iter().any(|t| t.port() == 53));
        let custom = parse_probe_targets(vec!["1.1.1.1:443", "bad-target"]);
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].port(), 443);
    }
}
