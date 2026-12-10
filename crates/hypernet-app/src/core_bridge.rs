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
use std::sync::atomic::{AtomicUsize, Ordering};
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
    /// 真实接管任务列表（download.list），UI 任务卡数据源。
    #[serde(default)]
    pub downloads: Vec<proto::DownloadStatusResult>,
    /// 进程级连接与经代理吞吐（app.stats），应用加速页数据源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<proto::AppStatsResult>,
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
    let hello_result: proto::HelloResult = serde_json::from_value(
        hello_resp
            .result
            .ok_or_else(|| "握手无 result".to_string())?,
    )
    .map_err(|e| format!("握手结果解析失败: {e}"))?;

    // 两阶段认证：hello 发 challenge，auth 原样回传
    let auth = proto::Request {
        id: "rpc-auth".into(),
        method: proto::methods::ENGINE_AUTH.into(),
        params: serde_json::to_value(proto::AuthParams {
            session_id: hello_result.session_id,
            challenge: hello_result.challenge,
        })
        .map_err(|e| e.to_string())?,
    };
    send(&mut writer, &auth)?;
    let auth_resp = recv(&mut reader)?;
    if let Some(e) = auth_resp.error {
        return Err(format!("两阶段认证失败: {} {}", e.code, e.message));
    }
    let authed = auth_resp
        .result
        .as_ref()
        .and_then(|v| v.get("authenticated"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !authed {
        return Err("两阶段认证未确认".into());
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

/// 正在进行中的 RPC 线程数上限（复审 R9）。
///
/// Core 卡死时，超时只能让 UI 先返回，无法杀死仍阻塞在管道读上的线程。
/// 用一个上限把“被遗弃的线程/句柄”限制在常数个：线程结束时计数归还，
/// 后续调用自然恢复。
const MAX_IN_FLIGHT_RPC: usize = 4;
static IN_FLIGHT_RPC: AtomicUsize = AtomicUsize::new(0);

struct RpcFlightGuard;
impl Drop for RpcFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT_RPC.fetch_sub(1, Ordering::Relaxed);
    }
}

fn run_with_timeout<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let mut current = IN_FLIGHT_RPC.load(Ordering::Relaxed);
    loop {
        if current >= MAX_IN_FLIGHT_RPC {
            return Err("Core 无响应（已有后台调用在等待，稍后重试）".to_string());
        }
        match IN_FLIGHT_RPC.compare_exchange_weak(
            current,
            current + 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _guard = RpcFlightGuard;
        let _ = tx.send(f());
    });
    rx.recv_timeout(timeout)
        .map_err(|_| "Core 无响应（超时）".to_string())?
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
                // 下载任务是 UI 任务卡的唯一真实数据源；失败时给空列表，
                // 由前端保留演示卡而非误判 Core 离线。
                let downloads = fetch_downloads().unwrap_or_default();
                // 应用加速统计：失败时给 None，前端保留"未接入"而非显示 0。
                let apps = run_with_timeout(FAST_TIMEOUT, || {
                    rpc_call(proto::methods::APP_STATS, serde_json::Value::Null)
                })
                .ok()
                .and_then(|v| serde_json::from_value::<proto::AppStatsResult>(v).ok());
                CoreProbe {
                    running: true,
                    status: Some(status),
                    tunnel,
                    downloads,
                    apps,
                    error: None,
                }
            }
            Err(e) => CoreProbe {
                running: true,
                status: None,
                tunnel: None,
                downloads: Vec::new(),
                apps: None,
                error: Some(format!("状态字段解析失败: {e}")),
            },
        },
        Err(e) => CoreProbe {
            running: false,
            status: None,
            tunnel: None,
            downloads: Vec::new(),
            apps: None,
            error: Some(e),
        },
    }
}

/// 读取全部接管任务（download.list）。单独封装以便超时/解析失败时降级为空。
fn fetch_downloads() -> Result<Vec<proto::DownloadStatusResult>, String> {
    let v = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::DOWNLOAD_LIST, serde_json::Value::Null)
    })?;
    let list: proto::DownloadListResult =
        serde_json::from_value(v).map_err(|e| format!("download.list 解析失败: {e}"))?;
    Ok(list.tasks)
}

/// 启动数据面。
///
/// 不再把用户目录下的 tun2socks 路径传给服务（复审 R7）：服务以 LocalSystem
/// 运行，只接受 Core 安装目录或 `HYPERNET_TUN2SOCKS_DIR` 内的受控路径。
/// 显式参数仅用于控制台/开发场景；生产安装把 tun2socks.exe 放到 Core 同目录即可。
#[tauri::command]
pub async fn tunnel_start(tun2socks_path: Option<String>) -> TunnelRpc {
    let cfg = hypernet_config::EngineConfig::load();
    let if_indices = if cfg.if_indices.is_empty() {
        tunnel_if_indices()
    } else {
        cfg.if_indices.clone()
    };
    let params = serde_json::json!({
        "tun_name": cfg.tun_name,
        "tun_ip": cfg.tun_ip,
        "if_indices": if_indices,
        "proxy_port": cfg.proxy_port,
        "tun2socks_path": tun2socks_path,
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

/// 仅启动内置代理（E1 系统代理模式，不建 TUN）。
#[tauri::command]
pub async fn proxy_start(port: u16) -> TunnelRpc {
    let cfg = hypernet_config::EngineConfig::load();
    let if_indices = if cfg.if_indices.is_empty() {
        tunnel_if_indices()
    } else {
        cfg.if_indices.clone()
    };
    let params = serde_json::json!({
        "if_indices": if_indices,
        "proxy_port": port,
    });
    let r = run_with_timeout(TUNNEL_START_TIMEOUT, || {
        rpc_call(proto::methods::PROXY_START, params)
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

/// 停止内置代理（E1 模式）。
#[tauri::command]
pub async fn proxy_stop() -> TunnelRpc {
    let r = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::PROXY_STOP, serde_json::Value::Null)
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

/// 启用 Windows 系统代理（仅 HTTPS，HKCU，不改路由）。
#[tauri::command]
pub fn system_proxy_enable(port: u16) -> Result<(), String> {
    crate::sysproxy::enable(port)
}

/// 还原 Windows 系统代理。
#[tauri::command]
pub fn system_proxy_disable() -> Result<(), String> {
    crate::sysproxy::disable()
}

/// 查询系统代理状态。
#[tauri::command]
pub fn system_proxy_status() -> Result<crate::sysproxy::Status, String> {
    crate::sysproxy::status()
}

/// 查询生效配置（文件 + 环境变量），供 UI 的默认端口等使用。
#[tauri::command]
pub fn engine_config() -> hypernet_config::EngineConfig {
    hypernet_config::EngineConfig::load()
}

/// 取消接管下载任务。
///
/// UI 的取消按钮必须真正下发到 Core：仅本地移除任务卡无效，下一秒
/// `core_probe` 会从 `download.list` 拉回仍在运行的任务，表现为"取消后
/// 又被重新添加、不断重试"。返回 Core 是否确认取消。
#[tauri::command]
pub async fn download_cancel(task_id: String) -> bool {
    let params = serde_json::json!({ "task_id": task_id });
    let result = run_with_timeout(FAST_TIMEOUT, move || {
        rpc_call(proto::methods::DOWNLOAD_CANCEL, params)
    });
    // rpc_call 已把 error 响应转为 Err；成功时 result 是 DownloadStatusResult。
    // 确认 state=canceled 才算真正取消（防止 task_not_found 被误判为成功）。
    match result {
        Ok(v) => v
            .get("state")
            .and_then(|s| s.as_str())
            .map(|s| s == "canceled")
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// 在系统文件管理器中打开目录（用于「完成后打开文件夹」/「保存位置」）。
///
/// 只允许打开**已存在的目录**，不接受任意文件或 URL，避免被前端误用。
#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.is_dir() {
        return Err(format!("不是有效目录: {path}"));
    }
    std::process::Command::new("explorer.exe")
        .arg(p)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开目录失败: {e}"))
}

/// Native Messaging 桥接注册状态（应用加速页扩展卡片的真实数据源）。
///
/// 只报告可证实的事实：Chrome / Edge 是否注册了 host、manifest 的
/// `allowed_origins` 是否已填入真实扩展 ID（而非占位符）。浏览器扩展
/// 本身是否启用，桌面端无法可靠探测，不再写死「v1.0.2 已启用」。
#[derive(Serialize)]
pub struct BridgeStatus {
    pub chrome_registered: bool,
    pub edge_registered: bool,
    /// manifest 存在且 allowed_origins 已替换为真实扩展 ID。
    pub origin_configured: bool,
    pub manifest_path: Option<String>,
}

fn reg_key_exists(path: &str) -> bool {
    std::process::Command::new("reg")
        .args(["query", path])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[tauri::command]
pub fn bridge_status() -> BridgeStatus {
    const HOST: &str = "com.hypernet.bridge";
    let chrome = reg_key_exists(&format!(
        r"HKCU\Software\Google\Chrome\NativeMessagingHosts\{HOST}"
    ));
    let edge = reg_key_exists(&format!(
        r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\{HOST}"
    ));

    let manifest = std::env::var_os("LOCALAPPDATA")
        .map(|l| std::path::PathBuf::from(l).join(r"HyPerNet\native-host\com.hypernet.bridge.json"));
    let manifest_path = manifest.as_ref().map(|p| p.to_string_lossy().into_owned());
    let origin_configured = manifest
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("allowed_origins")?
                .get(0)?
                .as_str()
                .map(|o| !o.contains("REPLACE") && o.contains("chrome-extension://"))
        })
        .unwrap_or(false);

    BridgeStatus {
        chrome_registered: chrome,
        edge_registered: edge,
        origin_configured,
        manifest_path,
    }
}
