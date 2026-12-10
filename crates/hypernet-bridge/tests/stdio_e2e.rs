//! 进程级闭环：用真实 stdin/stdout 验证 Native Messaging host 可被调用。
//!
//! 这是浏览器手动加载验证的前置自证——不依赖浏览器，也不依赖 Core。

use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// 探测 Core 命名管道是否可连接（Windows 命名管道按文件路径打开）。
fn core_pipe_available() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(hypernet_protocol::CORE_PIPE_PATH)
        .is_ok()
}

#[test]
fn native_host_round_trip_over_stdio() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hypernet-bridge"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn hypernet-bridge");

    let request = serde_json::json!({
        "type": "probeSize",
        "url": "https://example.com/file"
    });
    let payload = serde_json::to_vec(&request).expect("serialize request");

    let mut stdin = child.stdin.take().expect("stdin");
    stdin
        .write_all(&(payload.len() as u32).to_le_bytes())
        .expect("write length prefix");
    stdin.write_all(&payload).expect("write payload");
    drop(stdin); // EOF → host 正常退出

    let mut stdout = child.stdout.take().expect("stdout");
    let mut prefix = [0u8; 4];
    stdout.read_exact(&mut prefix).expect("read length prefix");
    let len = u32::from_le_bytes(prefix) as usize;
    assert!((1..=1024 * 1024).contains(&len), "unexpected frame length: {len}");

    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).expect("read frame body");
    let reply: serde_json::Value = serde_json::from_slice(&body).expect("parse reply");

    // 真实 Core 客户端：Core 未运行时应收到结构化 core_error 而非静默或崩溃。
    // （若 Core 恰好在运行，则收到 size 成功响应，也属于合法路径。）
    assert_eq!(reply["type"], "size");
    let code = reply["code"].as_str().unwrap_or("");
    assert!(
        code == "core_error" || reply["bytes"].is_number(),
        "unexpected reply: {reply}"
    );
    assert!(child.wait().expect("wait").success());
}

/// 当 Core（console 模式）运行时，probeSize 应返回真实的 size 结果。
/// 默认忽略：依赖 Core 运行 + 外网可达，确定性验证请用 downloader 的本地夹具。
#[test]
#[ignore = "requires running Core + reachable voidtools"]
fn probe_size_against_running_core() {
    if std::env::var("IGNORE_CORE_E2E").is_ok() {
        return;
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_hypernet-bridge"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn bridge");

    let request = serde_json::json!({
        "type": "probeSize",
        "url": "https://www.voidtools.com/Everything-1.5.0.1424b.x64-Setup.exe"
    });
    let payload = serde_json::to_vec(&request).expect("serialize");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(&(payload.len() as u32).to_le_bytes()).expect("prefix");
    stdin.write_all(&payload).expect("payload");
    drop(stdin);

    let mut stdout = child.stdout.take().expect("stdout");
    let mut prefix = [0u8; 4];
    stdout.read_exact(&mut prefix).expect("read prefix");
    let len = u32::from_le_bytes(prefix) as usize;
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).expect("read body");
    let reply: serde_json::Value = serde_json::from_slice(&body).expect("parse");

    eprintln!("[probe_size_against_running_core] reply = {reply}");
    assert_eq!(reply["type"], "size");
    assert!(
        reply["bytes"].is_number() || reply["code"] == "core_error",
        "expected real size or core_error, got {reply}"
    );
    let _ = child.wait();
}

/// 模拟浏览器场景：takeOver 不带 targetDir，由 Bridge 注入用户下载目录。
///
/// **默认忽略**：这条用例一旦 Core 在运行，就会真的发起一次外部下载并落到
/// 用户的下载目录（实测每次 `cargo test` 都会多出一个 11 MB 的 python zip，
/// 且测试只断言 accepted 就退出，下载在 Core 里继续跑）。纯逻辑部分已由
/// `lib.rs` 的 `take_over_injects_downloads_dir_when_missing` 覆盖，
/// 需要真机闭环时手动 `cargo test -- --ignored`。
#[test]
#[ignore = "会真实下载到用户下载目录；逻辑覆盖见 lib.rs 单元测试"]
fn take_over_without_target_dir_gets_explicit_reply() {
    // Core 未运行时跳过（集成验证，CI/离线环境不阻塞）。
    if !std::path::Path::new(hypernet_protocol::CORE_PIPE_PATH.replace("\\\\.\\pipe\\", "").as_str()).exists()
        && !core_pipe_available()
    {
        eprintln!("[skip] Core 管道不可用，跳过集成验证");
        return;
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_hypernet-bridge"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn bridge");

    let request = serde_json::json!({
        "type": "takeOver",
        "url": "https://www.python.org/ftp/python/3.12.0/python-3.12.0-embed-amd64.zip",
        "filename": "python-3.12.0-embed-amd64.zip",
        "totalBytes": 11030264
    });
    let payload = serde_json::to_vec(&request).expect("serialize");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(&(payload.len() as u32).to_le_bytes()).expect("prefix");
    stdin.write_all(&payload).expect("payload");
    drop(stdin);

    let mut stdout = child.stdout.take().expect("stdout");
    let mut prefix = [0u8; 4];
    stdout.read_exact(&mut prefix).expect("read prefix");
    let len = u32::from_le_bytes(prefix) as usize;
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).expect("read body");
    let reply: serde_json::Value = serde_json::from_slice(&body).expect("parse");

    eprintln!("[no targetDir] reply = {reply}");
    assert_eq!(reply["type"], "accepted");
    let _ = child.wait();
}

/// 完整闭环：takeOver → Core download.start → curl Range 下载 → 落盘。
/// 需要 Core 运行且外部站点可用；默认忽略（voidtools 对测试流量会限速封禁，
/// 确定性验证请用 hypernet-downloader 的本地夹具测试 engine_e2e.rs）。
#[test]
#[ignore = "requires running Core + reachable voidtools; use engine_e2e.rs for deterministic coverage"]
fn take_over_downloads_real_file() {
    if std::env::var("IGNORE_CORE_E2E").is_ok() {
        return;
    }

    let target = std::env::temp_dir().join("hypernet-e2e");
    let _ = std::fs::create_dir_all(&target);
    let staged = target.join("Everything-1.5.0.1424b.x64-Setup.exe");
    let _ = std::fs::remove_file(&staged);

    let mut child = Command::new(env!("CARGO_BIN_EXE_hypernet-bridge"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn bridge");

    let request = serde_json::json!({
        "type": "takeOver",
        "url": "https://www.voidtools.com/Everything-1.5.0.1424b.x64-Setup.exe",
        "filename": "Everything-1.5.0.1424b.x64-Setup.exe",
        "totalBytes": 3071656,
        "targetDir": target.to_string_lossy(),
    });
    let payload = serde_json::to_vec(&request).expect("serialize");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(&(payload.len() as u32).to_le_bytes()).expect("prefix");
    stdin.write_all(&payload).expect("payload");
    drop(stdin);

    let mut stdout = child.stdout.take().expect("stdout");
    let mut prefix = [0u8; 4];
    stdout.read_exact(&mut prefix).expect("read prefix");
    let len = u32::from_le_bytes(prefix) as usize;
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).expect("read body");
    let reply: serde_json::Value = serde_json::from_slice(&body).expect("parse");

    eprintln!("[take_over_downloads_real_file] reply = {reply}");
    assert_eq!(reply["type"], "accepted", "takeOver should be accepted: {reply}");
    let _ = child.wait();

    // 轮询等待落盘（最多 30s）。
    let started = std::time::Instant::now();
    while !staged.exists() && started.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(staged.exists(), "downloaded file not found: {}", staged.display());
    let size = std::fs::metadata(&staged).expect("metadata").len();
    assert_eq!(size, 3071656, "downloaded size mismatch: {size}");
    eprintln!("[take_over_downloads_real_file] downloaded {} bytes", size);
    let _ = std::fs::remove_file(&staged);
}
