//! 命名管道服务端：accept 循环 + 每连接一个会话线程。

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use hypernet_protocol as proto;

use crate::ipc::pipe::{self, PipeInstance};
use crate::{logging, process};
use crate::state::CoreState;

/// 接受连接的主循环。每连上一个客户端就新建一个实例继续等待。
pub fn accept_loop(state: Arc<CoreState>, path: &str) {
    loop {
        if state.is_shutting_down() {
            break;
        }

        let pipe_instance = match PipeInstance::create(path, pipe::DEFAULT_SDDL) {
            Ok(p) => p,
            Err(e) => {
                logging::error(format!("创建管道实例失败: {e}"));
                thread::sleep(Duration::from_millis(500));
                continue;
            }
        };

        match pipe_instance.wait_for_client() {
            Ok(()) => {
                if state.is_shutting_down() {
                    break;
                }
                let st = Arc::clone(&state);
                thread::spawn(move || handle_session(pipe_instance, st));
            }
            Err(e) => {
                logging::warn(format!("等待客户端连接失败: {e}"));
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    logging::info("accept 循环已退出");
}

fn handle_session(mut pipe: PipeInstance, state: Arc<CoreState>) {
    let pid = pipe.client_pid().unwrap_or(0);
    let image = process::image_path(pid).unwrap_or_else(|| "<unknown>".to_string());
    state.sessions.fetch_add(1, Ordering::AcqRel);
    let session_started = std::time::Instant::now();
    let mut handled: u64 = 0;

    let mut authed = false;
    let mut session_id = String::new();

    loop {
        if state.is_shutting_down() {
            break;
        }
        let line = match pipe.read_line() {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) => {
                logging::warn(format!("读取失败 pid={pid}: {e}"));
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        state.requests.fetch_add(1, Ordering::AcqRel);
        handled += 1;

        let response = match serde_json::from_str::<proto::Request>(&line) {
            Ok(req) => dispatch(&req, &state, &mut authed, &mut session_id, pid),
            Err(e) => proto::Response::err(
                "",
                proto::errors::INVALID_REQUEST,
                format!("帧解析失败: {e}"),
            ),
        };

        let encoded = match serde_json::to_string(&response) {
            Ok(s) => s,
            Err(e) => {
                logging::error(format!("响应序列化失败: {e}"));
                break;
            }
        };
        if let Err(e) = pipe.write_line(&encoded) {
            logging::warn(format!("写入失败 pid={pid}: {e}"));
            break;
        }
    }

    state.sessions.fetch_sub(1, Ordering::AcqRel);
    pipe.disconnect();
    // 一行汇总代替「连接 + 断开」两条，UI 周期探测时日志不会翻倍
    logging::info(format!(
        "会话结束 pid={pid} image={} 时长={}ms 请求={handled}",
        process::image_name(&image),
        session_started.elapsed().as_millis()
    ));
}

fn tunnel_status_result(st: &crate::tunnel::TunnelStatus) -> proto::TunnelStatusResult {
    proto::TunnelStatusResult {
        running: st.running,
        tun_name: st.tun_name.clone(),
        if_index: st.if_index,
        tun2socks_pid: st.tun2socks_pid,
        proxy_port: st.proxy_port,
        error: st.error.clone(),
        egress: st.egress.clone(),
    }
}

fn dispatch(
    req: &proto::Request,
    state: &Arc<CoreState>,
    authed: &mut bool,
    session_id: &mut String,
    pid: u32,
) -> proto::Response {
    use proto::methods::*;

    match req.method.as_str() {
        ENGINE_HELLO => {
            let params: proto::HelloParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_REQUEST,
                        format!("hello 参数无效: {e}"),
                    )
                }
            };

            if params.protocol != proto::PROTOCOL_VERSION {
                logging::warn(format!(
                    "协议版本不匹配: client={} server={}",
                    params.protocol,
                    proto::PROTOCOL_VERSION
                ));
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::PROTOCOL_MISMATCH,
                    format!(
                        "客户端协议 {} 与服务端 {} 不兼容",
                        params.protocol,
                        proto::PROTOCOL_VERSION
                    ),
                );
            }

            *authed = true;
            let n = state.requests.load(Ordering::Acquire);
            *session_id = format!("s-{pid:x}-{n:x}");
            logging::info(format!(
                "握手成功 session={} client={:?} version={}",
                session_id, params.client, params.client_version
            ));

            let result = proto::HelloResult {
                protocol: proto::PROTOCOL_VERSION,
                capabilities: proto::Capabilities::p0_baseline(),
                session_id: session_id.clone(),
                server_version: env!("CARGO_PKG_VERSION").to_string(),
                mode: state.mode.to_string(),
            };
            proto::Response::ok(req.id.clone(), serde_json::to_value(result).unwrap_or_default())
        }

        // 除握手外的所有方法都要求已握手
        _ if !*authed => proto::Response::err(
            req.id.clone(),
            proto::errors::NOT_AUTHENTICATED,
            "请先调用 engine.hello 完成握手",
        ),

        ENGINE_PING => {
            let payload = serde_json::json!({
                "pong": true,
                "uptime_seconds": state.uptime_seconds(),
                "session_id": session_id,
            });
            proto::Response::ok(req.id.clone(), payload)
        }

        ENGINE_STATUS => {
            // P0-1 每次现枚举：链路数少、调用频率低，先保证正确性；
            // 后续接入调度器时改由状态缓存提供。
            let adapters = hypernet_nics::enumerate_adapters().map(|v| v.len()).unwrap_or(0);
            let result = proto::StatusResult {
                protocol: proto::PROTOCOL_VERSION,
                server_version: env!("CARGO_PKG_VERSION").to_string(),
                mode: state.mode.to_string(),
                uptime_seconds: state.uptime_seconds(),
                sessions: state.sessions.load(Ordering::Acquire),
                requests_handled: state.requests.load(Ordering::Acquire),
                adapters,
            };
            proto::Response::ok(req.id.clone(), serde_json::to_value(result).unwrap_or_default())
        }

        TUNNEL_START => {
            let params: proto::TunnelStartParams = match serde_json::from_value(req.params.clone())
            {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_REQUEST,
                        format!("tunnel.start 参数无效: {e}"),
                    )
                }
            };
            // 参数校验（审查 MJ-6）：这些值最终会变成系统路由与网卡配置，
            // Core 以 LocalSystem 运行，参数即权限。
            if params.if_indices.is_empty() {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_REQUEST,
                    "if_indices 不能为空",
                );
            }
            {
                let mut seen = std::collections::HashSet::new();
                if params.if_indices.iter().any(|i| !seen.insert(*i)) {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_REQUEST,
                        "if_indices 存在重复项（重复出口会使调度权重失真）",
                    );
                }
            }
            if params.proxy_port == 0 {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_REQUEST,
                    "proxy_port 不能为 0",
                );
            }
            if params.tun_name.is_empty() || params.tun_name.len() > 32 {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_REQUEST,
                    "tun_name 必须为 1~32 字符",
                );
            }
            if !params
                .tun_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ')
            {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_REQUEST,
                    "tun_name 只允许字母/数字/连字符/下划线/空格",
                );
            }
            let tun_ip: std::net::Ipv4Addr = match params.tun_ip.parse() {
                Ok(v) => v,
                Err(_) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_REQUEST,
                        format!("tun_ip 无效: {}", params.tun_ip),
                    )
                }
            };
            let cfg = crate::tunnel::TunnelConfig {
                tun_name: params.tun_name.clone(),
                tun_ip,
                if_indices: params.if_indices.clone(),
                proxy_port: params.proxy_port,
                tun2socks_path: params.tun2socks_path.clone(),
            };
            logging::info(format!(
                "engine.tunnel.start tun={} ip={} 出口={:?} tun2socks={:?}",
                cfg.tun_name,
                cfg.tun_ip,
                cfg.if_indices,
                cfg.tun2socks_path.as_deref().unwrap_or("<默认路径解析>")
            ));
            // 注意：这是耗时操作（等适配器 + DAD 约 4~6s），客户端超时要给足
            match state.tunnel.start(&cfg) {
                Ok(st) => proto::Response::ok(
                    req.id.clone(),
                    serde_json::to_value(tunnel_status_result(&st)).unwrap_or_default(),
                ),
                Err(e) => proto::Response::err(
                    req.id.clone(),
                    proto::errors::INTERNAL,
                    format!("{e:#}"),
                ),
            }
        }

        TUNNEL_STOP => {
            logging::info("tunnel.stop: 开始执行（回滚网络 -> 终止 tun2socks）");
            let r = state.tunnel.stop();
            logging::info("tunnel.stop: 执行完成，回写响应");
            match r {
                Ok(st) => proto::Response::ok(
                    req.id.clone(),
                    serde_json::to_value(tunnel_status_result(&st)).unwrap_or_default(),
                ),
                Err(e) => proto::Response::err(
                    req.id.clone(),
                    proto::errors::INTERNAL,
                    format!("{e:#}"),
                ),
            }
        }

        TUNNEL_STATUS => {
            let st = state.tunnel.status();
            proto::Response::ok(
                req.id.clone(),
                serde_json::to_value(tunnel_status_result(&st)).unwrap_or_default(),
            )
        }

        ENGINE_SHUTDOWN => {
            // 服务模式下生命周期归 SCM，不接受客户端要求退出
            if state.mode != "console" {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::UNKNOWN_METHOD,
                    "服务模式由 SCM 管理生命周期，不支持 engine.shutdown",
                );
            }
            logging::info(format!("收到客户端退出请求 session={session_id}"));
            state.begin_shutdown();
            let payload = serde_json::json!({ "stopping": true });
            proto::Response::ok(req.id.clone(), payload)
        }

        other => proto::Response::err(
            req.id.clone(),
            proto::errors::UNKNOWN_METHOD,
            format!("未知方法: {other}"),
        ),
    }
}

/// 用一个短连接唤醒阻塞在 `ConnectNamedPipe` 的 accept 循环，使其能观察到 shutdown 标志。
pub fn poke(path: &str) {
    let target = path.to_string();
    thread::spawn(move || {
        for _ in 0..20 {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&target)
            {
                Ok(_) => return,
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }
    });
}
