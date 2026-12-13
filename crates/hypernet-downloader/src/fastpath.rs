//! 单链路「连接复用」快速路径（v4.76 PoC）。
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
//! ## 为什么只做单链路
//!
//! 多链路要求**每个出口绑定不同的源 IP**（`local_address`），而连接池是
//! Client 级的——多出口 = 多 Client = 多套池。先证明「单出口连接复用确实
//! 有效」，再处理多 Client 的复杂度。
//!
//! ## 失败即回退
//!
//! 本路径任何失败（不支持 Range、需要 Cookie、TLS 被中间人拦、超时）都返回
//! `Ok(false)` 或错误，由调用方回退到既有 curl 路径。不改变任何既有行为。

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;

use crate::chunks::Chunk;
use crate::http::{HttpError, RequestContext};

/// 单块请求的总超时。与 curl 路径的 `--max-time` 对齐。
const BLOCK_TIMEOUT: Duration = Duration::from_secs(300);
/// 建连超时，与 curl 的 `--connect-timeout 10` 对齐。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 并发 worker 上限（与 engine 的 DEFAULT_CONCURRENCY 一致）。
const MAX_WORKERS: usize = 8;

/// 实际 worker 数。
///
/// 平均速度 ≈ 并发数 × 单连接速率，而单连接速率受 CDN 与 TCP BDP 限制基本
/// 恒定（实测约 2.6 MB/s），**并发数是唯一可调的提速变量**。参考实现
/// FluxDown 对 >1GB 文件用 32 段、MDM 最多 32 连接。
///
/// 但盲目加并发有风险：部分 CDN 发现多连接后会按连接数均分带宽再惩罚性
/// 压制单连接（FluxDown 实测见过 59 MB/s 掉到 2 MB/s）。因此做成可调，
/// 由 `HYPERNET_DL_WORKERS` 覆盖，实测确定各档位的最优值后再固化为默认。
fn worker_limit(chunks: usize) -> usize {
    let want = std::env::var("HYPERNET_DL_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(MAX_WORKERS)
        .clamp(1, 32);
    want.min(chunks).max(1)
}

/// 单链路快速路径的结果。
pub enum FastOutcome {
    /// 全部块完成。
    Done,
    /// 本路径不适用（如服务器未返回 206），调用方回退 curl 路径。
    NotApplicable(&'static str),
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
) -> Result<FastOutcome, HttpError> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| HttpError::Io(format!("创建下载运行时失败: {e}")))?,
    );

    // 绑定源 IP（出口）。空串/无效值 = 不绑定，走默认路由。
    let local: Option<IpAddr> = egress_ip.and_then(|s| s.trim().parse().ok());

    let mut builder = reqwest::Client::builder()
        // 刻意只用 HTTP/1.1：HTTP/2 会把多个分块复用到同一条 TCP，
        // 既失去"每 worker 一条真实连接"的并行度，也绕不开单连接限速。
        .http1_only()
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(90))
        // 重定向由上层 probe 已解析出 final_url；这里仍允许跟随，但限制次数。
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        );
    if let Some(ip) = local {
        builder = builder.local_address(Some(ip));
    }
    let client = builder
        .build()
        .map_err(|e| HttpError::Io(format!("创建 HTTP 客户端失败: {e}")))?;

    // 待下载块队列（续传时跳过已完成块）。
    let queue: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(
        chunks
            .iter()
            .map(|c| c.index)
            .filter(|i| !resume_set.contains(i))
            .collect(),
    ));
    let first_try = Arc::new(AtomicBool::new(true));

    let workers = worker_limit(chunks.len());
    if workers != MAX_WORKERS.min(chunks.len()).max(1) {
        crate::log(format!("连接复用路径并发数被覆盖为 {workers}（块数 {}）", chunks.len()));
    }
    let mut handles = Vec::with_capacity(workers);

    for _ in 0..workers {
        let client = client.clone();
        let queue = Arc::clone(&queue);
        let first_try = Arc::clone(&first_try);
        let chunks: Vec<Chunk> = chunks.to_vec();
        let url = url.to_string();
        let if_range = if_range.map(str::to_string);
        let part_path = part_path.to_path_buf();
        let cancel = Arc::clone(cancel);
        let downloaded = Arc::clone(downloaded);
        let progress = Arc::clone(progress);
        let ip_key = egress_ip.unwrap_or("").to_string();
        let n_chunks = chunks.len();
        let rt = Arc::clone(&rt);

        // 每个 worker 独立文件句柄（共享偏移会互相覆盖）。
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part_path)
            .map_err(|e| HttpError::Io(format!("打开分块写盘句柄失败: {e}")))?;

        let handle = std::thread::spawn(move || -> Result<(), HttpError> {
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(HttpError::Io("已取消".into()));
                }
                let next = {
                    let mut q = queue.lock().expect("queue lock");
                    if q.is_empty() {
                        None
                    } else {
                        Some(q.remove(0))
                    }
                };
                let Some(idx) = next else { return Ok(()) };
                let chunk = chunks[idx].clone();
                let start = chunk.start;
                let len = chunk.len();

                let mut req = client
                    .get(&url)
                    .header(reqwest::header::RANGE, format!("bytes={start}-{}", chunk.end));
                if let Some(v) = if_range.as_deref() {
                    if let Ok(hv) = reqwest::header::HeaderValue::from_str(v) {
                        req = req.header(reqwest::header::IF_RANGE, hv);
                    }
                }

                let resp = rt
                    .block_on(async { tokio::time::timeout(BLOCK_TIMEOUT, req.send()).await })
                    .map_err(|_| HttpError::Io(format!("块 {idx} 请求超时")))?
                    .map_err(|e| HttpError::Io(format!("块 {idx} 请求失败: {e}")))?;

                let status = resp.status();
                if status.as_u16() != 206 {
                    // 不支持 Range 或被中间层改写：交给 curl 路径处理，
                    // 它会走既有的降级/重试策略。
                    first_try.store(false, Ordering::Release);
                    return Err(HttpError::Io(format!(
                        "块 {idx} 返回 {status}（非 206），交由 curl 路径处理"
                    )));
                }

                // 流式读取并写盘：不整块进内存，55 MB 文件也不会撑爆。
                let mut written: u64 = 0;
                let mut stream = resp.bytes_stream();
                loop {
                    if cancel.load(Ordering::Acquire) {
                        return Err(HttpError::Io("已取消".into()));
                    }
                    let piece = rt.block_on(async {
                        tokio::time::timeout(BLOCK_TIMEOUT, stream.next()).await
                    });
                    let piece = match piece {
                        Ok(Some(Ok(b))) => b,
                        Ok(Some(Err(e))) => {
                            return Err(HttpError::Io(format!("块 {idx} 读取失败: {e}")))
                        }
                        Ok(None) => break,
                        Err(_) => return Err(HttpError::Io(format!("块 {idx} 读取超时"))),
                    };
                    if piece.is_empty() {
                        continue;
                    }
                    write_at(&file, &piece, start + written)
                        .map_err(|e| HttpError::Io(format!("块 {idx} 写盘失败: {e}")))?;
                    written += piece.len() as u64;
                    downloaded.fetch_add(piece.len() as u64, Ordering::AcqRel);
                    // 出口 + 块索引的累计字节（UI 每链路贡献的证据）。
                    if let Ok(mut pg) = progress.lock() {
                        let col = pg.entry(ip_key.clone()).or_insert_with(|| vec![0; n_chunks]);
                        if idx < col.len() {
                            col[idx] = written;
                        }
                    }
                }

                if written != len {
                    return Err(HttpError::Io(format!(
                        "块 {idx} 字节数不符: 期望 {len} 实得 {written}"
                    )));
                }
            }
        });
        handles.push(handle);
    }

    let mut first_err: Option<HttpError> = None;
    for h in handles {
        match h.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            Err(_) => {
                if first_err.is_none() {
                    first_err = Some(HttpError::Io("下载线程 panic".into()));
                }
            }
        }
    }

    if let Some(e) = first_err {
        // 任何块失败都上报，由调用方决定降级/重试；若本路径"不适用"
        //（非 206），调用方应回退 curl。
        if !first_try.load(Ordering::Acquire) {
            return Ok(FastOutcome::NotApplicable("服务端未返回 206 Partial Content"));
        }
        return Err(e);
    }
    Ok(FastOutcome::Done)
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

#[allow(dead_code)]
fn _assert_request_context_is_used(_c: &RequestContext) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    /// 极简 Range 服务器：统计 accept 次数，支持 keep-alive 多请求。
    fn spawn_range_server(data: std::sync::Arc<Vec<u8>>, accepts: std::sync::Arc<AtomicUsize>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                accepts.fetch_add(1, Ordering::SeqCst);
                // 每个连接独立线程：多个 worker 会并发建连，串行处理会让
                // 后面的连接堵在 backlog 里，表现为下载卡死。
                let data = std::sync::Arc::clone(&data);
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

    /// 核心验证：**块数多于 worker 数时，TCP 连接被复用而非每块重建**。
    ///
    /// 旧 curl 路径下 16 个块 = 16 次 accept（每块一个进程）。本路径应当
    /// 在首轮建满 worker 条连接后全部复用，accept 次数明显小于块数。
    #[test]
    fn pooled_download_reuses_tcp_connections() {
        const CHUNK: usize = 256 * 1024;
        const N: usize = 16; // 16 块 × 256KB = 4MB
        let data: Vec<u8> = (0..CHUNK * N).map(|i| (i % 251) as u8).collect();
        let data = std::sync::Arc::new(data);
        let accepts = std::sync::Arc::new(AtomicUsize::new(0));
        let port = spawn_range_server(std::sync::Arc::clone(&data), std::sync::Arc::clone(&accepts));
        let url = format!("http://127.0.0.1:{port}/f.bin");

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

        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let downloaded = std::sync::Arc::new(AtomicU64::new(0));
        let progress = std::sync::Arc::new(Mutex::new(
            BTreeMap::<String, Vec<u64>>::new(),
        ));

        let out = run_ranged_pooled(
            &url,
            &chunks,
            &part,
            &cancel,
            &downloaded,
            None,
            &progress,
            &HashSet::new(),
            None,
        )
        .expect("download should succeed");

        assert!(matches!(out, FastOutcome::Done), "应走完全部块");
        assert_eq!(downloaded.load(Ordering::Acquire), (CHUNK * N) as u64);

        // 文件内容必须与源逐字节一致。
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
}
