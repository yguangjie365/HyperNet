//! 诊断工具：把一条 JSON 消息按 Native Messaging 帧协议发给 Bridge，
//! 打印结构化回复（设计 §8.2 诊断 CLI 理念）。
//!
//! 用法：cargo run -p hypernet-bridge --example send -- '{"type":"probeSize","url":"..."}'
//! 多次调用可轮询 takeOver 之后的 queryStatus 进度。

use std::io::{Read, Write};
use std::process::{Command, Stdio};

fn main() {
    let json = std::env::args().nth(1).expect("用法: send '<JSON 消息>'");
    let payload = json.as_bytes();

    // examples 上下文没有 CARGO_BIN_EXE_*，用 workspace 布局定位 bridge。
    let manifest = env!("CARGO_MANIFEST_DIR");
    let bridge = std::path::Path::new(manifest)
        .join("../../target/debug/hypernet-bridge.exe");
    let mut child = Command::new(bridge)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn bridge");

    let mut stdin = child.stdin.take().expect("stdin");
    stdin
        .write_all(&(payload.len() as u32).to_le_bytes())
        .expect("write prefix");
    stdin.write_all(payload).expect("write payload");
    drop(stdin);

    let mut stdout = child.stdout.take().expect("stdout");
    let mut prefix = [0u8; 4];
    stdout.read_exact(&mut prefix).expect("read prefix");
    let len = u32::from_le_bytes(prefix) as usize;
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).expect("read body");

    let reply: serde_json::Value =
        serde_json::from_slice(&body).expect("parse reply");
    println!("{}", serde_json::to_string_pretty(&reply).expect("pretty"));
    let _ = child.wait();
}
