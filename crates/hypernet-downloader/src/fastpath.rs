//! 单链路「连接复用」快速路径（v4.78 强化）。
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
//! ## 与 v4.76 PoC 的差异
//!
//! 1. **完整浏览器上下文**：Referer / Cookie / 额外请求头 / 真实 UA 全部带入
//!    reqwest。旧实现只带 UA，遇到需要登录态或反爬校验的 CDN 会 403/挑战页。
//! 2. **逐块重试，不再一块失败就整体回退**：200（Range 被忽略）才整体回退；
//!    403/429/503 降并发后重试，传输错误重试；已完成块保留，由引擎只补剩余块。
//! 3. **动态并发**：从 4 条连接起步，按吞吐增益翻倍，吞吐崩塌时回滚；遇到
//!    限流状态立即减半。对应 FluxDown 的 ramp / collapse 保护。
//! 4. **缓冲写盘**：每 256 KiB 落盘一次，减少 Windows `WriteFile` 与进度锁开销。
//! 5. **每块单次 `block_on` 请求 + 流式读取**，避免逐 piece `block_on` 的调度开销。
//!
//! ## 为什么只做单链路
//!
//! 多链路要求**每个出口绑定不同的源 IP**（`local_address`），而连接池是
//! Client 级的——多出口 = 多 Client = 多套池。先证明「单出口连接复用确实
//! 有效」，再处理多 Client 的复杂度。

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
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
/// 并发上限默认值（`HYPERNET_DL_WORKERS` 可覆盖，1..=32）。
const MAX_WORKERS: usize = 8;
/// 起步并发：4 条连接，与 Chrome / Edge 并行下载的连接数量级一致。
/// 首窗只建立基线；只有实测增益才翻倍到 8，出现塌陷再回退到 4。
/// 不对 1→2→4 做逐级爬升——那会让 661 MB 级文件损失 3~4 MB/s 平均速度。
const INITIAL_WORKERS: usize = 4;
/// 并发爬升评估窗口。1 秒窗口在 30 MB/s 下已有 ~30 MB 样本，
/// 足以判断增益，同时把 1→2→4→8 的爬升压缩到约 3 秒。
const RAMP_WINDOW: Duration = Duration::from_secs(1);
/// 单块最多尝试次数（含首次）。
const MAX_ATTEMPTS: u32 = 3;
/// 写盘缓冲：减少小写入与进度锁次数。
const WRITE_BUFFER: usize = 256 * 1024;

/// 单链路快速路径的结果。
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

/// 实际并发上限：环境变量覆盖，默认 8，最多 32。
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
    /// 不可重试（416、路径/IO 等）。
    Fatal(String),
    /// 用户取消。
    Cancelled,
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
        let _ = jar.add_cookie_str(&value, &parsed);
    }
    jar
}

/// 下载一个块。返回值 `Err((failure, written))` 携带本次已写字节，
/// worker 会在重试前回滚 `downloaded` 与该块的进度列。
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
            Ok(Err(e)) => return Err((ChunkFailure::Retryable(e.to_string()), 0)),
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
                            progress,
                            ip_key,
                            n_chunks,
                        )
                        .map_err(|e| (ChunkFailure::Fatal(e.to_string()), written))?;
                    }
                }
                Ok(Some(Err(e))) => {
                    return Err((ChunkFailure::Retryable(format!("块读取失败: {e}")), written));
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
    progress: &Mutex<BTreeMap<String, Vec<u64>>>,
    ip_key: &str,
    n_chunks: usize,
) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    write_at(file, buf, chunk.start + *written)?;
    *written += buf.len() as u64;
    downloaded.fetch_add(buf.len() as u64, Ordering::AcqRel);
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

/// 用 reqwest + 连接池下载全部分块（**仅限单出口**）。
///
/// `egress_ip` 为空时走默认路由（不绑定源地址）。
#[allow(clippy::too_many_arguments)]
pub fn run_ranged_pooled(
    url: &str,
    chunks: &[Chunk],
    part_path: &Path,
    cancel: &Arc<AtomicBool>,
    downloaded: &Arc<AtomicU64>,
    egress_ip: Option<&str>,
    progress: &Arc<Mutex<BTreeMap<String, Vec<u64>>>>,
    resume_set: &HashSet<usize>,
    if_range: Option<&str>,
    ctx: &RequestContext,
) -> Result<FastOutcome, HttpError> {
    if chunks.is_empty() {
        return Ok(FastOutcome::Done);
    }

    let cap = worker_cap(chunks.len());
    let initial = initial_workers(cap, chunks.len());
    crate::log(format!(
        "连接复用路径：块数 {}，并发上限 {cap}，起步 {initial}",
        chunks.len()
    ));
    let ip_key = egress_ip.unwrap_or("").to_string();
    let local: Option<IpAddr> = egress_ip.and_then(|s| s.trim().parse().ok());

    let (headers, ua) = build_headers(ctx, url);
    let jar = build_cookie_jar(ctx, url);
    let mut builder = reqwest::Client::builder()
        // 刻意只用 HTTP/1.1：HTTP/2 会把多个分块复用到同一条 TCP，
        // 既失去"每 worker 一条真实连接"的并行度，也绕不开单连接限速。
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(60))
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(cap.max(8))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(ua)
        .default_headers(headers)
        // 下载引擎是独立直连通道，必须忽略 HTTP_PROXY / 系统代理。
        .no_proxy()
        .cookie_provider(jar);
    if let Some(ip) = local {
        builder = builder.local_address(Some(ip));
    }
    let client = builder
        .build()
        .map_err(|e| HttpError::Io(format!("创建 HTTP 客户端失败: {e}")))?;

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads((cap / 2).clamp(2, 4))
            .enable_all()
            .build()
            .map_err(|e| HttpError::Io(format!("创建下载运行时失败: {e}")))?,
    );

    let queue: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(
        chunks
            .iter()
            .map(|c| c.index)
            .filter(|i| !resume_set.contains(i))
            .collect(),
    ));
    let chunks = Arc::new(chunks.to_vec());
    let limiter = Arc::new(Limiter::new(initial));
    let finished: Arc<Vec<AtomicBool>> =
        Arc::new((0..chunks.len()).map(|_| AtomicBool::new(false)).collect());
    let fatal = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let remaining = Arc::new(AtomicUsize::new(cap));
    let resume = Arc::new(resume_set.clone());
    let if_range = if_range.map(str::to_string);

    let mut handles = Vec::with_capacity(cap);
    for _ in 0..cap {
        let client = client.clone();
        let rt = Arc::clone(&rt);
        let queue = Arc::clone(&queue);
        let limiter = Arc::clone(&limiter);
        let finished = Arc::clone(&finished);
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
        let ip_key = ip_key.clone();
        let if_range = if_range.clone();
        let n_chunks = chunks.len();

        let handle = std::thread::spawn(move || {
            let _guard = RemainingGuard(Arc::clone(&remaining));
            let file = match std::fs::OpenOptions::new().write(true).open(&part_path) {
                Ok(f) => f,
                Err(e) => {
                    *first_err.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(format!("打开分块写盘句柄失败: {e}"));
                    fatal.store(true, Ordering::Release);
                    limiter.close();
                    return;
                }
            };

            loop {
                if cancel.load(Ordering::Acquire) || fatal.load(Ordering::Acquire) {
                    break;
                }
                if !limiter.acquire() {
                    break;
                }
                let next = {
                    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                    q.pop()
                };
                let Some(idx) = next else {
                    limiter.release();
                    break;
                };
                if resume.contains(&idx) || finished[idx].load(Ordering::Acquire) {
                    limiter.release();
                    continue;
                }

                let chunk = &chunks[idx];
                let mut done = false;
                for attempt in 1..=MAX_ATTEMPTS {
                    if cancel.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
                        break;
                    }
                    match fetch_chunk(
                        &rt,
                        &client,
                        &url,
                        chunk,
                        &file,
                        &downloaded,
                        &progress,
                        &ip_key,
                        n_chunks,
                        if_range.as_deref(),
                        &cancel,
                        &stop,
                    ) {
                        Ok(()) => {
                            finished[idx].store(true, Ordering::Release);
                            done = true;
                            break;
                        }
                        Err((ChunkFailure::Cancelled, written)) => {
                            rollback_chunk(&downloaded, &progress, &ip_key, idx, written);
                            cancel.store(true, Ordering::Release);
                            break;
                        }
                        Err((ChunkFailure::RangeUnsupported, written)) => {
                            rollback_chunk(&downloaded, &progress, &ip_key, idx, written);
                            stop.store(true, Ordering::Release);
                            limiter.close();
                            break;
                        }
                        Err((ChunkFailure::Fatal(reason), written)) => {
                            rollback_chunk(&downloaded, &progress, &ip_key, idx, written);
                            let mut slot = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            if slot.is_none() {
                                *slot = Some(reason);
                            }
                            break;
                        }
                        Err((ChunkFailure::Throttled(status), written)) => {
                            rollback_chunk(&downloaded, &progress, &ip_key, idx, written);
                            // 限流：立即收缩并发，再退避重试该块。
                            limiter.shrink();
                            crate::log(format!(
                                "连接复用块 {idx} 被限流（HTTP {status}，第 {attempt} 次），并发降到 {}",
                                limiter.limit()
                            ));
                            std::thread::sleep(Duration::from_millis(200 * attempt as u64));
                        }
                        Err((ChunkFailure::Retryable(reason), written)) => {
                            rollback_chunk(&downloaded, &progress, &ip_key, idx, written);
                            crate::log(format!(
                                "连接复用块 {idx} 第 {attempt} 次失败（{reason}），重试"
                            ));
                            std::thread::sleep(Duration::from_millis(200 * attempt as u64));
                        }
                    }
                }
                limiter.release();
                if !done && !cancel.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                    let mut slot = first_err.lock().unwrap_or_else(|e| e.into_inner());
                    if slot.is_none() {
                        *slot = Some(format!("块 {idx} 重试 {MAX_ATTEMPTS} 次后仍未完成"));
                    }
                }
                if stop.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        handles.push(handle);
    }

    // 并发爬升/回退控制器：首个窗口建立 4 连接基线，之后只有实测增益
    // 才翻倍；吞吐跌破基线或出现塌陷时回退。
    let mut last_at = Instant::now();
    let mut last_bytes = downloaded.load(Ordering::Acquire);
    let mut prev_bps = 0.0f64;
    let mut baseline_bps: Option<f64> = None;
    let mut prev_limit = initial;
    let mut frozen = false;
    let mut window_start = Instant::now();
    while remaining.load(Ordering::Acquire) > 0 {
        // 100ms 粒度轮询：小文件下载完成时最多多等 100ms，而不是一个完整窗口。
        std::thread::sleep(Duration::from_millis(100));
        if remaining.load(Ordering::Acquire) == 0 || fatal.load(Ordering::Acquire) {
            break;
        }
        if window_start.elapsed() < RAMP_WINDOW {
            continue;
        }
        let now = Instant::now();
        let bytes = downloaded.load(Ordering::Acquire);
        let dt = now.duration_since(last_at).as_secs_f64().max(0.001);
        let bps = (bytes.saturating_sub(last_bytes)) as f64 / dt;
        last_at = now;
        last_bytes = bytes;
        window_start = now;

        let current = limiter.limit();
        let active = limiter.active();
        let pending = {
            let q = queue.lock().unwrap_or_else(|e| e.into_inner());
            q.len() + active
        };
        if pending <= current || frozen {
            prev_bps = bps;
            continue;
        }

        let baseline = *baseline_bps.get_or_insert(bps);
        if baseline <= 0.0 {
            // 首窗没有有效样本（建连/重定向/服务端慢），下一窗再评估。
            prev_bps = bps;
            continue;
        }
        if bps > 0.0 && bps < baseline * 0.9 && current > INITIAL_WORKERS {
            limiter.set_limit(INITIAL_WORKERS);
            frozen = true;
            crate::log(format!(
                "连接复用并发回退 {current}→{INITIAL_WORKERS}（{:.1} MB/s 低于 {INITIAL_WORKERS} 连接基线 {:.1} MB/s）",
                bps / 1_048_576.0,
                baseline / 1_048_576.0
            ));
        } else if prev_bps == 0.0 {
            // 首窗：4 条连接只建立基线，不立即翻倍。
            crate::log(format!(
                "连接复用 {INITIAL_WORKERS} 连接基线 {:.1} MB/s",
                baseline / 1_048_576.0
            ));
        } else if bps > prev_bps * 1.1 {
            let next = (current * 2).min(cap);
            if next > current {
                prev_limit = current;
                limiter.set_limit(next);
                crate::log(format!(
                    "连接复用并发爬升 {current}→{next}（{:.1}→{:.1} MB/s）",
                    prev_bps / 1_048_576.0,
                    bps / 1_048_576.0
                ));
            } else {
                frozen = true;
            }
        } else if bps < prev_bps * 0.5 && current > prev_limit {
            limiter.set_limit(prev_limit);
            frozen = true;
            crate::log(format!(
                "连接复用并发回退 {current}→{prev_limit}（吞吐 {:.1}→{:.1} MB/s，判定塌陷）",
                prev_bps / 1_048_576.0,
                bps / 1_048_576.0
            ));
        } else {
            frozen = true;
            crate::log(format!(
                "连接复用并发冻结在 {current}（增益不足，{:.1}→{:.1} MB/s）",
                prev_bps / 1_048_576.0,
                bps / 1_048_576.0
            ));
        }
        prev_bps = bps;
    }

    limiter.close();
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
    progress: &Mutex<BTreeMap<String, Vec<u64>>>,
    ip_key: &str,
    idx: usize,
    written: u64,
) {
    if written == 0 {
        return;
    }
    downloaded.fetch_sub(written, Ordering::AcqRel);
    if let Ok(mut pg) = progress.lock() {
        if let Some(col) = pg.get_mut(ip_key) {
            if idx < col.len() {
                col[idx] = 0;
            }
        }
    }
}

/// 供调试：确认本路径会启用（当前仅单出口）。
pub fn supports_single_egress(egress_len: usize) -> bool {
    egress_len <= 1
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

    fn run_pooled(
        port: u16,
        chunks: &[Chunk],
        part: &Path,
        resume: &HashSet<usize>,
    ) -> FastOutcome {
        let cancel = Arc::new(AtomicBool::new(false));
        let downloaded = Arc::new(AtomicU64::new(0));
        let progress = Arc::new(Mutex::new(BTreeMap::<String, Vec<u64>>::new()));
        run_ranged_pooled(
            &format!("http://127.0.0.1:{port}/f.bin"),
            chunks,
            part,
            &cancel,
            &downloaded,
            None,
            &progress,
            resume,
            None,
            &RequestContext::default(),
        )
        .expect("download should succeed")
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
}
