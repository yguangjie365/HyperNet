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
    /// `ProxyStatusResult`（原样透传给前端）。链路开关会自动准备内置代理，
    /// UI 必须据此显示真实入口状态，而不是只看 HKCU 系统代理意图。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<serde_json::Value>,
    /// 真实接管任务列表（download.list），UI 任务卡数据源。
    #[serde(default)]
    pub downloads: Vec<proto::DownloadStatusResult>,
    /// download.list 因 64 KiB 帧预算被裁剪/摘要化时为 true，UI 需如实提示。
    #[serde(default)]
    pub downloads_truncated: bool,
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
        .map_err(|e| {
            // 审查建议 7：区分「服务未启动」与「服务在跑但管道权限不足」。
            // Windows 错误码 5 = ERROR_ACCESS_DENIED：服务模式 install.sid 缺失时
            // DACL fail-closed 只留 SYSTEM/Administrators，普通 UI 连不上——
            // 给出可操作的引导，而不是笼统的「Core 未运行」误导用户。
            if e.raw_os_error() == Some(5) {
                return "无法连接管道：权限不足（服务可能已在运行，但 install.sid 缺失导致 DACL 收紧）。请以管理员身份重新运行 hypernet-core.exe --install 恢复访问".to_string();
            }
            format!("无法连接管道（Core 未运行？）: {e}")
        })?;
    // 服务端身份认证（防 Potato 提权）：必须在发送任何字节之前完成。
    // 失败即断开，不给伪造服务端读到 hello/auth 的机会。
    hypernet_ipc_auth::verify_pipe_server_file(&file)
        .map_err(|e| format!("Core 管道服务端身份认证失败，已断开（未发送任何数据）: {e:#}"))?;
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
                let proxy = run_with_timeout(FAST_TIMEOUT, || {
                    rpc_call(proto::methods::PROXY_STATUS, serde_json::Value::Null)
                })
                .ok();
                // 下载任务是 UI 任务卡的唯一真实数据源；失败时给空列表，
                // 由前端保留演示卡而非误判 Core 离线。
                let (downloads, downloads_truncated) = fetch_downloads().unwrap_or_default();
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
                    proxy,
                    downloads,
                    downloads_truncated,
                    apps,
                    error: None,
                }
            }
            Err(e) => CoreProbe {
                running: true,
                status: None,
                tunnel: None,
                proxy: None,
                downloads: Vec::new(),
                downloads_truncated: false,
                apps: None,
                error: Some(format!("状态字段解析失败: {e}")),
            },
        },
        Err(e) => CoreProbe {
            running: false,
            status: None,
            tunnel: None,
            proxy: None,
            downloads: Vec::new(),
            downloads_truncated: false,
            apps: None,
            error: Some(e),
        },
    }
}

/// 读取全部接管任务（download.list）及其裁剪标志。
/// 单独封装以便超时/解析失败时降级为空列表。
fn fetch_downloads() -> Result<(Vec<proto::DownloadStatusResult>, bool), String> {
    let v = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::DOWNLOAD_LIST, serde_json::Value::Null)
    })?;
    let list: proto::DownloadListResult =
        serde_json::from_value(v).map_err(|e| format!("download.list 解析失败: {e}"))?;
    Ok((list.tasks, list.truncated))
}

/// 启动数据面。
///
/// T-18：桌面端**不接受**前端传入的 tun2socks 路径。服务模式以 LocalSystem
/// 运行，若渲染进程被注入并传入受控目录下同名 exe，就会借 Core 提权执行任意
/// 代码。生产/控制台统一由 Core 按安装目录或 `HYPERNET_TUN2SOCKS_DIR` 解析。
#[tauri::command]
pub async fn tunnel_start(if_indices: Option<Vec<u32>>) -> TunnelRpc {
    let cfg = hypernet_config::EngineConfig::load();
    let if_indices = match resolve_if_indices(if_indices, &cfg) {
        Ok(v) => v,
        Err(e) => {
            return TunnelRpc {
                ok: false,
                result: None,
                error: Some(e),
            }
        }
    };
    let params = serde_json::json!({
        "tun_name": cfg.tun_name,
        "tun_ip": cfg.tun_ip,
        "if_indices": if_indices,
        "proxy_port": cfg.proxy_port,
        "tun2socks_path": null,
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
///
/// HN-04：环境变量路径与动态枚举共用同一套过滤（`is_candidate` 且非
/// `looks_virtual`）。旧实现直接返回解析结果，可指定一张 Up+IPv4 的虚拟
/// 网卡（如 tun2socks 自己）绕过物理网卡判定，形成出口环路。
fn tunnel_if_indices() -> Vec<u32> {
    let candidates: Vec<u32> = hypernet_nics::enumerate_adapters()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.is_candidate() && !a.looks_virtual)
        // 审查 H-01：原实现在此硬编码 `.take(3)`，会在动态枚举路径静默
        // 截断候选出口。UI 侧链路选择最多 3 条，但两侧过滤规则不同
        // （UI 排除蓝牙/Hyper-V 等、Core 仅按 is_candidate+looks_virtual），
        // 排序靠后的用户勾选链路可能被无条件丢弃，且 resolve_if_indices
        // 只判空不判缺失，形成"上层成功、下层未生效"。这里返回全部候选，
        // 由 resolve_requested_indices 按用户子集精确校验并 fail-closed。
        .map(|a| a.if_index)
        .collect();
    if let Ok(v) = std::env::var("HYPERNET_IF_INDEXES") {
        let idx: Vec<u32> = v
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if !idx.is_empty() {
            let filtered: Vec<u32> = idx
                .iter()
                .copied()
                .filter(|i| candidates.contains(i))
                .collect();
            if !filtered.is_empty() {
                return filtered;
            }
            // 全部被过滤（虚拟/已下线）：回退动态枚举，避免调试配置静默失效。
        }
    }
    candidates
}

/// 把用户勾选的 IfIndex 子集映射到当前候选物理网卡集合（纯函数，便于单测）。
///
/// fail-closed：只要 want 中有任一 IfIndex 不在 allowed 中（已拔掉、被判为
/// 虚拟网卡、或枚举变化），就返回 Err 并列出被拒项，不静默丢弃后仍报成功。
fn resolve_requested_indices(want: &[u32], allowed: &[u32]) -> Result<Vec<u32>, String> {
    let picked: Vec<u32> = allowed
        .iter()
        .copied()
        .filter(|i| want.contains(i))
        .collect();
    if picked.is_empty() {
        return Err("所选链路没有可用物理网卡，至少保留一条已启用链路".into());
    }
    let rejected: Vec<u32> = want
        .iter()
        .copied()
        .filter(|i| !allowed.contains(i))
        .collect();
    if !rejected.is_empty() {
        return Err(format!(
            "所选链路含不可用网卡（IfIndex {:?}），请刷新链路列表后重试",
            rejected
        ));
    }
    Ok(picked)
}

/// 解析实际启用的出口 IfIndex。
///
/// 前端链路开关传来的子集必须是当前候选物理网卡的子集——绝不直接采信
/// WebView 传入的任意 IfIndex（可能指向虚拟网卡或刚拔掉的适配器）。
/// 未传子集时沿用配置文件/环境变量，保持既有启动行为。
fn resolve_if_indices(
    requested: Option<Vec<u32>>,
    cfg: &hypernet_config::EngineConfig,
) -> Result<Vec<u32>, String> {
    if let Some(want) = requested {
        let allowed = tunnel_if_indices();
        return resolve_requested_indices(&want, &allowed);
    }
    if !cfg.if_indices.is_empty() {
        return Ok(cfg.if_indices.clone());
    }
    Ok(tunnel_if_indices())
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

/// 以已校验的出口子集启动内置代理（不写 HKCU、不建 TUN）。
///
/// 供链路开关在"入口未启用"时准备出口池使用：接管下载据此拿到真实
/// 源 IP，才能把字节归属到用户选中的物理网卡。
async fn proxy_start_with_indices(port: u16, indices: Vec<u32>) -> TunnelRpc {
    let params = serde_json::json!({
        "if_indices": indices,
        "proxy_port": port,
    });
    match run_with_timeout(TUNNEL_START_TIMEOUT, || {
        rpc_call(proto::methods::PROXY_START, params)
    }) {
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
pub async fn proxy_start(port: u16, if_indices: Option<Vec<u32>>) -> TunnelRpc {
    let cfg = hypernet_config::EngineConfig::load();
    let if_indices = match resolve_if_indices(if_indices, &cfg) {
        Ok(v) => v,
        Err(e) => {
            return TunnelRpc {
                ok: false,
                result: None,
                error: Some(e),
            }
        }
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

/// 应用用户在设置页选择的链路子集。
///
/// 旧实现只在前端改 `Link.enabled`，Core 的出口池完全不知情：禁用 LAN 后
/// 下载仍绑定 LAN。这里把已校验的 IfIndex 子集下发到正在运行的数据面：
/// - TUN 模式：重调 `engine.tunnel.start`，Core 检测到 if_indices 变化会
///   重建内置代理与调度池；
/// - E1 系统代理：重调 `engine.proxy.start`；
/// - 数据面未启动：返回 ok，由下次启动 tunnel/proxy 时带上同一子集生效。
#[tauri::command]
pub async fn set_link_indices(if_indices: Vec<u32>) -> TunnelRpc {
    let cfg = hypernet_config::EngineConfig::load();
    let indices = match resolve_if_indices(Some(if_indices), &cfg) {
        Ok(v) => v,
        Err(e) => {
            return TunnelRpc {
                ok: false,
                result: None,
                error: Some(e),
            }
        }
    };

    let tunnel = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::TUNNEL_STATUS, serde_json::Value::Null)
    })
    .ok();
    let tunnel_running = tunnel
        .as_ref()
        .and_then(|v| v.get("running"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let (method, params) = if tunnel_running {
        (
            proto::methods::TUNNEL_START,
            serde_json::json!({
                "tun_name": cfg.tun_name,
                "tun_ip": cfg.tun_ip,
                "if_indices": indices,
                "proxy_port": cfg.proxy_port,
                "tun2socks_path": null,
            }),
        )
    } else {
        let proxy = run_with_timeout(FAST_TIMEOUT, || {
            rpc_call(proto::methods::PROXY_STATUS, serde_json::Value::Null)
        })
        .ok();
        let proxy_running = proxy
            .as_ref()
            .and_then(|v| v.get("running"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // TUN 与系统代理都未运行时，链路开关仍必须真正改变数据面，否则
        // 下载接管取不到出口 IP，只能直连并在 UI 显示"未归属"。这里以
        // 用户勾选的子集启动内置代理（不写 HKCU 系统代理、不建 TUN，不需
        // 管理员）：它只负责建立出口池，供 `download.start` 绑定源 IP。
        if !proxy_running {
            return proxy_start_with_indices(cfg.proxy_port, indices).await;
        }
        let port = proxy
            .as_ref()
            .and_then(|v| v.get("port"))
            .and_then(|v| v.as_u64())
            .unwrap_or(cfg.proxy_port as u64) as u16;
        (
            proto::methods::PROXY_START,
            serde_json::json!({
                "if_indices": indices,
                "proxy_port": port,
            }),
        )
    };

    let r = run_with_timeout(TUNNEL_START_TIMEOUT, || rpc_call(method, params));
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

/// 清除 Core 中所有终态接管任务（完成/失败/取消），供 UI 手动清理列表。
/// 返回实际清除数量。失败返回 Err，由 UI 下次 core_probe 自然回填。
#[tauri::command]
pub async fn download_clear_completed() -> Result<usize, String> {
    let result = run_with_timeout(FAST_TIMEOUT, move || {
        rpc_call(proto::methods::DOWNLOAD_CLEAR_COMPLETED, serde_json::json!({}))
    });
    match result {
        Ok(v) => Ok(v.get("removed").and_then(|n| n.as_u64()).unwrap_or(0) as usize),
        Err(e) => Err(e.to_string()),
    }
}

/// 清除单条终态接管任务（v4.81）。活跃任务由 Core 拒绝，UI 侧应先取消。
#[tauri::command]
pub async fn download_clear(task_id: String) -> Result<(), String> {
    let result = run_with_timeout(FAST_TIMEOUT, move || {
        rpc_call(
            proto::methods::DOWNLOAD_CLEAR,
            serde_json::json!({ "taskId": task_id }),
        )
    });
    result.map(|_| ()).map_err(|e| e.to_string())
}

/// 在系统文件管理器中打开目录（用于「完成后打开文件夹」/「保存位置」）。
///
/// T-19：仅接受**已存在且可证实为本应用任务落盘目录或用户下载目录**的路径。
/// 不能因为 UI 内部调用就信任任意输入——渲染进程一旦被注入，
/// `reveal_path('C:\\Windows')` 不应成为可被利用的能力。
#[tauri::command]
pub async fn reveal_path(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.is_dir() {
        return Err(format!("不是有效目录: {path}"));
    }
    let target = p
        .canonicalize()
        .map_err(|e| format!("无法解析目录: {e}"))?;

    let mut allowed: Vec<std::path::PathBuf> = Vec::new();
    // 1) 用户下载目录（未安装/无任务时的常见落盘位置）。
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let downloads = std::path::PathBuf::from(profile).join("Downloads");
        if downloads.is_dir() {
            if let Ok(c) = downloads.canonicalize() {
                allowed.push(c);
            }
        }
    }
    // 2) 当前接管任务的实际保存目录（来自 Core 的 download.list）。
    if let Ok(v) = run_with_timeout(FAST_TIMEOUT, || {
        rpc_call(proto::methods::DOWNLOAD_LIST, serde_json::Value::Null)
    }) {
        if let Some(tasks) = v.get("tasks").and_then(|t| t.as_array()) {
            for task in tasks {
                if let Some(sp) = task.get("path").and_then(|s| s.as_str()) {
                    if let Some(parent) = std::path::Path::new(sp).parent() {
                        if parent.is_dir() {
                            if let Ok(c) = parent.canonicalize() {
                                allowed.push(c);
                            }
                        }
                    }
                }
            }
        }
    }
    if !allowed.iter().any(|root| target.starts_with(root)) {
        return Err("仅允许打开接管任务的保存目录或用户下载目录".to_string());
    }

    std::process::Command::new("explorer.exe")
        .arg(&target)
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
    /// manifest 存在且 allowed_origins 已填入真实扩展 ID。
    pub origin_configured: bool,
}

fn reg_exe() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    root.join(r"System32\reg.exe")
}

/// T-20：用绝对路径调用 reg.exe，避免 PATH 前置的同名程序劫持查询结果。
fn reg_key_exists(path: &str) -> bool {
    std::process::Command::new(reg_exe())
        .args(["query", path])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Chrome 扩展 ID 固定为 32 个小写 a–p 字符；占位符不算已配置。
fn is_real_extension_origin(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("chrome-extension://") else {
        return false;
    };
    let id = rest.trim_end_matches('/');
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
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
        .map(|l| std::path::PathBuf::from(l).join(r"HyperNet\native-host\com.hypernet.bridge.json"));
    // 只读 manifest 判断扩展 ID 是否配置好；不再把完整路径返回前端。
    let origin_configured = manifest
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("allowed_origins")?
                .get(0)?
                .as_str()
                .map(is_real_extension_origin)
        })
        .unwrap_or(false);

    BridgeStatus {
        chrome_registered: chrome,
        edge_registered: edge,
        origin_configured,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_origin_must_be_real_id() {
        assert!(is_real_extension_origin(
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/"
        ));
        assert!(!is_real_extension_origin(
            "chrome-extension://REPLACE_WITH_EXTENSION_ID/"
        ));
        assert!(!is_real_extension_origin("chrome-extension://short/"));
        assert!(!is_real_extension_origin("https://example.com"));
    }

    // 审查 H-01：用户勾选链路不得被静默丢弃。
    #[test]
    fn requested_indices_all_allowed() {
        let picked = resolve_requested_indices(&[11, 14], &[11, 14, 20]).unwrap();
        assert_eq!(picked, vec![11, 14]);
    }

    #[test]
    fn requested_indices_rejects_missing_link_no_silent_drop() {
        // 勾选第 4 条链路（20）不在候选集中：必须报错，而不是静默返回前 3 条。
        let err = resolve_requested_indices(&[11, 14, 20], &[11, 14]).unwrap_err();
        assert!(err.contains("20"), "错误信息应列出被拒的 IfIndex: {err}");
    }

    #[test]
    fn requested_indices_all_missing_fails_closed() {
        assert!(resolve_requested_indices(&[99], &[11, 14]).is_err());
    }

    #[test]
    fn requested_indices_preserves_allowed_order() {
        // 输出按候选枚举顺序，与下游出口池顺序一致。
        let picked = resolve_requested_indices(&[14, 11], &[11, 14, 20]).unwrap();
        assert_eq!(picked, vec![11, 14]);
    }
}
