//! Bridge → Core 命名管道客户端。
//!
//! 每次 Native Messaging 消息建立一条短连接：hello → auth → 目标方法 → 断开。
//! Core 侧授权基于进程路径（`GetNamedPipeClientProcessId`），因此 Bridge
//! 二进制必须位于授信目录（开发期用 HYPERNET_TRUSTED_CLIENT_DIRS 指向）。

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};

use anyhow::{anyhow, Context, Result};
use hypernet_protocol as proto;

use crate::CoreClient;

/// 真实 Core 客户端：每次 call 独立连接 + 两阶段认证。
pub struct PipeCoreClient;

impl CoreClient for PipeCoreClient {
    fn call(&mut self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, crate::CoreError> {
        call_core(method, params).map_err(|e| crate::CoreError {
            code: "core_error".into(),
            message: format!("{e:#}"),
        })
    }
}

fn send(w: &mut impl Write, req: &proto::Request) -> Result<()> {
    let line = serde_json::to_string(req)?;
    w.write_all(line.as_bytes())?;
    w.write_all(b"\n")?;
    w.flush()?;
    Ok(())
}

fn recv(r: &mut impl BufRead) -> Result<proto::Response> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Err(anyhow!("Core 关闭了连接"));
    }
    Ok(serde_json::from_str(line.trim())?)
}

/// 建立连接 → hello → auth → 调用目标方法 → 返回 result。
fn call_core(method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(proto::CORE_PIPE_PATH)
        .with_context(|| format!("无法连接 Core 管道 {}（Core 是否运行？）", proto::CORE_PIPE_PATH))?;

    // 服务端身份认证（防 Potato 提权）：必须在发送任何字节之前完成。
    // 若连到攻击者抢占的管道，下面的 hello/auth 帧会被恶意服务端读到，
    // 从而满足 ImpersonateNamedPipeClient 的「先读一条消息」前提。
    hypernet_ipc_auth::verify_pipe_server_file(&file)
        .context("Core 管道服务端身份认证失败，已断开（未发送任何数据）")?;

    let mut writer = file.try_clone()?;
    let mut reader = BufReader::new(file);

    // 1) hello
    send(
        &mut writer,
        &proto::Request {
            id: "hello".into(),
            method: proto::methods::ENGINE_HELLO.into(),
            params: serde_json::to_value(proto::HelloParams {
                protocol: proto::PROTOCOL_VERSION,
                client: proto::ClientType::Bridge,
                client_version: env!("CARGO_PKG_VERSION").into(),
            })?,
        },
    )?;
    let hello = recv(&mut reader)?;
    if let Some(e) = &hello.error {
        return Err(anyhow!("hello 失败: {} {}", e.code, e.message));
    }
    let hello_result: proto::HelloResult =
        serde_json::from_value(hello.result.ok_or_else(|| anyhow!("hello 无 result"))?)?;

    // 2) auth（用 hello 返回的 challenge）
    send(
        &mut writer,
        &proto::Request {
            id: "auth".into(),
            method: proto::methods::ENGINE_AUTH.into(),
            params: serde_json::to_value(proto::AuthParams {
                session_id: hello_result.session_id.clone(),
                challenge: hello_result.challenge.clone(),
            })?,
        },
    )?;
    let auth = recv(&mut reader)?;
    if let Some(e) = &auth.error {
        return Err(anyhow!("auth 失败: {} {}", e.code, e.message));
    }
    let authed = auth
        .result
        .as_ref()
        .and_then(|v| v.get("authenticated"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !authed {
        return Err(anyhow!("auth 未确认"));
    }

    // 3) 目标方法
    send(
        &mut writer,
        &proto::Request {
            id: "call".into(),
            method: method.into(),
            params,
        },
    )?;
    let resp = recv(&mut reader)?;
    if let Some(e) = resp.error {
        return Err(anyhow!("RPC {} 失败: {} {}", method, e.code, e.message));
    }
    Ok(resp.result.unwrap_or(serde_json::Value::Null))
}
