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
    let request = String::from_utf8_lossy(&buf[..n]);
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
