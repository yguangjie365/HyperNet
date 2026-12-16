//! 多出口「连接复用」快速路径（v4.79）。
//!
//! ## 为什么需要它
//!
//! 旧路径的每个分块都是一次独立的 `curl` 子进程调用，含完整的 DNS + TCP +
//! TLS 握手（实测约 1s）。2 MB 的块在 18 MB/s 下传输只有 0.13s——
//! **握手开销是传输时间的 8 倍**，表现为「下完一块顿一下」，平均速度只有
//! 峰值的 1/5。
//!
//! 主流实现（FluxDown / Mister Download Manager / aria2）都在进程内维持长
//! 连接：reqwest 的 `Client` 内置连接池，同一 Client 对同一 host 的多个
//! Range 请求会复用同一条 TCP（HTTP/1.1 keep-alive），只有首块付握手成本。
//!
//! ## 多出口如何聚合
//!
//! 多链路要求每个出口绑定不同的源 IP（`local_address`），而连接池是
//! Client 级的——因此**每个出口一个 Client**，各自维护独立的长连接池。
//! 分块仍放在共享队列里由 worker 竞争领取：快链路完成得快、领取得多，
//! 自然形成按实测吞吐的加权分配；每个出口第一个块预分配，保证每条链路
//! 都能立即参与（弱链路不会被强链路饿死）。
//!
//! 每个出口有独立的并发闸门与爬升控制器：4 条连接起步，实测增益才翻倍到
//! 8；限流/塌陷时单独回退，互不牵连。连接级连续失败 3 次判定出口死亡，
//! 其未完成块放回共享队列交给健康链路，避免每块白等超时。
//!
//! ## 其它强化（沿用 v4.78）
//!
//! 1. **完整浏览器上下文**：Referer / Cookie / 额外请求头 / 真实 UA 全部带入
//!    reqwest。只带 UA 时，遇到需要登录态或反爬校验的 CDN 会 403/挑战页。
//! 2. **逐块重试，不再一块失败就整体回退**：200（Range 被忽略）才整体回退；
//!    403/429/503 降并发后重试，传输错误重试；已完成块保留，由引擎只补剩余块。
//! 3. **缓冲写盘**：每 256 KiB 落盘一次，减少 Windows `WriteFile` 与进度锁开销。
//! 4. **每块单次 `block_on` 请求 + 流式读取**，避免逐 piece `block_on` 的调度开销。

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, IF_RANGE, RANGE, REFERER,
};

use crate::chunks::Chunk;
use crate::http::{is_hop_by_header, HttpError, RequestContext, BROWSER_UA};

/// 单块请求的总超时。与 curl 路径的 `--max-time` 对齐。
const BLOCK_TIMEOUT: Duration = Duration::from_secs(300);
/// 读取停滞超时：连续这么久没有新字节就重试，避免 WAF 挂死连接。
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// 建连超时，与 curl 的 `--connect-timeout 15` 对齐。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// **每个出口**的并发上限默认值（`HYPERNET_DL_WORKERS` 可覆盖，1..=32）。
const MAX_WORKERS: usize = 8;
/// 每个出口的起步并发：4 条连接，与 Chrome / Edge 并行下载的连接数量级一致。
/// 首窗只建立基线；只有实测增益才翻倍到 8，出现塌陷再回退到 4。
/// 不对 1→2→4 做逐级爬升——那会让 661 MB 级文件损失 3~4 MB/s 平均速度。
const INITIAL_WORKERS: usize = 4;
/// 并发爬升评估窗口。1 秒窗口在 30 MB/s 下已有 ~30 MB 样本，
/// 足以判断增益，同时让 4→8 的翻倍最多等 1 秒。
const RAMP_WINDOW: Duration = Duration::from_secs(1);
/// 单块最多尝试次数（含首次），**跨出口共享**计数。
const MAX_ATTEMPTS: u32 = 3;
/// 出口连续连接级失败达到该次数即判死，未完成块转交其它链路。
const EGRESS_DEAD_AFTER: u32 = 3;
/// 写盘缓冲：减少小写入与进度锁次数。
const WRITE_BUFFER: usize = 256 * 1024;

/// 快速路径的结果。
pub enum FastOutcome {
    /// 全部块完成。
    Done,
    /// 本路径不适用（服务端返回 200，Range 被忽略），调用方回退单流。
    NotApplicable(&'static str),
    /// 部分块已完成，剩余块交给 curl 路径；已完成块不重复下载。
    Partial {
        completed: Vec<usize>,
        reason: String,
    },
}

fn write_at(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    // 每个 worker 用独立句柄 + 显式偏移写入（pwrite 语义），避免共享文件
    // 偏移互相覆盖——与既有 worker 注释中的约束一致。
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        file.seek_write(buf, offset).map(|_| ())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_at(buf, offset).map(|_| ())
    }
}

/// 每个出口的并发上限：环境变量覆盖，默认 8，最多 32。
fn worker_cap(chunks: usize) -> usize {
    let want = std::env::var("HYPERNET_DL_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(MAX_WORKERS)
        .clamp(1, 32);
    want.min(chunks).max(1)
}

fn initial_workers(cap: usize, chunks: usize) -> usize {
    INITIAL_WORKERS.min(cap).min(chunks).max(1)
}

/// 并发闸门：限制同时进行的 worker 数，并支持运行时放大/收缩。
///
/// 先按 cap 创建线程，但初始只放行 initial 条；爬升窗口通过 `set_limit`
/// 放大，限流或崩塌时通过 `shrink`/`set_limit` 收缩。已经拿到许可的 worker
/// 会先把当前块做完，不会被强行中断。
struct Limiter {
    state: Mutex<LimiterState>,
    cv: Condvar,
}

struct LimiterState {
    limit: usize,
    active: usize,
    closed: bool,
}

/// worker 退出计数守卫：即使 panic/提前 return 也能让爬升控制器退出。
struct RemainingGuard(Arc<AtomicUsize>);

impl Drop for RemainingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Limiter {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(LimiterState {
                limit: limit.max(1),
                active: 0,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !state.closed && state.active >= state.limit {
            state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.closed {
            return false;
        }
        state.active += 1;
        true
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = state.active.saturating_sub(1);
        self.cv.notify_all();
    }

    fn set_limit(&self, limit: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.limit = limit.max(1);
        self.cv.notify_all();
    }

    fn shrink(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.limit = (state.limit / 2).max(1);
        self.cv.notify_all();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        self.cv.notify_all();
    }

    fn limit(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).limit
    }

    fn active(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).active
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChunkFailure {
    /// 服务端返回 200：Range 被忽略，整条快速路径不适用。
    RangeUnsupported,
    /// 限流/反爬状态码：降并发后重试。
    Throttled(u16),
    /// 传输层或可重试的服务端错误。
    Retryable(String),
    /// 链路级失败（建连失败/连接超时/传输中连接断开）。
    LinkFailed(String),
    /// 不可重试（416、路径/IO 等）。
    Fatal(String),
    /// 用户取消。
    Cancelled,
}

impl ChunkFailure {
    fn describe(&self) -> String {
        match self {
            Self::RangeUnsupported => "服务端返回 200（Range 被忽略）".to_string(),
            Self::Throttled(status) => format!("HTTP {status}（限流）"),
            Self::Retryable(reason) => reason.clone(),
            Self::LinkFailed(reason) => format!("链路失败: {reason}"),
            Self::Fatal(reason) => reason.clone(),
            Self::Cancelled => "已取消".to_string(),
        }
    }
}

/// 状态码分类（纯函数，便于单测）。206 由调用方单独处理。
fn classify_status(status: u16) -> ChunkFailure {
    match status {
        200 => ChunkFailure::RangeUnsupported,
        403 | 429 | 503 => ChunkFailure::Throttled(status),
        408 | 500 | 502 | 504 => ChunkFailure::Retryable(format!("HTTP {status}")),
        416 => ChunkFailure::Fatal("HTTP 416（Range 不可满足）".to_string()),
        s if (400..500).contains(&s) => ChunkFailure::Fatal(format!("HTTP {status}")),
        s if (500..600).contains(&s) => ChunkFailure::Retryable(format!("HTTP {status}")),
        _ => ChunkFailure::Retryable(format!("HTTP {status}")),
    }
}

fn build_headers(ctx: &RequestContext, url: &str) -> (HeaderMap, String) {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    if let Some(referrer) = ctx
        .referrer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(value) = HeaderValue::from_str(referrer) {
            headers.insert(REFERER, value);
        }
    }
    // 额外头：跳过 hop-by-hop 与 Cookie/UA/Range（这些由本模块统一处理）。
    for (name, value) in &ctx.for_url(url).headers {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty()
            || lower == "user-agent"
            || lower == "cookie"
            || is_hop_by_header(&lower)
        {
            continue;
        }
        let Ok(name) = HeaderName::from_bytes(lower.as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(value) else {
            continue;
        };
        headers.insert(name, value);
    }
    let ua = ctx
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(BROWSER_UA)
        .to_string();
    (headers, ua)
}

fn build_cookie_jar(ctx: &RequestContext, url: &str) -> Arc<reqwest::cookie::Jar> {
    let jar = Arc::new(reqwest::cookie::Jar::default());
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return jar;
    };
    for cookie in &ctx.for_url(url).cookies {
        if cookie.name.is_empty() {
            continue;
        }
        let value = format!("{}={}", cookie.name, cookie.value);
        jar.add_cookie_str(&value, &parsed);
    }
    jar
}

/// 为一个出口创建独立 Client：连接池按源 IP 隔离，互不串用。
fn build_client(
    local: Option<IpAddr>,
    headers: &HeaderMap,
    ua: &str,
    jar: &Arc<reqwest::cookie::Jar>,
    pool_cap: usize,
) -> Result<reqwest::Client, HttpError> {
    let mut builder = reqwest::Client::builder()
        // 刻意只用 HTTP/1.1：HTTP/2 会把多个分块复用到同一条 TCP，
        // 既失去"每 worker 一条真实连接"的并行度，也绕不开单连接限速。
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(60))
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(pool_cap.max(8))
        // v4.82（R4-04）：重定向逐跳过 URL 策略。旧实现交给 reqwest 自动跟随
        // 最多 5 跳，中间跳的 Location 从不经 check_url，可被 302 到环回/内网。
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("重定向次数超过上限");
            }
            match crate::policy::check_url(attempt.url().as_str()) {
                Ok(()) => attempt.follow(),
                Err(reason) => attempt.error(format!("重定向目标被安全策略拒绝: {reason}")),
            }
        }))
        .user_agent(ua)
        .default_headers(headers.clone())
        // 下载引擎是独立直连通道，必须忽略 HTTP_PROXY / 系统代理。
        .no_proxy()
        // 所有出口共享同一 Cookie Jar：任一链路收到的 Set-Cookie 对其它
        // 链路同样可见，避免会话被拆散导致部分请求 403。
        .cookie_provider(Arc::clone(jar));
    if let Some(ip) = local {
        builder = builder.local_address(Some(ip));
    }
    builder
        .build()
        .map_err(|e| HttpError::Io(format!("创建 HTTP 客户端失败: {e}")))
}

/// 下载一个块。返回值 `Err((failure, written))` 携带本次已写字节，
/// worker 会在重试前回滚 `downloaded` / 出口字节 / 该块的进度列。
///
/// 请求、流式读取与写盘全部放在一次 `block_on` 内完成：旧实现每个 piece
/// 调一次 `block_on`，16 MB 块会产生上千次 runtime 调度；合并后只在块边界
/// 进入 runtime，开销与块大小无关。
#[allow(clippy::too_many_arguments)]
fn fetch_chunk(
    rt: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    url: &str,
    chunk: &Chunk,
    file: &std::fs::File,
    downloaded: &AtomicU64,
    slot_bytes: &AtomicU64,
    progress: &Mutex<BTreeMap<String, Vec<u64>>>,
    ip_key: &str,
    n_chunks: usize,
    if_range: Option<&str>,
    cancel: &AtomicBool,
    stop: &AtomicBool,
) -> Result<(), (ChunkFailure, u64)> {
    if cancel.load(Ordering::Acquire) {
        return Err((ChunkFailure::Cancelled, 0));
    }
    if stop.load(Ordering::Acquire) {
        return Err((ChunkFailure::RangeUnsupported, 0));
    }

    let mut req = client
        .get(url)
        .header(RANGE, format!("bytes={}-{}", chunk.start, chunk.end));
    if let Some(value) = if_range {
        if let Ok(value) = HeaderValue::from_str(value) {
            req = req.header(IF_RANGE, value);
        }
    }

    rt.block_on(async {
        let resp = match tokio::time::timeout(BLOCK_TIMEOUT, req.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => {
                let msg = e.to_string();
                // 连接阶段失败（连不上/建连超时/绑定源地址失败）属于链路
                // 问题，累计到阈值后把出口判死；其余错误按普通可重试处理。
                let failure = if e.is_connect() || e.is_timeout() {
                    ChunkFailure::LinkFailed(msg)
                } else {
                    ChunkFailure::Retryable(msg)
                };
                return Err((failure, 0));
            }
            Err(_) => return Err((ChunkFailure::Retryable("请求超时".into()), 0)),
        };

        let status = resp.status();
        if status.as_u16() != 206 {
            return Err((classify_status(status.as_u16()), 0));
        }

        let mut written: u64 = 0;
        let mut buf: Vec<u8> = Vec::with_capacity(WRITE_BUFFER);
        let mut stream = resp.bytes_stream();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err((ChunkFailure::Cancelled, written));
            }
            if stop.load(Ordering::Acquire) {
                return Err((ChunkFailure::RangeUnsupported, written));
            }
            let next = tokio::time::timeout(STALL_TIMEOUT, stream.next()).await;
            match next {
                Ok(Some(Ok(piece))) => {
                    if piece.is_empty() {
                        continue;
                    }
                    buf.extend_from_slice(&piece);
                    if buf.len() >= WRITE_BUFFER {
                        flush(
                            file,
                            &mut buf,
                            &mut written,
                            chunk,
                            downloaded,
                            slot_bytes,
                            progress,
                            ip_key,
                            n_chunks,
                        )
                        .map_err(|e| (ChunkFailure::Fatal(e.to_string()), written))?;
                    }
                }
                Ok(Some(Err(e))) => {
                    return Err((
                        ChunkFailure::LinkFailed(format!("块读取失败: {e}")),
                        written,
                    ));
                }
                Ok(None) => break,
                Err(_) => {
                    return Err((ChunkFailure::Retryable("块读取停滞超时".into()), written));
                }
            }
        }
        flush(
            file,
            &mut buf,
            &mut written,
            chunk,
            downloaded,
            slot_bytes,
            progress,
            ip_key,
            n_chunks,
        )
        .map_err(|e| (ChunkFailure::Fatal(e.to_string()), written))?;

        if written != chunk.len() {
            return Err((
                ChunkFailure::Retryable(format!(
                    "块字节数不符: 期望 {} 实得 {written}",
                    chunk.len()
                )),
                written,
            ));
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn flush(
    file: &std::fs::File,
    buf: &mut Vec<u8>,
    written: &mut u64,
    chunk: &Chunk,
    downloaded: &AtomicU64,
    slot_bytes: &AtomicU64,
    progress: &Mutex<BTreeMap<String, Vec<u64>>>,
    ip_key: &str,
    n_chunks: usize,
) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    // 审查④：个别服务器对 Range 请求回 206，实际 body 却超出块边界
    //（Content-Range 与 body 长度不符）。写盘与计数必须 clamp 到本块
    // 尾部——多写的字节会覆盖**下一块**的盘上区域（邻块已完成时无人
    // 重写，静默损坏），也会让 downloaded 虚增。多余字节直接丢弃；
    // 短读仍由 fetch_chunk 末尾的 written != chunk.len() 检查兜底重试。
    let n = buf.len().min(chunk.len().saturating_sub(*written) as usize);
    if n == 0 {
        buf.clear();
        return Ok(());
    }
    write_at(file, &buf[..n], chunk.start + *written)?;
    *written += n as u64;
    downloaded.fetch_add(n as u64, Ordering::AcqRel);
    slot_bytes.fetch_add(n as u64, Ordering::AcqRel);
    if let Ok(mut pg) = progress.lock() {
        let col = pg
            .entry(ip_key.to_string())
            .or_insert_with(|| vec![0; n_chunks]);
        if chunk.index < col.len() {
            col[chunk.index] = *written;
        }
    }
    buf.clear();
    Ok(())
}

/// 一个出口的运行时状态：独立 Client、并发闸门、字节计数与死亡标记。
struct Slot {
    /// 进度表键 / 日志标识；空串表示默认路由直连。
    ip_key: String,
    client: reqwest::Client,
    limiter: Arc<Limiter>,
    /// 本出口已交付字节，供独立爬升控制器测量。
    bytes: AtomicU64,
    /// 连续链路级失败次数；成功一次即清零。
    link_fails: AtomicU32,
    dead: AtomicBool,
    /// 预分配给本出口的首块，保证每条链路都能立即参与。
    seed: Mutex<Option<usize>>,
}

impl Slot {
    /// 日志用的出口显示名：空串键表示默认路由直连。
    fn label(&self) -> &str {
        if self.ip_key.is_empty() {
            "直连"
        } else {
            self.ip_key.as_str()
        }
    }
}

/// 每个出口独立的爬升/回退状态。
struct SlotRamp {
    last_at: Instant,
    last_bytes: u64,
    window_start: Instant,
    prev_bps: f64,
    baseline_bps: Option<f64>,
    prev_limit: usize,
    frozen: bool,
}

impl SlotRamp {
    fn new(initial: usize) -> Self {
        let now = Instant::now();
        Self {
            last_at: now,
            last_bytes: 0,
            window_start: now,
            prev_bps: 0.0,
            baseline_bps: None,
            prev_limit: initial,
            frozen: false,
        }
    }
}

/// 把尚未被取走的预分配块放回共享队列（出口判死/worker 提前退出时）。
fn requeue_seed(slot: &Slot, queue: &Mutex<Vec<usize>>) {
    if let Ok(mut seed) = slot.seed.lock() {
        if let Some(idx) = seed.take() {
            queue.lock().unwrap_or_else(|e| e.into_inner()).push(idx);
        }
    }
}

fn set_first_err(first_err: &Mutex<Option<String>>, reason: String) {
    let mut slot = first_err.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(reason);
    }
}

/// 用 reqwest + 每出口独立连接池下载全部分块。
///
/// `egress` 为空时走默认路由（不绑定源地址）；否则每个 IP 一个 Client，
/// 分块从共享队列竞争领取，预分配首块保证每条链路参与。
#[allow(clippy::too_many_arguments)]
pub fn run_ranged_pooled(
    url: &str,
    chunks: &[Chunk],
    part_path: &Path,
    cancel: &Arc<AtomicBool>,
    downloaded: &Arc<AtomicU64>,
    egress: &[String],
    progress: &Arc<Mutex<BTreeMap<String, Vec<u64>>>>,
    resume_set: &HashSet<usize>,
    if_range: Option<&str>,
    ctx: &RequestContext,
) -> Result<FastOutcome, HttpError> {
    if chunks.is_empty() {
        return Ok(FastOutcome::Done);
    }

    // 过滤空白项：空列表 = 默认路由直连。
    let egress_list: Vec<String> = egress
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let local_ips: Vec<Option<IpAddr>> = if egress_list.is_empty() {
        vec![None]
    } else {
        let mut out = Vec::with_capacity(egress_list.len());
        for raw in &egress_list {
            match raw.parse::<IpAddr>() {
                Ok(ip) => out.push(Some(ip)),
                // 出口地址无法解析时整条快速路径退出，交回 curl：在没有
                // 可靠源地址的情况下静默改用默认路由会造成归属错误。
                Err(_) => return Err(HttpError::Io(format!("连接复用出口地址无法解析: {raw}"))),
            }
        }
        out
    };
    let ip_keys: Vec<String> = if egress_list.is_empty() {
        vec![String::new()]
    } else {
        egress_list
    };
    let n_slots = local_ips.len();

    let to_download = chunks
        .iter()
        .filter(|c| !resume_set.contains(&c.index))
        .count();
    if to_download == 0 {
        return Ok(FastOutcome::Done);
    }

    let per_slot_cap = worker_cap(chunks.len());
    let per_slot_initial = initial_workers(per_slot_cap, to_download);
    // 线程数按实际待下块数收敛：只有 1 块时不必为每个出口拉起 8 条空线程。
    let workers_per_slot = per_slot_cap.min(to_download.max(1)).min(chunks.len());
    let total_workers = workers_per_slot * n_slots;
    crate::log(format!(
        "连接复用路径：出口 {n_slots}（{}），块数 {}，每出口并发上限 {per_slot_cap}，起步 {per_slot_initial}",
        if ip_keys[0].is_empty() {
            "直连".to_string()
        } else {
            ip_keys.join(", ")
        },
        chunks.len()
    ));

    let (headers, ua) = build_headers(ctx, url);
    // 所有 Client 共享同一 Cookie Jar，登录态/挑战 Cookie 跨链路一致。
    let jar = build_cookie_jar(ctx, url);

    let mut slots: Vec<Arc<Slot>> = Vec::with_capacity(n_slots);
    for (i, local) in local_ips.iter().enumerate() {
        let client = build_client(*local, &headers, &ua, &jar, per_slot_cap)?;
        slots.push(Arc::new(Slot {
            ip_key: ip_keys[i].clone(),
            client,
            limiter: Arc::new(Limiter::new(per_slot_initial)),
            bytes: AtomicU64::new(0),
            link_fails: AtomicU32::new(0),
            dead: AtomicBool::new(false),
            seed: Mutex::new(None),
        }));
    }

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads((total_workers / 4).clamp(2, 8))
            .enable_all()
            .build()
            .map_err(|e| HttpError::Io(format!("创建下载运行时失败: {e}")))?,
    );

    // 预分配首块：每个出口至少一块，避免共享队列被单一快链路瞬间抽空，
    // 慢链路只拿到空队列直接退出（多链路聚合失去意义）。
    let mut seeds: Vec<Option<usize>> = vec![None; n_slots];
    let mut rest: Vec<usize> = Vec::new();
    let mut cursor = 0usize;
    for chunk in chunks {
        if resume_set.contains(&chunk.index) {
            continue;
        }
        if cursor < n_slots {
            seeds[cursor] = Some(chunk.index);
            cursor += 1;
        } else {
            rest.push(chunk.index);
        }
    }
    for (slot, seed) in slots.iter().zip(seeds) {
        *slot.seed.lock().unwrap_or_else(|e| e.into_inner()) = seed;
    }

    let queue: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(rest));
    let chunks = Arc::new(chunks.to_vec());
    let finished: Arc<Vec<AtomicBool>> =
        Arc::new((0..chunks.len()).map(|_| AtomicBool::new(false)).collect());
    // 每块跨出口共享的尝试次数：失败块放回队列换一条链路，但总次数有上限，
    // 避免单块在「队列↔worker」之间无限循环。
    let attempts: Arc<Vec<AtomicU32>> =
        Arc::new((0..chunks.len()).map(|_| AtomicU32::new(0)).collect());
    let fatal = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let remaining = Arc::new(AtomicUsize::new(total_workers));
    let resume = Arc::new(resume_set.clone());
    let if_range = if_range.map(str::to_string);

    let mut handles = Vec::with_capacity(total_workers);
    for slot in &slots {
        for _ in 0..workers_per_slot {
            let slot = Arc::clone(slot);
            let rt = Arc::clone(&rt);
            let queue = Arc::clone(&queue);
            let finished = Arc::clone(&finished);
            let attempts = Arc::clone(&attempts);
            let fatal = Arc::clone(&fatal);
            let stop = Arc::clone(&stop);
            let first_err = Arc::clone(&first_err);
            let remaining = Arc::clone(&remaining);
            let resume = Arc::clone(&resume);
            let chunks = Arc::clone(&chunks);
            let cancel = Arc::clone(cancel);
            let downloaded = Arc::clone(downloaded);
            let progress = Arc::clone(progress);
            let part_path = PathBuf::from(part_path);
            let url = url.to_string();
            let if_range = if_range.clone();
            let n_chunks = chunks.len();

            let handle = std::thread::spawn(move || {
                let _guard = RemainingGuard(Arc::clone(&remaining));
                let file = match std::fs::OpenOptions::new().write(true).open(&part_path) {
                    Ok(f) => f,
                    Err(e) => {
                        set_first_err(&first_err, format!("打开分块写盘句柄失败: {e}"));
                        fatal.store(true, Ordering::Release);
                        return;
                    }
                };

                loop {
                    if cancel.load(Ordering::Acquire)
                        || stop.load(Ordering::Acquire)
                        || fatal.load(Ordering::Acquire)
                    {
                        break;
                    }
                    if slot.dead.load(Ordering::Acquire) {
                        requeue_seed(&slot, &queue);
                        break;
                    }
                    if !slot.limiter.acquire() {
                        break;
                    }
                    if slot.dead.load(Ordering::Acquire) {
                        slot.limiter.release();
                        requeue_seed(&slot, &queue);
                        break;
                    }
                    // 先取本出口的预分配块，再竞争共享队列。
                    let next = {
                        let mut seed = slot.seed.lock().unwrap_or_else(|e| e.into_inner());
                        match seed.take() {
                            Some(idx) => Some(idx),
                            None => queue.lock().unwrap_or_else(|e| e.into_inner()).pop(),
                        }
                    };
                    let Some(idx) = next else {
                        slot.limiter.release();
                        break;
                    };
                    if resume.contains(&idx) || finished[idx].load(Ordering::Acquire) {
                        slot.limiter.release();
                        continue;
                    }

                    let chunk = &chunks[idx];
                    let outcome = fetch_chunk(
                        &rt,
                        &slot.client,
                        &url,
                        chunk,
                        &file,
                        &downloaded,
                        &slot.bytes,
                        &progress,
                        &slot.ip_key,
                        n_chunks,
                        if_range.as_deref(),
                        &cancel,
                        &stop,
                    );
                    slot.limiter.release();

                    let failure = match outcome {
                        Ok(()) => {
                            // 成功即证明本链路可用：连续失败计数清零。
                            slot.link_fails.store(0, Ordering::Release);
                            finished[idx].store(true, Ordering::Release);
                            None
                        }
                        Err((failure, written)) => {
                            rollback_chunk(
                                &downloaded,
                                &slot.bytes,
                                &progress,
                                &slot.ip_key,
                                idx,
                                written,
                            );
                            Some(failure)
                        }
                    };
                    let Some(failure) = failure else {
                        if slot.dead.load(Ordering::Acquire) {
                            break;
                        }
                        continue;
                    };

                    // 全局终止类失败：立即退出，不再重试/回队。
                    match &failure {
                        ChunkFailure::Cancelled => {
                            cancel.store(true, Ordering::Release);
                            break;
                        }
                        ChunkFailure::RangeUnsupported => {
                            stop.store(true, Ordering::Release);
                            break;
                        }
                        ChunkFailure::Fatal(reason) => {
                            // v4.82（R4-03）：Fatal 名为全局终止，旧实现只让当前
                            // worker break，其余 worker 会继续取块/请求/写盘。
                            // 置共享 fatal，主循环 100ms 内唤醒并关闭所有闸门。
                            set_first_err(&first_err, reason.clone());
                            fatal.store(true, Ordering::Release);
                            break;
                        }
                        ChunkFailure::Throttled(status) => {
                            // 限流只影响本出口：单独收缩，其它链路不受牵连。
                            slot.limiter.shrink();
                            crate::log(format!(
                                "连接复用出口 {} 块 {idx} 被限流（HTTP {status}），并发降到 {}",
                                slot.label(),
                                slot.limiter.limit()
                            ));
                        }
                        ChunkFailure::LinkFailed(reason) => {
                            let fails = slot
                                .link_fails
                                .fetch_add(1, Ordering::AcqRel)
                                .saturating_add(1);
                            crate::log(format!(
                                "连接复用出口 {} 块 {idx} 链路失败（{reason}），连续 {fails} 次",
                                slot.label()
                            ));
                            if fails >= EGRESS_DEAD_AFTER {
                                slot.dead.store(true, Ordering::Release);
                                slot.limiter.close();
                                crate::log(format!(
                                    "连接复用出口 {} 连续 {fails} 次链路失败，判定不可用，未完成块转交其它链路",
                                    slot.label()
                                ));
                            }
                        }
                        ChunkFailure::Retryable(reason) => {
                            crate::log(format!(
                                "连接复用出口 {} 块 {idx} 失败（{reason}），重试",
                                slot.label()
                            ));
                        }
                    }

                    let tries = attempts[idx].fetch_add(1, Ordering::AcqRel) + 1;
                    if tries >= MAX_ATTEMPTS {
                        set_first_err(
                            &first_err,
                            format!(
                                "出口 {} 的块 {idx} 重试 {MAX_ATTEMPTS} 次后仍未完成（{}）",
                                slot.label(),
                                failure.describe()
                            ),
                        );
                        if slot.dead.load(Ordering::Acquire) {
                            break;
                        }
                        continue;
                    }
                    // 失败块放回共享队列：由其它（或本）出口重新领取，
                    // 避免一块失败就整体作废。已写字节已回滚。
                    queue.lock().unwrap_or_else(|e| e.into_inner()).push(idx);
                    thread::sleep(Duration::from_millis(100 * tries as u64));
                    if slot.dead.load(Ordering::Acquire) {
                        break;
                    }
                }
            });
            handles.push(handle);
        }
    }

    // 每出口独立的并发爬升/回退控制器：首个窗口建立基线，之后只有实测
    // 增益才翻倍；吞吐跌破基线或出现塌陷时回退。慢链路不会被快链路拖累。
    let mut ramps: Vec<SlotRamp> = (0..n_slots)
        .map(|_| SlotRamp::new(per_slot_initial))
        .collect();
    while remaining.load(Ordering::Acquire) > 0 {
        // 100ms 粒度轮询：小文件下载完成时最多多等 100ms，而不是一个完整窗口。
        std::thread::sleep(Duration::from_millis(100));
        if cancel.load(Ordering::Acquire)
            || fatal.load(Ordering::Acquire)
            || stop.load(Ordering::Acquire)
        {
            // 唤醒阻塞在闸门上的 worker，避免取消/终止时等满一个请求超时。
            for slot in &slots {
                slot.limiter.close();
            }
            break;
        }
        if remaining.load(Ordering::Acquire) == 0 {
            break;
        }

        // 全局剩余工作量不超过总并发容量时，不需要再爬升。
        let queue_len = queue.lock().unwrap_or_else(|e| e.into_inner()).len();
        let active_total: usize = slots.iter().map(|s| s.limiter.active()).sum();
        let limit_total: usize = slots.iter().map(|s| s.limiter.limit()).sum();
        if queue_len + active_total <= limit_total {
            continue;
        }

        for (i, slot) in slots.iter().enumerate() {
            if slot.dead.load(Ordering::Acquire) {
                continue;
            }
            if ramps[i].window_start.elapsed() < RAMP_WINDOW {
                continue;
            }
            let now = Instant::now();
            let bytes = slot.bytes.load(Ordering::Acquire);
            let dt = now
                .duration_since(ramps[i].last_at)
                .as_secs_f64()
                .max(0.001);
            let bps = bytes.saturating_sub(ramps[i].last_bytes) as f64 / dt;
            ramps[i].last_at = now;
            ramps[i].last_bytes = bytes;
            ramps[i].window_start = now;

            if ramps[i].frozen {
                ramps[i].prev_bps = bps;
                continue;
            }
            // 首窗没有有效样本（建连/重定向/服务端慢），跳过本窗口；
            // 不能把 0 写进 baseline，否则后续窗口永远无法建立有效基线。
            if bps <= 0.0 {
                ramps[i].prev_bps = bps;
                continue;
            }
            let baseline = match ramps[i].baseline_bps {
                Some(v) => v,
                None => {
                    ramps[i].baseline_bps = Some(bps);
                    ramps[i].prev_bps = bps;
                    crate::log(format!(
                        "连接复用出口 {} 建立 {per_slot_initial} 连接基线 {:.1} MB/s",
                        slot.label(),
                        bps / 1_048_576.0
                    ));
                    continue;
                }
            };

            let current = slot.limiter.limit();
            if bps < baseline * 0.9 && current > per_slot_initial {
                slot.limiter.set_limit(per_slot_initial);
                ramps[i].frozen = true;
                crate::log(format!(
                    "连接复用出口 {} 并发回退 {current}→{per_slot_initial}（{:.1} MB/s 低于基线 {:.1} MB/s）",
                    slot.label(),
                    bps / 1_048_576.0,
                    baseline / 1_048_576.0
                ));
            } else if bps > ramps[i].prev_bps * 1.1 && current < per_slot_cap {
                let next = (current * 2).min(per_slot_cap);
                if next > current {
                    ramps[i].prev_limit = current;
                    slot.limiter.set_limit(next);
                    crate::log(format!(
                        "连接复用出口 {} 并发爬升 {current}→{next}（{:.1}→{:.1} MB/s）",
                        slot.label(),
                        ramps[i].prev_bps / 1_048_576.0,
                        bps / 1_048_576.0
                    ));
                } else {
                    ramps[i].frozen = true;
                }
            } else if bps < ramps[i].prev_bps * 0.5 && current > ramps[i].prev_limit {
                slot.limiter.set_limit(ramps[i].prev_limit);
                ramps[i].frozen = true;
                crate::log(format!(
                    "连接复用出口 {} 并发回退 {current}→{}（吞吐 {:.1}→{:.1} MB/s，判定塌陷）",
                    slot.label(),
                    ramps[i].prev_limit,
                    ramps[i].prev_bps / 1_048_576.0,
                    bps / 1_048_576.0
                ));
            } else {
                ramps[i].frozen = true;
                crate::log(format!(
                    "连接复用出口 {} 并发冻结在 {current}（增益不足，{:.1}→{:.1} MB/s）",
                    slot.label(),
                    ramps[i].prev_bps / 1_048_576.0,
                    bps / 1_048_576.0
                ));
            }
            ramps[i].prev_bps = bps;
        }
    }

    for slot in &slots {
        slot.limiter.close();
    }
    for handle in handles {
        let _ = handle.join();
    }

    if cancel.load(Ordering::Acquire) {
        return Err(HttpError::Cancelled);
    }

    let completed: Vec<usize> = (0..chunks.len())
        .filter(|&i| finished[i].load(Ordering::Acquire))
        .collect();
    let total_done = completed.len()
        + resume
            .iter()
            .filter(|i| **i < chunks.len() && !finished[**i].load(Ordering::Acquire))
            .count();
    if total_done >= chunks.len() {
        return Ok(FastOutcome::Done);
    }
    if stop.load(Ordering::Acquire) {
        return Ok(FastOutcome::NotApplicable(
            "服务端对 Range 请求返回 200（不支持分块或触发挑战页）",
        ));
    }
    let reason = first_err
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| format!("{} 块未完成", chunks.len() - total_done));
    if completed.is_empty() {
        return Err(HttpError::Io(reason));
    }
    Ok(FastOutcome::Partial { completed, reason })
}

fn rollback_chunk(
    downloaded: &AtomicU64,
    slot_bytes: &AtomicU64,
    progress: &Mutex<BTreeMap<String, Vec<u64>>>,
    ip_key: &str,
    idx: usize,
    written: u64,
) {
    if written == 0 {
        return;
    }
    downloaded.fetch_sub(written, Ordering::AcqRel);
    slot_bytes.fetch_sub(written, Ordering::AcqRel);
    if let Ok(mut pg) = progress.lock() {
        if let Some(col) = pg.get_mut(ip_key) {
            if idx < col.len() {
                col[idx] = 0;
            }
        }
    }
}

/// 是否启用池化快速路径。
///
/// 环境变量 `HYPERNET_DL_POOLED=0` 可强制回到旧 curl 路径，用于 A/B 对比
/// 「连接复用」与「每块新建连接」的真实差异（Core 进程继承环境变量）。
pub fn pooled_enabled() -> bool {
    match std::env::var("HYPERNET_DL_POOLED") {
        Ok(v) => !v.trim().eq_ignore_ascii_case("0"),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type PooledRunResult = (
        FastOutcome,
        Arc<AtomicU64>,
        Arc<Mutex<BTreeMap<String, Vec<u64>>>>,
    );
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    /// 极简 Range 服务器：统计 accept 次数，支持 keep-alive 多请求。
    fn spawn_range_server(data: Arc<Vec<u8>>, accepts: Arc<AtomicUsize>, fail_first: usize) -> u16 {
        spawn_range_server_with_fail(data, accepts, fail_first, None)
    }

    /// 同上，并可让某个起始偏移的块**始终**返回 503（用于 Partial 测试）。
    fn spawn_range_server_with_fail(
        data: Arc<Vec<u8>>,
        accepts: Arc<AtomicUsize>,
        fail_first: usize,
        fail_start: Option<usize>,
    ) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let hits = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                accepts.fetch_add(1, Ordering::SeqCst);
                // 每个连接独立线程：多个 worker 会并发建连，串行处理会让
                // 后面的连接堵在 backlog 里，表现为下载卡死。
                let data = Arc::clone(&data);
                let hits = Arc::clone(&hits);
                std::thread::spawn(move || {
                    // 同一连接上处理多个请求（HTTP/1.1 keep-alive）。
                    loop {
                        let mut buf = [0u8; 4096];
                        let n = match s.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        let req = String::from_utf8_lossy(&buf[..n]).to_string();
                        let Some((start, end)) = parse_range(&req, data.len()) else {
                            let _ = s.write_all(
                                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n",
                            );
                            break;
                        };
                        let hit = hits.fetch_add(1, Ordering::SeqCst);
                        let forced = fail_start == Some(start);
                        if forced || (fail_first > 0 && hit == 0) {
                            let _ = s.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
                            );
                            continue;
                        }
                        let body = &data[start..=end];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
                             Content-Range: bytes {}-{}/{}\r\nConnection: keep-alive\r\n\r\n",
                            body.len(),
                            start,
                            end,
                            data.len()
                        );
                        if s.write_all(head.as_bytes()).is_err() || s.write_all(body).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        port
    }

    fn parse_range(req: &str, total: usize) -> Option<(usize, usize)> {
        for line in req.lines() {
            let lower = line.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("range: bytes=") {
                let (a, b) = rest.split_once('-')?;
                let start: usize = a.trim().parse().ok()?;
                let end: usize = if b.trim().is_empty() {
                    total - 1
                } else {
                    b.trim().parse().ok()?
                };
                return Some((start, end.min(total - 1)));
            }
        }
        None
    }

    fn run_pooled_with_egress(
        port: u16,
        chunks: &[Chunk],
        part: &Path,
        resume: &HashSet<usize>,
        egress: &[String],
    ) -> PooledRunResult {
        let cancel = Arc::new(AtomicBool::new(false));
        let downloaded = Arc::new(AtomicU64::new(0));
        let progress = Arc::new(Mutex::new(BTreeMap::<String, Vec<u64>>::new()));
        let out = run_ranged_pooled(
            &format!("http://127.0.0.1:{port}/f.bin"),
            chunks,
            part,
            &cancel,
            &downloaded,
            egress,
            &progress,
            resume,
            None,
            &RequestContext::default(),
        )
        .expect("download should succeed");
        (out, downloaded, progress)
    }

    fn run_pooled(
        port: u16,
        chunks: &[Chunk],
        part: &Path,
        resume: &HashSet<usize>,
    ) -> FastOutcome {
        run_pooled_with_egress(port, chunks, part, resume, &[]).0
    }

    /// 核心验证：**块数多于 worker 数时，TCP 连接被复用而非每块重建**，
    /// 且落盘内容与源逐字节一致。
    #[test]
    fn pooled_download_reuses_tcp_connections() {
        const CHUNK: usize = 256 * 1024;
        const N: usize = 16; // 16 块 × 256KB = 4MB
        let data: Vec<u8> = (0..CHUNK * N).map(|i| (i % 251) as u8).collect();
        let data = Arc::new(data);
        let accepts = Arc::new(AtomicUsize::new(0));
        let port = spawn_range_server(Arc::clone(&data), Arc::clone(&accepts), 0);
        let chunks: Vec<Chunk> = (0..N)
            .map(|i| Chunk {
                index: i,
                start: (i * CHUNK) as u64,
                end: ((i + 1) * CHUNK - 1) as u64,
            })
            .collect();

        let dir = std::env::temp_dir().join(format!("hn-fastpath-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let part = dir.join("t.part");
        let f = std::fs::File::create(&part).expect("create");
        f.set_len((CHUNK * N) as u64).expect("set_len");
        drop(f);

        let out = run_pooled(port, &chunks, &part, &HashSet::new());
        assert!(matches!(out, FastOutcome::Done), "应走完全部块");

        let got = std::fs::read(&part).expect("read");
        assert_eq!(got.len(), data.len());
        assert!(got == *data, "落盘内容必须与源一致");

        let n_accept = accepts.load(Ordering::SeqCst);
        assert!(
            n_accept < N,
            "连接必须被复用：16 块却 accept 了 {n_accept} 次（旧 curl 路径为 16 次）"
        );
        println!("accept={n_accept}（块数 {N}）——连接复用生效");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v4.79：多出口时每个出口一个独立 Client，分块按竞争队列分配，
    /// 每条链路都有贡献，且各 Client 内部仍复用连接。
    #[test]
    fn pooled_multi_egress_distributes_and_reuses() {
        const CHUNK: usize = 256 * 1024;
        const N: usize = 16;
        let data: Vec<u8> = (0..CHUNK * N).map(|i| (i % 241) as u8).collect();
        let data = Arc::new(data);
        let accepts = Arc::new(AtomicUsize::new(0));
        let port = spawn_range_server(Arc::clone(&data), Arc::clone(&accepts), 0);
        let chunks: Vec<Chunk> = (0..N)
            .map(|i| Chunk {
                index: i,
                start: (i * CHUNK) as u64,
                end: ((i + 1) * CHUNK - 1) as u64,
            })
            .collect();

        let dir = std::env::temp_dir().join(format!("hn-fastpath-multi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let part = dir.join("t.part");
        let f = std::fs::File::create(&part).expect("create");
        f.set_len((CHUNK * N) as u64).expect("set_len");
        drop(f);

        // Windows 上整个 127.0.0.0/8 都是回环地址，可用两个源地址模拟
        // 两条真实链路（同一服务器、不同源 IP = 不同出口绑定）。
        let egress = vec!["127.0.0.1".to_string(), "127.0.0.2".to_string()];
        let (out, downloaded, progress) =
            run_pooled_with_egress(port, &chunks, &part, &HashSet::new(), &egress);
        assert!(matches!(out, FastOutcome::Done), "多出口应完成全部块");
        assert_eq!(downloaded.load(Ordering::Acquire), data.len() as u64);

        let got = std::fs::read(&part).expect("read");
        assert!(got == *data, "多出口并发写盘后内容必须与源一致");

        let pg = progress.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(pg.len(), 2, "两个出口都应写入进度: {pg:?}");
        for (ip, column) in pg.iter() {
            assert!(
                column.iter().sum::<u64>() > 0,
                "出口 {ip} 应至少完成一个分块"
            );
        }
        let total: u64 = pg.values().flat_map(|c| c.iter().copied()).sum();
        assert_eq!(total, data.len() as u64, "每出口进度之和必须等于文件大小");

        let n_accept = accepts.load(Ordering::SeqCst);
        assert!(
            n_accept < N,
            "两个 Client 各自复用连接：16 块应少于 16 次 accept，实际 {n_accept}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 单块首次 503 必须重试，而不是让整条路径失败。
    #[test]
    fn retries_transient_status_without_aborting() {
        const CHUNK: usize = 128 * 1024;
        const N: usize = 4;
        let data: Vec<u8> = (0..CHUNK * N).map(|i| (i % 239) as u8).collect();
        let data = Arc::new(data);
        let accepts = Arc::new(AtomicUsize::new(0));
        let port = spawn_range_server(Arc::clone(&data), Arc::clone(&accepts), 1);
        let chunks: Vec<Chunk> = (0..N)
            .map(|i| Chunk {
                index: i,
                start: (i * CHUNK) as u64,
                end: ((i + 1) * CHUNK - 1) as u64,
            })
            .collect();

        let dir = std::env::temp_dir().join(format!("hn-fastpath-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let part = dir.join("t.part");
        let f = std::fs::File::create(&part).expect("create");
        f.set_len((CHUNK * N) as u64).expect("set_len");
        drop(f);

        let out = run_pooled(port, &chunks, &part, &HashSet::new());
        assert!(matches!(out, FastOutcome::Done), "503 应被重试");
        let got = std::fs::read(&part).expect("read");
        assert!(got == *data);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 单块持续 503 时，其它块必须保留为 Partial，而不是整条路径失败。
    #[test]
    fn persistent_chunk_failure_returns_partial() {
        const CHUNK: usize = 128 * 1024;
        const N: usize = 4;
        let data: Vec<u8> = (0..CHUNK * N).map(|i| (i % 237) as u8).collect();
        let data = Arc::new(data);
        let accepts = Arc::new(AtomicUsize::new(0));
        let port =
            spawn_range_server_with_fail(Arc::clone(&data), Arc::clone(&accepts), 0, Some(CHUNK));
        let chunks: Vec<Chunk> = (0..N)
            .map(|i| Chunk {
                index: i,
                start: (i * CHUNK) as u64,
                end: ((i + 1) * CHUNK - 1) as u64,
            })
            .collect();

        let dir = std::env::temp_dir().join(format!("hn-fastpath-partial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let part = dir.join("t.part");
        let f = std::fs::File::create(&part).expect("create");
        f.set_len((CHUNK * N) as u64).expect("set_len");
        drop(f);

        let out = run_pooled(port, &chunks, &part, &HashSet::new());
        let completed = match out {
            FastOutcome::Partial { completed, .. } => completed,
            _ => panic!("应返回 Partial"),
        };
        assert_eq!(completed.len(), N - 1);
        assert!(!completed.contains(&1), "持续失败的块不能计入完成");

        let got = std::fs::read(&part).expect("read");
        assert_eq!(&got[0..CHUNK], &data[0..CHUNK]);
        assert_eq!(&got[2 * CHUNK..], &data[2 * CHUNK..]);
        assert!(got[CHUNK..2 * CHUNK].iter().all(|b| *b == 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_classification_keeps_range_unsupported_separate() {
        assert_eq!(classify_status(200), ChunkFailure::RangeUnsupported);
        assert_eq!(classify_status(403), ChunkFailure::Throttled(403));
        assert_eq!(classify_status(429), ChunkFailure::Throttled(429));
        assert_eq!(classify_status(503), ChunkFailure::Throttled(503));
        assert!(matches!(classify_status(416), ChunkFailure::Fatal(_)));
        assert!(matches!(classify_status(500), ChunkFailure::Retryable(_)));
    }

    #[test]
    fn limiter_clamps_and_shrinks() {
        let limiter = Limiter::new(4);
        assert_eq!(limiter.limit(), 4);
        limiter.shrink();
        assert_eq!(limiter.limit(), 2);
        limiter.shrink();
        assert_eq!(limiter.limit(), 1);
        limiter.shrink();
        assert_eq!(limiter.limit(), 1);
        limiter.set_limit(8);
        assert_eq!(limiter.limit(), 8);
    }

    /// 预分配块必须保证每条出口都有活可干；判死出口的种子块要回队，
    /// 不能随线程退出而丢失。
    #[test]
    fn seed_chunks_are_requeued_when_slot_dies() {
        let slot = Slot {
            ip_key: "127.0.0.9".to_string(),
            // Client 构建需要有效 TLS 后端；这里只测队列逻辑，构造一个
            // 不发起请求的默认 Client 即可。
            client: reqwest::Client::new(),
            limiter: Arc::new(Limiter::new(1)),
            bytes: AtomicU64::new(0),
            link_fails: AtomicU32::new(0),
            dead: AtomicBool::new(true),
            seed: Mutex::new(Some(7)),
        };
        let queue = Mutex::new(Vec::new());
        requeue_seed(&slot, &queue);
        assert_eq!(*queue.lock().unwrap(), vec![7]);
        assert!(slot.seed.lock().unwrap().is_none());
    }

    /// 审查④：服务器 206 但 body 超过块长时，flush 不得把字节写出块边界。
    #[test]
    fn flush_clamps_to_chunk_end() {
        let dir = std::env::temp_dir().join(format!("hn-fastpath-flush-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let part = dir.join("t.part");
        let f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .truncate(true)
            .open(&part)
            .expect("open");

        // 块 [0,3] 共 4 字节；flush 收到 8 字节缓冲（模拟超长 body）。
        let chunk = Chunk {
            index: 0,
            start: 0,
            end: 3,
        };
        let downloaded = AtomicU64::new(0);
        let slot_bytes = AtomicU64::new(0);
        let progress = Mutex::new(BTreeMap::new());
        let mut written: u64 = 0;
        let mut buf: Vec<u8> = vec![9, 8, 7, 6, 5, 4, 3, 2];

        flush(
            &f,
            &mut buf,
            &mut written,
            &chunk,
            &downloaded,
            &slot_bytes,
            &progress,
            "",
            1,
        )
        .expect("flush");

        assert_eq!(written, chunk.len(), "只应计入块内字节");
        assert_eq!(downloaded.load(Ordering::SeqCst), chunk.len());
        assert!(buf.is_empty(), "多余字节应被丢弃");

        let mut f = f;
        use std::io::Seek;
        f.seek(std::io::SeekFrom::Start(0)).unwrap();
        let mut got = vec![0u8; chunk.len() as usize];
        f.read_exact(&mut got).expect("read");
        assert_eq!(&got[..], &[9, 8, 7, 6], "块内字节按序写入");
        assert_eq!(f.metadata().unwrap().len(), chunk.len(), "块外区域不得被触碰");

        // 块已写满后再 flush：全部丢弃，不得 panic 或写出边界。
        let mut extra = vec![1u8, 1, 1];
        flush(
            &f,
            &mut extra,
            &mut written,
            &chunk,
            &downloaded,
            &slot_bytes,
            &progress,
            "",
            1,
        )
        .expect("flush 溢出部分");
        assert_eq!(written, chunk.len());
        assert_eq!(downloaded.load(Ordering::SeqCst), chunk.len());
        assert_eq!(
            f.metadata().unwrap().len(),
            chunk.len(),
            "溢出 flush 不得扩出块边界"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
