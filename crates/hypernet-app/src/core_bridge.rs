//! Core 服务 RPC 代理：WebView 无法直接打开命名管道，这里做一层转发。
//!
//! 每次调用都是「连一次、握手、执行、断开」的短连接——频率低（秒级），
//! 不会因 Core 重启而持有失效句柄。所有调用在独立线程里限时执行，
//! 避免 Core 卡住时拖住 Tauri 的 IPC 处理。
//!
//! 超时分级：status/stop 毫秒级返回（2s）；tunnel.start 要等适配器出现
//! 和 DAD 完成（P0-2/P0-4 实测约 4~6 秒），给 25 秒。

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use hypernet_protocol as proto;
use serde::Serialize;

const FAST_TIMEOUT: Duration = Duration::from_secs(3);
const TUNNEL_START_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Serialize)]
pub struct CoreProbe {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<proto::StatusResult>,
    /// `TunnelStatusResult`（原样透传给前端）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// tunnel RPC 的统一响应：成功回 Core 的 TunnelStatusResult，失败回错误。
#[derive(Serialize)]
pub struct TunnelRpc {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn send(w: &mut impl Write, req: &proto::Request) -> Result<(), String> {
    let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    w.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    w.write_all(b"\n").map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())
}

fn recv(r: &mut impl BufRead) -> Result<proto::Response, String> {
    let mut line = String::new();
    let n = r.read_line(&mut line).map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("Core 关闭了连接".into());
    }
    serde_json::from_str(line.trim()).map_err(|e| format!("响应解析失败: {e}"))
}

/// 一次完整的 RPC 调用（连接 → 握手 → method → 解包 result）。
fn rpc_call(method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(proto::CORE_PIPE_PATH)
        .map_err(|e| format!("无法连接管道（Core 未运行？）: {e}"))?;
    let mut writer = file.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file);

    let hello = proto::Request {
        id: "rpc-1".into(),
        method: proto::methods::ENGINE_HELLO.into(),
        params: serde_json::to_value(proto::HelloParams {
            protocol: proto::PROTOCOL_VERSION,
            client: proto::ClientType::Ui,
            client_version: env!("CARGO_PKG_VERSION").into(),
        })
        .map_err(|e| e.to_string())?,
    };
    send(&mut writer, &hello)?;
    let hello_resp = recv(&mut reader)?;
    if let Some(e) = hello_resp.error {
        return Err(format!("握手失败: {} {}", e.code, e.message));
    }

    let req = proto::Request {
        id: "rpc-2".into(),
        method: method.into(),
        params,
    };
    send(&mut writer, &req)?;
    let resp = recv(&mut reader)?;
    if let Some(e) = resp.error {
        return Err(format!("{} 失败: {} {}", method, e.code, e.message));
    }
    resp.result.ok_or_else(|| "响应缺少 result".to_string())
}

fn run_with_timeout<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(timeout)
        .map_err(|_| "Core 无响应（超时）".to_string())?
}

/// UI 侧默认 tun2socks 路径。UI 是用户态进程，`%USERPROFILE%` 是对的；
/// 服务端（LocalSystem）拿到的只是这条路径的字符串。
fn default_tun2socks() -> Option<String> {
    std::env::var("USERPROFILE")
        .ok()
        .map(|u| format!("{u}\\go\\bin\\tun2socks.exe"))
        .filter(|p| std::path::Path::new(p).exists())
}

/// Core 状态探测（status + tunnel 状态合并）。
#[tauri::command]
pub async fn core_probe() -> CoreProbe {
    let r = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::ENGINE_STATUS, serde_json::Value::Null)
    });
    match r {
        Ok(v) => match serde_json::from_value::<proto::StatusResult>(v) {
            Ok(status) => {
                let tunnel = run_with_timeout(FAST_TIMEOUT, || {
                    rpc_call(proto::methods::TUNNEL_STATUS, serde_json::Value::Null)
                })
                .ok();
                CoreProbe {
                    running: true,
                    status: Some(status),
                    tunnel,
                    error: None,
                }
            }
            Err(e) => CoreProbe {
                running: true,
                status: None,
                tunnel: None,
                error: Some(format!("状态字段解析失败: {e}")),
            },
        },
        Err(e) => CoreProbe {
            running: false,
            status: None,
            tunnel: None,
            error: Some(e),
        },
    }
}

/// 启动数据面。
#[tauri::command]
pub async fn tunnel_start(tun2socks_path: Option<String>) -> TunnelRpc {
    let path = tun2socks_path.or_else(default_tun2socks);
    let params = serde_json::json!({
        "tun_name": "HyPerNet",
        "tun_ip": "10.99.0.1",
        // 出口池：与 CLI 默认一致；产品阶段改为持久化配置
        "if_indices": tunnel_if_indices(),
        "proxy_port": 8080,
        "tun2socks_path": path,
    });
    let r = run_with_timeout(TUNNEL_START_TIMEOUT, || {
        rpc_call(proto::methods::TUNNEL_START, params)
    });
    match r {
        Ok(v) => TunnelRpc {
            ok: true,
            result: Some(v),
            error: None,
        },
        Err(e) => TunnelRpc {
            ok: false,
            result: None,
            error: Some(e),
        },
    }
}

/// 出口池 IfIndex：优先 HYPERNET_IF_INDEXES 环境变量；缺省时**动态枚举**
/// 候选物理网卡（审查 MN-4：原硬编码 11,14 是验证机取值，绝大多数机器上
/// 不存在）。枚举失败或无候选时返回空，由 Core 端报可读错误。
fn tunnel_if_indices() -> Vec<u32> {
    if let Ok(v) = std::env::var("HYPERNET_IF_INDEXES") {
        let idx: Vec<u32> = v
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if !idx.is_empty() {
            return idx;
        }
    }
    hypernet_nics::enumerate_adapters()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.is_candidate() && !a.looks_virtual)
        .take(3)
        .map(|a| a.if_index)
        .collect()
}

/// 停止数据面。
#[tauri::command]
pub async fn tunnel_stop() -> TunnelRpc {
    let r = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::TUNNEL_STOP, serde_json::Value::Null)
    });
    match r {
        Ok(v) => TunnelRpc {
            ok: true,
            result: Some(v),
            error: None,
        },
        Err(e) => TunnelRpc {
            ok: false,
            result: None,
            error: Some(e),
        },
    }
}

/// 查询数据面状态。
#[tauri::command]
pub async fn tunnel_status() -> TunnelRpc {
    let r = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::TUNNEL_STATUS, serde_json::Value::Null)
    });
    match r {
        Ok(v) => TunnelRpc {
            ok: true,
            result: Some(v),
            error: None,
        },
        Err(e) => TunnelRpc {
            ok: false,
            result: None,
            error: Some(e),
        },
    }
}
