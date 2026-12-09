//! 最小客户端：用于冒烟测试与人工验证（`hypernet-core --ping`）。
//!
//! 后续 UI 侧会用同一套协议（Tauri 的 `IpcSource`）。

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};

use anyhow::{anyhow, Context, Result};
use hypernet_protocol as proto;

fn send(w: &mut impl Write, req: &proto::Request) -> Result<()> {
    let line = serde_json::to_string(req)?;
    w.write_all(line.as_bytes())?;
    w.write_all(b"\n")?;
    w.flush()?;
    Ok(())
}

fn recv(r: &mut impl BufRead) -> Result<proto::Response> {
    let mut line = String::new();
    let n = r.read_line(&mut line)?;
    if n == 0 {
        return Err(anyhow!("服务端关闭了连接"));
    }
    Ok(serde_json::from_str(line.trim())?)
}

/// 跑一遍握手 → ping → status，任一失败即报错。
pub fn smoke_test(pipe_path: &str) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_path)
        .with_context(|| format!("无法连接管道 {pipe_path}（Core 是否在运行？）"))?;
    let mut writer = file.try_clone()?;
    let mut reader = BufReader::new(file);

    // 1) 未握手就调用 ping，应当被拒绝
    send(
        &mut writer,
        &proto::Request {
            id: "pre-1".into(),
            method: proto::methods::ENGINE_PING.into(),
            params: serde_json::Value::Null,
        },
    )?;
    let pre = recv(&mut reader)?;
    match &pre.error {
        Some(e) if e.code == proto::errors::NOT_AUTHENTICATED => {
            println!("[OK] 未握手调用被正确拒绝: {}", e.code);
        }
        other => return Err(anyhow!("未握手请求应被拒绝，实际: {other:?}")),
    }

    // 2) 握手
    send(
        &mut writer,
        &proto::Request {
            id: "1".into(),
            method: proto::methods::ENGINE_HELLO.into(),
            params: serde_json::to_value(proto::HelloParams {
                protocol: proto::PROTOCOL_VERSION,
                client: proto::ClientType::Ui,
                client_version: env!("CARGO_PKG_VERSION").into(),
            })?,
        },
    )?;
    let hello = recv(&mut reader)?;
    if let Some(e) = &hello.error {
        return Err(anyhow!("握手失败: {} {}", e.code, e.message));
    }
    let hello_result: proto::HelloResult =
        serde_json::from_value(hello.result.ok_or_else(|| anyhow!("握手无 result"))?)?;
    println!(
        "[OK] 握手成功 session={} protocol={} mode={} server={}",
        hello_result.session_id, hello_result.protocol, hello_result.mode, hello_result.server_version
    );

    // 3) ping
    send(
        &mut writer,
        &proto::Request {
            id: "2".into(),
            method: proto::methods::ENGINE_PING.into(),
            params: serde_json::Value::Null,
        },
    )?;
    let pong = recv(&mut reader)?;
    if let Some(e) = &pong.error {
        return Err(anyhow!("ping 失败: {} {}", e.code, e.message));
    }
    println!("[OK] ping -> {}", pong.result.unwrap_or_default());

    // 4) status
    send(
        &mut writer,
        &proto::Request {
            id: "3".into(),
            method: proto::methods::ENGINE_STATUS.into(),
            params: serde_json::Value::Null,
        },
    )?;
    let status = recv(&mut reader)?;
    if let Some(e) = &status.error {
        return Err(anyhow!("status 失败: {} {}", e.code, e.message));
    }
    let st: proto::StatusResult =
        serde_json::from_value(status.result.ok_or_else(|| anyhow!("status 无 result"))?)?;
    println!(
        "[OK] status uptime={}s sessions={} requests={} adapters={}",
        st.uptime_seconds, st.sessions, st.requests_handled, st.adapters
    );

    // 5) 未知方法
    send(
        &mut writer,
        &proto::Request {
            id: "4".into(),
            method: "engine.not_a_method".into(),
            params: serde_json::Value::Null,
        },
    )?;
    let unknown = recv(&mut reader)?;
    match &unknown.error {
        Some(e) if e.code == proto::errors::UNKNOWN_METHOD => {
            println!("[OK] 未知方法被正确拒绝: {}", e.code)
        }
        other => return Err(anyhow!("未知方法应返回 unknown_method，实际: {other:?}")),
    }

    println!("\n全部检查通过。");
    Ok(())
}

/// 请求控制台模式的服务端退出（服务模式会拒绝）。
pub fn request_shutdown(pipe_path: &str) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_path)
        .with_context(|| format!("无法连接管道 {pipe_path}（Core 是否在运行？）"))?;
    let mut writer = file.try_clone()?;
    let mut reader = BufReader::new(file);

    send(
        &mut writer,
        &proto::Request {
            id: "1".into(),
            method: proto::methods::ENGINE_HELLO.into(),
            params: serde_json::to_value(proto::HelloParams {
                protocol: proto::PROTOCOL_VERSION,
                client: proto::ClientType::Ui,
                client_version: env!("CARGO_PKG_VERSION").into(),
            })?,
        },
    )?;
    let hello = recv(&mut reader)?;
    if let Some(e) = &hello.error {
        return Err(anyhow!("握手失败: {} {}", e.code, e.message));
    }

    send(
        &mut writer,
        &proto::Request {
            id: "2".into(),
            method: proto::methods::ENGINE_SHUTDOWN.into(),
            params: serde_json::Value::Null,
        },
    )?;
    let resp = recv(&mut reader)?;
    if let Some(e) = &resp.error {
        return Err(anyhow!("退出请求被拒绝: {} {}", e.code, e.message));
    }
    println!("[OK] 已请求 Core 退出");
    Ok(())
}
