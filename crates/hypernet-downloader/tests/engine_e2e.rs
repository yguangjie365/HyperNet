//! 本地可控 HTTP 夹具上的下载引擎端到端测试（设计 §8.3）。
//!
//! 不依赖外部站点，确定性地验证 HEAD 探测、Range 分块、按偏移写盘、
//! 完成重命名全流程。curl 直连 127.0.0.1，不受代理环境变量影响。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use hypernet_downloader::engine::{DownloadManager, DownloadRequest, TaskState};
use hypernet_downloader::http;

/// 测试夹具资源：固定内容，大小刻意 > 1 MiB 以触发分块。
const PAYLOAD_SIZE: usize = 3 * 1024 * 1024 + 123;

fn payload() -> Vec<u8> {
    (0..PAYLOAD_SIZE).map(|i| (i % 251) as u8).collect()
}

/// 极简 HTTP/1.0 服务器：支持 HEAD、Range、GET，单线程逐连接处理。
fn spawn_fixture(
    data: Arc<Vec<u8>>,
    stop: Arc<AtomicBool>,
) -> (String, String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
    let addr = listener.local_addr().expect("local_addr");
    let host = addr.to_string();

    let handle = thread::spawn(move || {
        for stream in listener.incoming() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut stream) = stream else { continue };
            serve_one(&mut stream, &data);
        }
    });

    (format!("http://{host}/file.bin"), host, handle)
}

fn serve_one(stream: &mut TcpStream, data: &[u8]) {
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return;
    }
    let request = String::from_utf8_lossy(&buf[..n]).to_string();
    respond(stream, data, &request);
}

/// 按已读到的请求文本回写响应（供需要「先看请求再决定」的夹具复用）。
fn respond(stream: &mut TcpStream, data: &[u8], request: &str) {
    let first_line = request.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let range_header = request
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
        .and_then(|l| l.split_once('='))
        .map(|(_, v)| v.trim());

    // HEAD 的 body 为空，但 Content-Length 必须是资源总大小（HTTP 规范）。
    let (status, body, content_length, content_range): (
        &str,
        &[u8],
        usize,
        Option<String>,
    ) = match method {
        "HEAD" => ("200 OK", &[] as &[u8], data.len(), None),
        "GET" => {
            if let Some(range) = range_header {
                let range = range.trim_end_matches(';');
                if let Some((start_s, end_s)) = range.split_once('-') {
                    let start: usize = start_s.parse().unwrap_or(0);
                    let end: usize = end_s.parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                    if start <= end {
                        let cr = format!("bytes {start}-{end}/{}", data.len());
                        (
                            "206 Partial Content",
                            &data[start..=end],
                            end - start + 1,
                            Some(cr),
                        )
                    } else {
                        ("416 Range Not Satisfiable", &[] as &[u8], 0, None)
                    }
                } else {
                    ("200 OK", data, data.len(), None)
                }
            } else {
                ("200 OK", data, data.len(), None)
            }
        }
        _ => ("405 Method Not Allowed", &[] as &[u8], 0, None),
    };

    let mut response = format!(
        "HTTP/1.0 {status}\r\nContent-Length: {content_length}\r\nAccept-Ranges: bytes\r\nETag: \"fixture-v1\"\r\n"
    );
    if let Some(cr) = content_range {
        response.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    response.push_str("Connection: close\r\n\r\n");

    let _ = stream.write_all(response.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hypernet-fixture-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[test]
fn head_probe_parses_length_and_range() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    let (url, host, server) = spawn_fixture(Arc::clone(&data), Arc::clone(&stop));
    let curl = http::find_curl().expect("curl.exe required");

    let info = http::probe_head(&url, &curl, None).expect("probe_head");
    assert_eq!(info.bytes, Some(PAYLOAD_SIZE as u64));
    assert!(info.supports_range);
    assert_eq!(info.etag.as_deref(), Some("\"fixture-v1\""));
    assert_eq!(info.final_url, url);

    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(&host);
    let _ = server.join();
}

#[test]
fn full_download_writes_exact_bytes() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    let (url, host, server) = spawn_fixture(Arc::clone(&data), Arc::clone(&stop));
    let curl = http::find_curl().expect("curl.exe required");
    let dir = temp_dir("download");
    let expected = dir.join("fixture.bin");
    let _ = std::fs::remove_file(&expected);

    let mgr = DownloadManager::new();
    let task = mgr
        .start(
            DownloadRequest {
                url,
                filename: "fixture.bin".into(),
                target_dir: dir.clone(),
                total_bytes: None,
                egress: None,
                referrer: None,
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    // 轮询等待完成（本地夹具，10s 足够）。
    let started = std::time::Instant::now();
    let status = loop {
        let st = task.status();
        if matches!(st.state, TaskState::Completed | TaskState::Failed | TaskState::Canceled) {
            break st;
        }
        if started.elapsed() > std::time::Duration::from_secs(10) {
            panic!("download timeout: {:?}", st);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    assert_eq!(
        status.state,
        TaskState::Completed,
        "download failed: {:?}",
        status.error
    );
    let written = std::fs::read(&expected).expect("read downloaded file");
    assert_eq!(written.len(), PAYLOAD_SIZE);
    assert_eq!(written.as_slice(), data.as_slice(), "content mismatch");

    let _ = std::fs::remove_file(&expected);
    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(&host);
    let _ = server.join();
}

/// 出口绑定路径 E2E：绑定回环源 IP（127.0.0.1）访问本地夹具，
/// 无外网即可验证 `--interface` 真正传导到 curl（host:port 中 host
/// 也是 127.0.0.1，回环自连合法）。
#[test]
fn download_with_egress_binding_writes_exact_bytes() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    let (url, host, server) = spawn_fixture(Arc::clone(&data), Arc::clone(&stop));
    let curl = http::find_curl().expect("curl.exe required");
    let dir = temp_dir("egress");
    let expected = dir.join("fixture.bin");

    let mgr = DownloadManager::new();
    let task = mgr
        .start(
            DownloadRequest {
                url,
                filename: "fixture.bin".into(),
                target_dir: dir.clone(),
                total_bytes: None,
                egress: Some(vec![host.split(':').next().unwrap_or("127.0.0.1").to_string()]),
                referrer: None,
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    let started = std::time::Instant::now();
    let status = loop {
        let st = task.status();
        if matches!(st.state, TaskState::Completed | TaskState::Failed | TaskState::Canceled) {
            break st;
        }
        if started.elapsed() > std::time::Duration::from_secs(10) {
            panic!("download timeout: {:?}", st);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    assert_eq!(
        status.state,
        TaskState::Completed,
        "egress-bound download failed: {:?}",
        status.error
    );
    let written = std::fs::read(&expected).expect("read downloaded file");
    assert_eq!(written.as_slice(), data.as_slice(), "content mismatch");

    let _ = std::fs::remove_file(&expected);
    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(&host);
    let _ = server.join();
}

/// v4.79：多出口连接复用路径的引擎级验证。
///
/// Windows 上整个 127.0.0.0/8 都是回环地址，用两个源地址模拟两条链路。
/// 断言两条出口都真实贡献了字节（fastpath 的预分配首块保证弱链路参与），
/// 且最终文件与源逐字节一致。
#[test]
fn multi_egress_download_uses_both_links() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    let (url, host, server) = spawn_fixture(Arc::clone(&data), Arc::clone(&stop));
    let curl = http::find_curl().expect("curl.exe required");
    let dir = temp_dir("multi-egress");
    let expected = dir.join("fixture.bin");

    let mgr = DownloadManager::new();
    let task = mgr
        .start(
            DownloadRequest {
                url,
                filename: "fixture.bin".into(),
                target_dir: dir.clone(),
                total_bytes: None,
                egress: Some(vec!["127.0.0.1".into(), "127.0.0.2".into()]),
                referrer: None,
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    let started = std::time::Instant::now();
    let status = loop {
        let st = task.status();
        if matches!(
            st.state,
            TaskState::Completed | TaskState::Failed | TaskState::Canceled
        ) {
            break st;
        }
        if started.elapsed() > std::time::Duration::from_secs(30) {
            panic!("multi-egress download timeout: {:?}", st);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    assert_eq!(
        status.state,
        TaskState::Completed,
        "multi-egress download failed: {:?}",
        status.error
    );
    let written = std::fs::read(&expected).expect("read downloaded file");
    assert_eq!(written.as_slice(), data.as_slice(), "content mismatch");
    let used: Vec<&(String, u64)> = status
        .per_egress_bytes
        .iter()
        .filter(|(_, bytes)| *bytes > 0)
        .collect();
    assert_eq!(
        used.len(),
        2,
        "两条出口都应参与下载，实际进度: {:?}",
        status.per_egress_bytes
    );

    let _ = std::fs::remove_file(&expected);
    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(&host);
    let _ = server.join();
}

/// N-06：取消必须终止在飞的 curl 子进程。
///
/// 本地服务器接受连接但永不响应，curl 会一直阻塞在读响应头；取消后
/// 应在一个很短的窗口内返回 `Cancelled`，而不是等 curl 自己超时。
#[test]
fn cancel_kills_inflight_curl() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
    let addr = listener.local_addr().expect("local_addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    thread::spawn(move || {
        // 必须把连接持有到测试结束：若每轮 drop，连接会被立即关闭，
        // curl 会以 code 56 提前退出，测不到「取消 kill」路径。
        let mut held: Vec<TcpStream> = Vec::new();
        for stream in listener.incoming() {
            if stop_srv.load(Ordering::Acquire) {
                break;
            }
            if let Ok(s) = stream {
                held.push(s);
            }
        }
    });

    let url = format!("http://{addr}/x.bin");
    let dir = std::env::temp_dir().join(format!("hypernet-cancel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let file = std::fs::File::create(dir.join("x.part")).expect("create part");

    let chunk = hypernet_downloader::chunks::Chunk {
        index: 0,
        start: 0,
        end: 1023,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let curl = http::find_curl().unwrap_or_else(|| "curl.exe".into());

    let worker = thread::spawn(move || {
        http::download_chunk_ctx(
            &url,
            &chunk,
            &file,
            &curl,
            None,
            &http::RequestContext::from_referrer(None),
            None,
            Some(cancel_worker.as_ref()),
        )
    });

    // 给 curl 一点时间真正连上并阻塞。
    thread::sleep(std::time::Duration::from_millis(400));
    cancel.store(true, Ordering::Release);

    let started = std::time::Instant::now();
    let result = worker.join().expect("join worker");
    let elapsed = started.elapsed();

    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "取消后应在 3s 内返回，实际 {elapsed:?}"
    );
    assert!(
        matches!(result, Err(http::HttpError::Cancelled)),
        "应返回 Cancelled，实际 {result:?}"
    );

    stop.store(true, Ordering::Release);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 跨会话断点续传（P2-03 实机复验的可自动化部分）。
///
/// 模拟"上次会话已完成第 0 块后被中断"：手工写入前 1 MiB 正确数据与
/// 对应 meta（强 ETag + 完成块），再启动一个**全新的** DownloadManager。
/// 引擎应识别续传、只请求剩余块，最终文件与源逐字节一致。
#[test]
fn cross_session_resume_reuses_completed_blocks() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    // 内联服务器：记录每个 Range 请求，用于断言"第 0 块未被重新请求"。
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let url = format!("http://{addr}/file.bin");
    let ranges: Arc<std::sync::Mutex<Vec<(usize, usize)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let data_srv = Arc::clone(&data);
    let ranges_srv = Arc::clone(&ranges);
    let stop_srv = Arc::clone(&stop);
    let server = thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_srv.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut s) = stream else { continue };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let range = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                .and_then(|l| l.split_once('='))
                .map(|(_, v)| v.trim().trim_end_matches(';').to_string());
            let (start, end) = match range.as_deref().and_then(|r| r.split_once('-')) {
                Some((a, b)) => (
                    a.parse::<usize>().unwrap_or(0),
                    b.parse::<usize>()
                        .unwrap_or(0)
                        .min(data_srv.len().saturating_sub(1)),
                ),
                None => (0, data_srv.len().saturating_sub(1)),
            };
            ranges_srv.lock().unwrap().push((start, end));
            let end = end.min(data_srv.len().saturating_sub(1));
            let body = if start <= end {
                &data_srv[start..=end]
            } else {
                &[][..]
            };
            let resp = format!(
                "HTTP/1.0 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nAccept-Ranges: bytes\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\n",
                body.len(),
                data_srv.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.write_all(body);
            let _ = s.flush();
        }
    });
    let dir = temp_dir("resume");
    let filename = "resume.bin";
    let part = dir.join(format!("{filename}.hypernet.part"));
    let meta = dir.join(format!("{filename}.hypernet.meta.json"));

    let chunk = 1u64 << 20; // 与引擎 chunk_size 一致
    std::fs::write(&part, &data[..chunk as usize]).expect("write partial part");
    let meta_json = serde_json::json!({
        "version": 1,
        "final_url": url,
        "total_bytes": PAYLOAD_SIZE as u64,
        "chunk_size": chunk,
        "validator": { "etag": "\"fixture-v1\"" },
        "completed": [0],
        "progress": { "": [chunk, 0, 0, 0] },
        "complete": false
    });
    std::fs::write(&meta, serde_json::to_vec(&meta_json).expect("meta json")).expect("write meta");

    let curl = http::find_curl().expect("curl.exe required");
    let mgr = DownloadManager::new();
    let task = mgr
        .start(
            DownloadRequest {
                url: url.clone(),
                filename: filename.into(),
                target_dir: dir.clone(),
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let st = task.status();
        match st.state {
            TaskState::Completed => break,
            TaskState::Failed | TaskState::Canceled => {
                panic!("续传任务失败: {:?}", st.error)
            }
            _ => {}
        }
        if std::time::Instant::now() > deadline {
            panic!("续传任务超时");
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }

    let out = std::fs::read(dir.join(filename)).expect("read final file");
    assert_eq!(out.len(), data.len(), "最终文件长度应与源一致");
    assert_eq!(out, *data, "续传后内容必须与源逐字节一致");

    // 严格断言：第 0 块（0..chunk-1）不应被重新请求，否则就不是续传。
    let rs = ranges.lock().unwrap().clone();
    let chunk_end = (chunk as usize) - 1;
    assert!(
        !rs.iter().any(|&(s, e)| s == 0 && e == chunk_end),
        "续传不应重新请求第 0 块，实际 Range 请求: {rs:?}"
    );
    // 且应存在从第 1 块起的请求，证明剩余块确实被下载。
    assert!(
        rs.iter().any(|&(s, _)| s >= chunk as usize),
        "应存在从第 1 块起的请求，实际: {rs:?}"
    );

    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(addr);
    let _ = server.join();
}

/// 复刻「某出口断链导致部分块失败」：每个 Range 的**首次**请求直接断开
/// 连接（curl 得到空响应），重试才正常返回。
///
/// 旧实现失败后直接丢弃该块、不再入队，收尾时 `downloaded < total` 即整体
/// 降级单流——实测 49 块只完成 39 块、176MB 退化成单连接。修复后失败块回队
/// 由存活出口重试，全部块应在分块阶段完成，不应降级。
#[test]
fn failed_chunk_is_requeued_instead_of_degrading() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let url = format!("http://{addr}/file.bin");

    let d = Arc::clone(&data);
    let s = Arc::clone(&stop);
    let server = thread::spawn(move || {
        // 每个 range 只允许失败一次。
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for stream in listener.incoming() {
            if s.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("").to_string();
            let range = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                .and_then(|l| l.split_once('='))
                .map(|(_, v)| v.trim().to_string());

            if let (true, Some(r)) = (first.starts_with("GET"), range.clone()) {
                if seen.insert(r.clone()) {
                    // 首次：不写任何响应直接断开（curl 空响应）。
                    drop(stream);
                    continue;
                }
            }
            respond(&mut stream, &d, &req);
        }
    });

    let curl = http::find_curl().expect("curl.exe required");
    let mgr = DownloadManager::new();
    let task = mgr
        .start(
            DownloadRequest {
                url,
                filename: "requeue.bin".into(),
                target_dir: temp_dir("requeue"),
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let st = task.status();
        match st.state {
            TaskState::Completed => break,
            TaskState::Failed | TaskState::Canceled => panic!("任务失败: {:?}", st.error),
            _ => {}
        }
        if std::time::Instant::now() > deadline {
            panic!("任务超时");
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }

    let st = task.status();
    assert!(
        st.chunks_total > 1,
        "夹具应触发分块，实际 chunks_total={}",
        st.chunks_total
    );
    assert_eq!(
        st.chunks_done, st.chunks_total,
        "失败块必须回队重试并全部完成（旧实现丢块后整体降级单流）"
    );
    let out = std::fs::read(st.path.clone().unwrap_or_default()).expect("read output");
    assert_eq!(out, *data, "重试后内容必须与源逐字节一致");

    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(addr);
    let _ = server.join();
}

/// 审查⑤回归：探测阶段 Range 正常（206），正式分块下载时服务端却对
/// Range 请求回 200 整文件（会话过期 / CDN 后端切换的实测形态）。
///
/// 旧实现 `download_chunk_ctx` 只看 curl 退出码，对「200 整文件」同样
/// 判成功：整文件被写进每个块偏移，轻则静默交付损坏文件，重则文件被
/// 撑爆触发大小校验失败。修复后必须识别非 206、放弃分块计划并降级
/// 单流，最终交付与源逐字节一致的内容。
#[test]
fn midflight_range_ignored_falls_back_to_single_stream() {
    let data = Arc::new(payload());
    let stop = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let url = format!("http://{addr}/file.bin");

    let d = Arc::clone(&data);
    let s = Arc::clone(&stop);
    let server = thread::spawn(move || {
        // 第一个 Range 请求（探测 0-1023）正常回 206；其后所有请求
        // 一律回 200 + 完整文件体（Range 被服务端忽略）。
        let mut range_served = false;
        for stream in listener.incoming() {
            if s.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let is_head = req.lines().next().unwrap_or("").starts_with("HEAD");
            let has_range = req
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("range:"));

            if is_head {
                let resp = format!(
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\n",
                    d.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                continue;
            }
            if has_range && !range_served {
                // 探测请求：回 206，让引擎制定分块计划。
                range_served = true;
                let resp = format!(
                    "HTTP/1.0 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-{}/{}\r\nAccept-Ranges: bytes\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\n",
                    d.len(),
                    d.len() - 1,
                    d.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&d);
                let _ = stream.flush();
                continue;
            }
            // 其后：无论是否带 Range，一律回 200 全量。
            let resp = format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\n",
                d.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&d);
            let _ = stream.flush();
        }
    });

    let curl = http::find_curl().expect("curl.exe required");
    let mgr = DownloadManager::new();
    let dir = temp_dir("range-ignored");
    let task = mgr
        .start(
            DownloadRequest {
                url,
                filename: "range-ignored.bin".into(),
                target_dir: dir.clone(),
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let st = task.status();
        match st.state {
            TaskState::Completed => break,
            TaskState::Failed | TaskState::Canceled => panic!("任务失败: {:?}", st.error),
            _ => {}
        }
        if std::time::Instant::now() > deadline {
            panic!("任务超时");
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }

    let expected = dir.join("range-ignored.bin");
    let out = std::fs::read(&expected).expect("read final file");
    assert_eq!(out.len(), data.len(), "最终文件长度应与源一致");
    assert_eq!(
        out, *data,
        "降级单流后内容必须与源逐字节一致（审查⑤：不得交付被 200 整文件覆盖出的损坏内容）"
    );

    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(addr);
    let _ = server.join();
}

/// 单流降级期间必须上报中间进度。
///
/// 旧实现把 `.part` 预分配为 total，文件大小恒等于总量，`downloaded` 在
/// 整个单流期间为 0，完成瞬间才跳 100%（用户看到「已完成却 0%」）。
/// 修复后截断文件让 curl 顺序追加，监控线程按实际大小上报。
#[test]
fn single_stream_reports_intermediate_progress() {
    // 服务器不声明 Accept-Ranges、忽略 Range 并返回 200 全量：走单流路径。
    let data = Arc::new((0..2 * 1024 * 1024).map(|i| (i % 251) as u8).collect::<Vec<u8>>());
    let stop = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let url = format!("http://{addr}/whole.bin");

    let d = Arc::clone(&data);
    let s = Arc::clone(&stop);
    let server = thread::spawn(move || {
        for stream in listener.incoming() {
            if s.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let is_head = req.lines().next().unwrap_or("").starts_with("HEAD");
            let head = format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                d.len()
            );
            let _ = stream.write_all(head.as_bytes());
            if is_head {
                continue;
            }
            // 慢速分片写，制造可观测的中间进度。
            for piece in d.chunks(64 * 1024) {
                if stream.write_all(piece).is_err() {
                    break;
                }
                let _ = stream.flush();
                thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    });

    let curl = http::find_curl().expect("curl.exe required");
    let mgr = DownloadManager::new();
    let task = mgr
        .start(
            DownloadRequest {
                url,
                filename: "whole.bin".into(),
                target_dir: temp_dir("single-progress"),
                ..Default::default()
            },
            curl,
        )
        .expect("start");

    let total = data.len() as u64;
    let mut seen_intermediate = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let st = task.status();
        if st.downloaded > 0 && st.downloaded < total {
            seen_intermediate = true;
        }
        match st.state {
            TaskState::Completed => break,
            TaskState::Failed | TaskState::Canceled => panic!("任务失败: {:?}", st.error),
            _ => {}
        }
        if std::time::Instant::now() > deadline {
            panic!("任务超时");
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }

    assert!(
        seen_intermediate,
        "单流下载期间应能观察到 0 < downloaded < total 的中间进度"
    );
    let out = std::fs::read(task.status().path.clone().unwrap_or_default()).expect("read output");
    assert_eq!(out.len(), data.len(), "单流输出长度应与源一致");
    assert_eq!(out, *data, "单流内容必须与源逐字节一致");

    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(addr);
    let _ = server.join();
}
