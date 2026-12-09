//! Core 服务探测：WebView 无法直接打开命名管道，这里做一层代理。
//!
//! 每次探测都是「连一次、握手、查状态、断开」，不复用长连接——
//! 探测频率低（秒级），短连接更简单且不会因 Core 重启而持有失效句柄。

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use hypernet_protocol as proto;
use serde::Serialize;

/// 探测超时：本地管道正常在毫秒级返回，超过说明 Core 卡住或未响应。
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Serialize)]
pub struct CoreProbe {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<proto::StatusResult>,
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

fn do_probe() -> Result<proto::StatusResult, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(proto::CORE_PIPE_PATH)
        .map_err(|e| format!("无法连接管道（Core 未运行？）: {e}"))?;
    let mut writer = file.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file);

    let hello = proto::Request {
        id: "probe-1".into(),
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

    let status = proto::Request {
        id: "probe-2".into(),
        method: proto::methods::ENGINE_STATUS.into(),
        params: serde_json::Value::Null,
    };
    send(&mut writer, &status)?;
    let status_resp = recv(&mut reader)?;
    if let Some(e) = status_resp.error {
        return Err(format!("状态查询失败: {} {}", e.code, e.message));
    }

    let result = status_resp.result.ok_or_else(|| "状态响应缺少 result".to_string())?;
    serde_json::from_value::<proto::StatusResult>(result).map_err(|e| format!("状态字段解析失败: {e}"))
}

/// 在独立线程里跑探测并限时等待，避免 Core 卡住时拖住 Tauri 的 IPC 处理。
#[tauri::command]
pub async fn core_probe() -> CoreProbe {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(do_probe());
    });

    match rx.recv_timeout(PROBE_TIMEOUT) {
        Ok(Ok(status)) => CoreProbe {
            running: true,
            status: Some(status),
            error: None,
        },
        Ok(Err(e)) => CoreProbe {
            running: false,
            status: None,
            error: Some(e),
        },
        Err(_) => CoreProbe {
            running: false,
            status: None,
            error: Some("探测超时（Core 无响应）".into()),
        },
    }
}
