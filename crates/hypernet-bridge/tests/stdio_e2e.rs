//! 进程级闭环：用真实 stdin/stdout 验证 Native Messaging host 可被调用。
//!
//! 这是浏览器手动加载验证的前置自证——不依赖浏览器，也不依赖 Core。

use std::io::{Read, Write};
use std::process::{Command, Stdio};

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
