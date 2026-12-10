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

/// 完成 hello + auth 两阶段握手，返回 hello 结果。
fn handshake(w: &mut impl Write, r: &mut impl BufRead) -> Result<proto::HelloResult> {
    send(
        w,
        &proto::Request {
            id: "hello".into(),
            method: proto::methods::ENGINE_HELLO.into(),
            params: serde_json::to_value(proto::HelloParams {
                protocol: proto::PROTOCOL_VERSION,
                client: proto::ClientType::Ui,
                client_version: env!("CARGO_PKG_VERSION").into(),
            })?,
        },
    )?;
    let hello = recv(r)?;
    if let Some(e) = &hello.error {
        return Err(anyhow!("握手失败: {} {}", e.code, e.message));
    }
    let result: proto::HelloResult =
        serde_json::from_value(hello.result.ok_or_else(|| anyhow!("握手无 result"))?)?;

    send(
        w,
        &proto::Request {
            id: "auth".into(),
            method: proto::methods::ENGINE_AUTH.into(),
            params: serde_json::to_value(proto::AuthParams {
                session_id: result.session_id.clone(),
                challenge: result.challenge.clone(),
            })?,
        },
    )?;
    let auth = recv(r)?;
    if let Some(e) = &auth.error {
        return Err(anyhow!("两阶段认证失败: {} {}", e.code, e.message));
    }
    let ok = auth
        .result
        .as_ref()
        .and_then(|v| v.get("authenticated"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !ok {
        return Err(anyhow!("两阶段认证未确认"));
    }
    Ok(result)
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

    // 2) hello + auth 两阶段握手
    let hello_result = handshake(&mut writer, &mut reader)?;
    println!(
        "[OK] 握手+认证 session={} protocol={} mode={} server={}",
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

    handshake(&mut writer, &mut reader)?;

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

/// 通用 RPC 调用：握手一次，然后执行指定方法。
fn rpc_call(pipe_path: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
    eprintln!("[cli] 连接管道…");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_path)
        .with_context(|| format!("无法连接管道 {pipe_path}（Core 是否在运行？）"))?;
    eprintln!("[cli] 已连接");
    let mut writer = file.try_clone()?;
    let mut reader = BufReader::new(file);

    handshake(&mut writer, &mut reader)?;
    eprintln!("[cli] 握手+认证完成，发送 {method}…");

    send(
        &mut writer,
        &proto::Request {
            id: "2".into(),
            method: method.into(),
            params,
        },
    )?;
    eprintln!("[cli] {method} 已发送，等待响应…");
    let resp = recv(&mut reader)?;
    eprintln!("[cli] 收到响应");
    if let Some(e) = &resp.error {
        return Err(anyhow!("{} 失败: {} {}", method, e.code, e.message));
    }
    Ok(resp.result.unwrap_or(serde_json::Value::Null))
}

/// 默认出口 IfIndex：环境变量 > 配置文件 > 动态枚举候选物理网卡（最多 3 条）。
fn default_if_indices() -> Vec<u32> {
    if let Ok(v) = std::env::var("HYPERNET_IF_INDEXES") {
        let idx: Vec<u32> = v
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if !idx.is_empty() {
            return idx;
        }
    }
    let cfg = hypernet_config::EngineConfig::load();
    if !cfg.if_indices.is_empty() {
        return cfg.if_indices;
    }
    hypernet_nics::enumerate_adapters()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.is_candidate() && !a.looks_virtual)
        .take(3)
        .map(|a| a.if_index)
        .collect()
}

/// 默认测试参数：名称/地址/端口来自配置（文件 + 环境变量）。
fn default_tunnel_params(tun2socks: Option<String>) -> serde_json::Value {
    let cfg = hypernet_config::EngineConfig::load();
    let if_indices = if cfg.if_indices.is_empty() {
        default_if_indices()
    } else {
        cfg.if_indices.clone()
    };
    serde_json::json!({
        "tun_name": cfg.tun_name,
        "tun_ip": cfg.tun_ip,
        "if_indices": if_indices,
        "proxy_port": cfg.proxy_port,
        "tun2socks_path": tun2socks,
    })
}

/// 仅启动内置代理（E1 系统代理模式，不建 TUN、不改路由）。
///
/// `if_indices` 为空时回退配置默认（EngineConfig.if_indices）。
pub fn proxy_start(pipe_path: &str, port: u16, if_indices: &[u32]) -> Result<()> {
    let indices = if if_indices.is_empty() {
        let cfg = default_if_indices();
        if cfg.is_empty() {
            return Err(anyhow!("未找到候选出口网卡，请设置 HYPERNET_IF_INDEXES"));
        }
        cfg
    } else {
        if_indices.to_vec()
    };
    let params = serde_json::json!({
        "if_indices": indices,
        "proxy_port": port,
    });
    let r = rpc_call(pipe_path, proto::methods::PROXY_START, params)?;
    println!("[OK] {}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// 停止内置代理。
pub fn proxy_stop(pipe_path: &str) -> Result<()> {
    let r = rpc_call(pipe_path, proto::methods::PROXY_STOP, serde_json::Value::Null)?;
    println!("[OK] {}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// 查询内置代理状态。
pub fn proxy_status(pipe_path: &str) -> Result<()> {
    let r = rpc_call(
        pipe_path,
        proto::methods::PROXY_STATUS,
        serde_json::Value::Null,
    )?;
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// `--tunnel-start [tun2socks路径]`：启动数据面并打印状态。
pub fn tunnel_start(pipe_path: &str, tun2socks: Option<String>) -> Result<()> {
    println!("正在启动数据面（等适配器 + DAD，约 5~8 秒）…");
    let r = rpc_call(pipe_path, proto::methods::TUNNEL_START, default_tunnel_params(tun2socks))?;
    println!("[OK] {}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// `--tunnel-stop`：停止数据面。
pub fn tunnel_stop(pipe_path: &str) -> Result<()> {
    let r = rpc_call(pipe_path, proto::methods::TUNNEL_STOP, serde_json::Value::Null)?;
    println!("[OK] {}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// `--tunnel-status`：查询数据面状态。
pub fn tunnel_status(pipe_path: &str) -> Result<()> {
    let r = rpc_call(pipe_path, proto::methods::TUNNEL_STATUS, serde_json::Value::Null)?;
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// `--download-list`：列出全部接管任务（含每出口字节贡献，诊断/回归用）。
pub fn download_list(pipe_path: &str) -> Result<()> {
    let r = rpc_call(pipe_path, proto::methods::DOWNLOAD_LIST, serde_json::Value::Null)?;
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// `--app-stats`：进程级连接数与经代理吞吐（应用加速诊断）。
pub fn app_stats(pipe_path: &str) -> Result<()> {
    let r = rpc_call(pipe_path, proto::methods::APP_STATS, serde_json::Value::Null)?;
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

/// `--diagnostic [输出路径]`：一键诊断包（P3 §8.1）。
///
/// 传路径时把结构化快照写入该文件（UTF-8 JSON），不传则打印到 stdout。
/// 导出目录须已存在；失败返回明确错误，不静默吞掉。
pub fn diagnostic_run(pipe_path: &str, out: Option<&str>) -> Result<()> {
    let r = rpc_call(pipe_path, proto::methods::DIAGNOSTIC_RUN, serde_json::Value::Null)?;
    let text = serde_json::to_string_pretty(&r)?;
    match out {
        Some(path) => {
            std::fs::write(path, format!("{text}\n"))
                .map_err(|e| anyhow::anyhow!("写入诊断包 {path} 失败: {e}"))?;
            println!("诊断包已导出: {path}");
        }
        None => println!("{text}"),
    }
    Ok(())
}

/// `--download-cancel <task_id>`：取消接管任务（诊断/回归用，与 UI 取消按钮同 RPC）。
pub fn download_cancel(pipe_path: &str, task_id: &str) -> Result<()> {
    let params = serde_json::json!({ "task_id": task_id });
    let r = rpc_call(pipe_path, proto::methods::DOWNLOAD_CANCEL, params)?;
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}
