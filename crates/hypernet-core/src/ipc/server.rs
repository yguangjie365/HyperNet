//! 命名管道服务端：accept 循环 + 每连接一个会话线程。

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use hypernet_protocol as proto;

use crate::ipc::pipe::{self, PipeInstance};
use crate::{logging, process};
use crate::state::CoreState;

/// v4.56 R-04：单条任务仍超 64 KiB 帧预算时降级为摘要字段。
/// 保留 UI 统计与链路归属必需字段（task_id/state/进度/出口贡献/分块），
/// 剥离可能超长的 URL 与诊断文本；`severe` 再去掉 path/error。
fn compact_download_status(st: &mut proto::DownloadStatusResult, severe: bool) {
    st.url.clear();
    // 帧预算紧张时逐出口明细优先丢弃：UI 无该字段时会回退到
    // per_egress_bytes 只显示累计字节，不会崩。
    st.per_egress_perf.clear();
    if severe {
        st.error = None;
        st.path = None;
    } else {
        if let Some(e) = st.error.as_mut() {
            if e.chars().count() > 160 {
                *e = e.chars().take(160).collect();
            }
        }
        if let Some(p) = st.path.as_mut() {
            if p.chars().count() > 260 {
                *p = p.chars().take(260).collect();
            }
        }
    }
    if st.filename.chars().count() > 255 {
        st.filename = st.filename.chars().take(255).collect();
    }
}

/// 接受连接的主循环。每连上一个客户端就新建一个实例继续等待。
pub fn accept_loop(state: Arc<CoreState>, path: &str) {
    // N-02：服务模式按安装用户 SID 收紧 DACL；升级场景缺 install.sid 时
    // fail-closed（只留 SYSTEM/管理员），不再回退到所有交互用户可读。
    let sddl = if state.mode == "service" {
        if process::install_user_sid().is_none() {
            logging::warn(
                "服务模式缺少 install.sid：管道 DACL 已收紧为 SYSTEM/管理员，\
                 请重新执行 --install 以恢复安装用户访问",
            );
        }
        pipe::service_sddl()
    } else {
        // 开发/console 场景保留 IU 回退，避免破坏本地调试。
        pipe::installed_sddl()
    };
    loop {
        if state.is_shutting_down() {
            break;
        }

        let pipe_instance = match PipeInstance::create(path, &sddl) {
            Ok(p) => p,
            Err(e) => {
                // N-17：达到实例上限（ERROR_PIPE_BUSY）不是故障，等空闲实例释放。
                if e.raw_os_error() == Some(pipe::ERROR_PIPE_BUSY as i32) {
                    thread::sleep(Duration::from_millis(100));
                } else {
                    logging::error(format!("创建管道实例失败: {e}"));
                    thread::sleep(Duration::from_millis(500));
                }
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

/// 会话计数守卫（N-24）：即使会话线程 panic，Drop 也能归还计数，
/// 避免 sessions 只增不减导致 UI 显示失真。
struct SessionCountGuard(Arc<CoreState>);

impl Drop for SessionCountGuard {
    fn drop(&mut self) {
        self.0.sessions.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle_session(mut pipe: PipeInstance, state: Arc<CoreState>) {
    let pid = pipe.client_pid().unwrap_or(0);
    let image = process::image_path(pid).unwrap_or_else(|| "<unknown>".to_string());
    // 变更操作授权（复审 R7 + N-03）：
    // - console 模式：仅信任**同登录用户**或已提权客户端。前台以管理员运行时
    //   若放行所有本地进程，普通用户可借提权 Core 改路由/代理。
    // - 服务模式：只允许同目录/受信目录/管理员客户端。
    let trusted = if state.mode == "console" {
        // N-03：同用户 **且完整性匹配**。Core 以管理员启动时，普通用户进程
        // 与 Core 的用户 SID 相同但完整性级别更低，不应允许变更操作。
        let core_elevated = process::is_elevated(std::process::id());
        process::same_user(pid) && (!core_elevated || process::is_elevated(pid))
    } else {
        process::is_trusted_client(&image, pid)
    };
    state.sessions.fetch_add(1, Ordering::AcqRel);
    let _session_count = SessionCountGuard(Arc::clone(&state));
    let session_started = std::time::Instant::now();
    let mut handled: u64 = 0;

    let mut authed = false;
    let mut auth_ok = false;
    // N-17：认证完成后把管道空闲超时从握手期（10s）放宽到会话期（300s）。
    let mut established = false;
    let mut session_id = String::new();
    let mut challenge = String::new();

    loop {
        if state.is_shutting_down() {
            break;
        }
        let line = match pipe.read_line() {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) => {
                logging::warn(format!("读取失败 pid={pid}: {e}"));
                // 帧超限属于协议错误：回一个结构化响应再断开，避免客户端
                // 只看到连接消失（复审 R5）。
                if e.kind() == std::io::ErrorKind::InvalidData {
                    let resp = proto::Response::err(
                        "",
                        proto::errors::INVALID_REQUEST,
                        format!("帧读取失败: {e}"),
                    );
                    if let Ok(s) = serde_json::to_string(&resp) {
                        let _ = pipe.write_line(&s);
                    }
                }
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        state.requests.fetch_add(1, Ordering::AcqRel);
        handled += 1;

        let response = match serde_json::from_str::<proto::Request>(&line) {
            Ok(req) => {
                // N-01：download.start 需要调用者的下载目录。
                // - console 模式：Core 本就以调用者身份运行，直接取当前身份目录，
                //   无需 impersonation（普通用户也没有 SeImpersonatePrivilege）。
                // - 服务模式（LocalSystem）：在 impersonation 下解析调用者目录，
                //   RAII guard 在本分支结束自动 RevertToSelf；失败得到 None，
                //   由 dispatch 保守拒绝写盘。
                let caller_downloads = if req.method == proto::methods::DOWNLOAD_START {
                    if state.mode == "console" {
                        process::known_folder_downloads()
                    } else {
                        match pipe.impersonate() {
                            Some(_guard) => process::known_folder_downloads(),
                            None => None,
                        }
                    }
                } else {
                    None
                };
                dispatch(
                    &req,
                    &state,
                    &mut authed,
                    &mut auth_ok,
                    &mut session_id,
                    &mut challenge,
                    pid,
                    trusted,
                    caller_downloads.as_deref(),
                )
            }
            Err(e) => proto::Response::err(
                "",
                proto::errors::INVALID_REQUEST,
                format!("帧解析失败: {e}"),
            ),
        };

        // N-17：认证完成后放宽空闲超时（握手 10s → 会话 300s）。
        if auth_ok && !established {
            pipe.mark_established();
            established = true;
        }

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

    // sessions 计数由 `_session_count` 守卫在作用域结束时归还（N-24）。
    pipe.disconnect();
    // 一行汇总代替「连接 + 断开」两条，UI 周期探测时日志不会翻倍
    logging::info(format!(
        "会话结束 pid={pid} image={} 时长={}ms 请求={handled}",
        process::image_name(&image),
        session_started.elapsed().as_millis()
    ));
}

/// 生成一次性 challenge（不要求密码学随机，仅用于绑定 hello→auth）。
fn new_challenge() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut a = RandomState::new().build_hasher();
    let mut b = RandomState::new().build_hasher();
    a.write_u128(now);
    b.write_u128(now ^ 0x9e37_79b9_7f4a_7c15);
    b.write_u32(std::process::id());
    format!("{:016x}{:016x}", a.finish(), b.finish())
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

fn proxy_status_result(st: &crate::tunnel::ProxyStatus) -> proto::ProxyStatusResult {
    proto::ProxyStatusResult {
        running: st.running,
        port: st.port,
        egress: st.egress.clone(),
    }
}

/// P3 §8.1：一键诊断包——汇总现场可观测的状态，避免"现场猜原因"。
/// 所有数据都取自真实运行时状态，未接入验证的维度如实列入 `unverified`。
fn build_diagnostic(state: &Arc<CoreState>) -> proto::DiagnosticResult {
    use std::time::{SystemTime, UNIX_EPOCH};

    let adapters = hypernet_nics::enumerate_adapters()
        .unwrap_or_default()
        .into_iter()
        .map(|a| proto::DiagnosticAdapter {
            if_index: a.if_index,
            name: a.name,
            kind: if a.looks_virtual { "virtual" } else { "physical" }.into(),
            ipv4: a.ipv4.map(|ip| ip.to_string()),
            mtu: a.mtu,
            healthy: a.oper_status == 1 && !a.looks_virtual,
        })
        .collect();

    // 真实 IPv4 路由表：崩溃安全/回滚验收时可直接看到 /1 路由是否残留。
    let routes = hypernet_nics::route2::dump_routes()
        .unwrap_or_default()
        .into_iter()
        .map(|r| proto::DiagnosticRoute {
            destination: r.destination.to_string(),
            prefix_length: r.prefix_length,
            next_hop: r.next_hop.to_string(),
            interface_index: r.interface_index,
            metric: r.metric,
        })
        .collect();

    let tunnel_st = state.tunnel.status();
    let proxy_st = state.tunnel.proxy_status();
    let egress = proxy_st
        .egress
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|e| proto::DiagnosticEgress {
            if_index: e.if_index,
            name: e.name,
            ipv4: e.ipv4,
            busy: e.busy,
            bytes_per_sec: e.bytes_per_sec,
            cooling: e.cooling,
            consec_fail: e.consec_fail,
            cooldown_left_ms: e.cooldown_left_ms,
        })
        .collect();

    proto::DiagnosticResult {
        timestamp: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        mode: state.mode.to_string(),
        protocol: proto::PROTOCOL_VERSION,
        adapters,
        routes,
        data_plane: proto::DiagnosticDataPlane {
            tunnel_running: tunnel_st.running,
            proxy_running: proxy_st.running,
            proxy_port: proxy_st.port,
            egress,
        },
        download_tasks: state.downloads.list().len(),
        unverified: vec![
            "调度权重快照：scheduler 内部状态未暴露给诊断 RPC".into(),
            "WFP 过滤器状态与命中计数：尚未接入诊断 RPC".into(),
            "出口三级验证 L3（远端回显源地址）：需对端探测能力，当前未验证".into(),
            "最近安全事件日志：结构化事件流尚未接入诊断包".into(),
        ],
    }
}

fn dispatch(
    req: &proto::Request,
    state: &Arc<CoreState>,
    authed: &mut bool,
    auth_ok: &mut bool,
    session_id: &mut String,
    challenge: &mut String,
    pid: u32,
    trusted: bool,
    // 调用者（经 impersonation 解析）的下载目录，仅 `download.start` 需要。
    caller_downloads: Option<&std::path::Path>,
) -> proto::Response {
    use proto::methods::*;

    // N-04：只读敏感方法允许安装用户（UI 的只读探测），变更方法不认该身份。
    let trusted_read = trusted || process::is_install_user(pid);

    // 变更操作授权（复审 R7 + 两阶段认证）：
    // 1) 只读方法默认对本机交互用户开放；但 `download.*` 涉及任务 URL/路径/出口，
    //    属于敏感数据，一并纳入授权，防止跨用户读取（复审 N-02）。
    // 2) 变更方法必须来自受信目录/管理员进程；
    // 3) 变更方法还必须在 hello 之后完成 engine.auth 第二阶段。
    //
    // console 模式（N-03）：不再无条件信任所有本地客户端。前台以管理员运行时，
    // 普通用户若能连管道即可借提权进程改路由/代理；因此 console 下也要求
    // 客户端与当前进程同一登录用户，或客户端本身已提权。
    if matches!(
        req.method.as_str(),
        TUNNEL_START | TUNNEL_STOP | PROXY_START | PROXY_STOP | ENGINE_SHUTDOWN
        | DOWNLOAD_START | DOWNLOAD_CANCEL | DOWNLOAD_PROBE | DOWNLOAD_CLEAR_COMPLETED
        | DOWNLOAD_CLEAR
    ) {
        if !trusted {
            logging::warn(format!(
                "拒绝未受信客户端的变更请求 pid={pid} method={}",
                req.method
            ));
            return proto::Response::err(
                req.id.clone(),
                proto::errors::UNAUTHORIZED,
                "客户端进程不在允许目录且未提权，拒绝变更操作",
            );
        }
        if !*auth_ok {
            logging::warn(format!(
                "拒绝未完成两阶段认证的变更请求 pid={pid} method={}",
                req.method
            ));
            return proto::Response::err(
                req.id.clone(),
                proto::errors::NOT_AUTHENTICATED,
                "请先完成 engine.hello + engine.auth 两阶段认证",
            );
        }
    }
    // 只读敏感方法（download.list/status）：允许安装用户（UI 只读探测），
    // 但仍要求两阶段认证。变更方法不受此放行（N-04）。
    if matches!(req.method.as_str(), DOWNLOAD_LIST | DOWNLOAD_STATUS | APP_STATS | DIAGNOSTIC_RUN) {
        if !trusted_read {
            logging::warn(format!(
                "拒绝未受信客户端的只读敏感请求 pid={pid} method={}",
                req.method
            ));
            return proto::Response::err(
                req.id.clone(),
                proto::errors::UNAUTHORIZED,
                "客户端无权读取下载任务",
            );
        }
        if !*auth_ok {
            return proto::Response::err(
                req.id.clone(),
                proto::errors::NOT_AUTHENTICATED,
                "请先完成 engine.hello + engine.auth 两阶段认证",
            );
        }
    }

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
            *auth_ok = false;
            *challenge = new_challenge();
            let n = state.requests.load(Ordering::Acquire);
            *session_id = format!("s-{pid:x}-{n:x}");
            logging::info(format!(
                "握手成功（等待 auth） session={} client={:?} version={}",
                session_id, params.client, params.client_version
            ));

            let result = proto::HelloResult {
                protocol: proto::PROTOCOL_VERSION,
                capabilities: proto::Capabilities::p0_baseline(),
                session_id: session_id.clone(),
                challenge: challenge.clone(),
                server_version: env!("CARGO_PKG_VERSION").to_string(),
                mode: state.mode.to_string(),
            };
            proto::Response::ok(req.id.clone(), serde_json::to_value(result).unwrap_or_default())
        }

        ENGINE_AUTH => {
            let params: proto::AuthParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_REQUEST,
                        format!("auth 参数无效: {e}"),
                    )
                }
            };
            if session_id.is_empty() || params.session_id != *session_id {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::NOT_AUTHENTICATED,
                    "会话 ID 不匹配，请重新 hello",
                );
            }
            if params.challenge.is_empty() || params.challenge != *challenge {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::UNAUTHORIZED,
                    "challenge 不匹配，请重新 hello",
                );
            }
            *auth_ok = true;
            logging::info(format!(
                "两阶段认证完成 session={} pid={pid} trusted={trusted}",
                session_id
            ));
            proto::Response::ok(
                req.id.clone(),
                serde_json::json!({
                    "authenticated": true,
                    "session_id": session_id,
                    "trusted": trusted,
                }),
            )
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
            // v4.57：数据面已在运行时，链路开关变化只重建内置代理出口池，
            // 不重启 tun2socks / 重装路由。此分支必须排在**所有"改系统配置"
            // 的前置校验之前**（提权 / tun_name 字符 / N-16 同名 / tun_ip）——
            // 在线换出口一个都不碰。旧实现把它排在 N-16 之后，TUN 模式下拨
            // 开关先撞同名检查：tun2socks 创建的 TUN 描述为 "tun2socks Tunnel"，
            // 若 looks_virtual 未收录该关键字就被当成物理网卡，于是"自己撞自己"
            // 返回 invalid params，update_egress 根本没机会执行。
            if state.tunnel.status().running {
                match state
                    .tunnel
                    .update_egress(&params.if_indices, params.proxy_port)
                {
                    Ok(st) => {
                        return proto::Response::ok(
                            req.id.clone(),
                            serde_json::to_value(tunnel_status_result(&st))
                                .unwrap_or_default(),
                        )
                    }
                    Err(e) => {
                        return proto::Response::err(
                            req.id.clone(),
                            proto::errors::INTERNAL,
                            format!("在线更换出口失败: {e:#}"),
                        )
                    }
                }
            }
            if params.tun_name.is_empty() || params.tun_name.len() > 32 {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_REQUEST,
                    "tun_name 必须为 1~32 字符",
                );
            }
            // 提权预检：创建 Wintun 适配器 + 改系统路由需要管理员权限。
            // 不预检的话，用户只会看到 tun2socks 启动失败或适配器等待超时，
            // 完全看不出真正原因（实测最容易踩的坑）。
            if !process::is_elevated(std::process::id()) {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::UNAUTHORIZED,
                    "TUN 全局分流需要管理员权限：必须是承载数据面的 Core 进程提权，\
                     只把界面以管理员启动无效。请停止现有 Core 后运行 \
                     scripts/start-tun.ps1 -Core <hypernet-core.exe 路径>，\
                     或安装为服务（--install）后由服务启动数据面",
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
            // N-16：tun_name 不得与现有**物理**网卡同名。字符白名单只保证
            // 名字合法，不保证不撞车；一旦命中物理网卡，后续 /24 地址与 /1
            // 路由会叠加到该网卡上，整机流量被重定向甚至断网。
            // 允许同名但 looks_virtual 的残留 TUN（重启场景）。
            // N-16：枚举失败时不能跳过校验（fail-open），必须拒绝启动。
            match hypernet_nics::enumerate_adapters() {
                Ok(adapters) => {
                    if let Some(hit) = adapters
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case(&params.tun_name) && !a.looks_virtual)
                    {
                        logging::warn(format!(
                            "tunnel.start 拒绝: tun_name '{}' 命中物理网卡 IfIndex {}",
                            params.tun_name, hit.if_index
                        ));
                        return proto::Response::err(
                            req.id.clone(),
                            proto::errors::INVALID_PARAMS,
                            format!(
                                "tun_name '{}' 与现有物理网卡同名（IfIndex {}），拒绝以避免改写系统路由",
                                params.tun_name, hit.if_index
                            ),
                        );
                    }
                }
                Err(e) => {
                    logging::warn(format!("tunnel.start 拒绝: 无法枚举网卡: {e:#}"));
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_PARAMS,
                        format!("无法枚举网卡，拒绝启动以避免误配: {e}"),
                    );
                }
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
            // tun_ip 会直接变成 TUN 的 /24 地址与路由下一跳（复审 R11）：
            // 拒绝保留地址，并拒绝与本机其它网卡网段重叠的地址。
            if let Err(e) = validate_tun_ip(tun_ip, &params.tun_name) {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_REQUEST,
                    e,
                );
            }
            let cfg = crate::tunnel::TunnelConfig {
                tun_name: params.tun_name.clone(),
                tun_ip,
                if_indices: params.if_indices.clone(),
                proxy_port: params.proxy_port,
                tun2socks_path: params.tun2socks_path.clone(),
                // 控制台模式随当前用户权限运行，允许用户指定开发路径；
                // 服务模式只接受受控目录（复审 R7，防 SYSTEM 任意执行）。
                allow_user_tun2socks: state.mode == "console",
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

        PROXY_START => {
            let params: proto::ProxyStartParams =
                match serde_json::from_value(req.params.clone()) {
                    Ok(p) => p,
                    Err(e) => {
                        return proto::Response::err(
                            req.id.clone(),
                            proto::errors::INVALID_REQUEST,
                            format!("proxy.start 参数无效: {e}"),
                        )
                    }
                };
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
                        "if_indices 存在重复项",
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
            match state
                .tunnel
                .start_proxy(&params.if_indices, params.proxy_port)
            {
                Ok(st) => proto::Response::ok(
                    req.id.clone(),
                    serde_json::to_value(proxy_status_result(&st)).unwrap_or_default(),
                ),
                Err(e) => proto::Response::err(
                    req.id.clone(),
                    proto::errors::INTERNAL,
                    format!("{e:#}"),
                ),
            }
        }

        PROXY_STOP => match state.tunnel.stop_proxy() {
            Ok(st) => proto::Response::ok(
                req.id.clone(),
                serde_json::to_value(proxy_status_result(&st)).unwrap_or_default(),
            ),
            Err(e) => proto::Response::err(
                req.id.clone(),
                proto::errors::INTERNAL,
                format!("{e:#}"),
            ),
        },

        PROXY_STATUS => {
            let st = state.tunnel.proxy_status();
            proto::Response::ok(
                req.id.clone(),
                serde_json::to_value(proxy_status_result(&st)).unwrap_or_default(),
            )
        }

        DIAGNOSTIC_RUN => proto::Response::ok(
            req.id.clone(),
            serde_json::to_value(build_diagnostic(state)).unwrap_or_default(),
        ),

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

        // ---- P2 下载接管（§3.0 方法集） ----

        DOWNLOAD_PROBE => {
            let params: proto::DownloadProbeParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_PARAMS,
                        format!("download.probe 参数无效: {e}"),
                    )
                }
            };
            // P2-07 SSRF 防护：初始 URL 必须为公网 HTTP(S) 且非私有地址。
            if let Err(reason) = hypernet_downloader::policy::check_url(&params.url) {
                logging::warn(format!("download.probe 拒绝: {reason} url={}", params.url));
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::SECURITY_POLICY_REJECTED,
                    format!("URL 被安全策略拒绝: {reason}"),
                );
            }
            let curl = hypernet_downloader::http::find_curl().unwrap_or_else(|| "curl.exe".into());
            let ctx = hypernet_downloader::http::RequestContext {
                referrer: Some(params.referrer.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                user_agent: Some(params.user_agent.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                cookies: params
                    .cookies
                    .iter()
                    .map(|h| hypernet_downloader::http::Cookie {
                        name: h.name.clone(),
                        value: h.value.clone(),
                        domain: h.domain.clone().unwrap_or_default(),
                        // HN-01：完整透传浏览器 Cookie 作用域，供下载器逐跳判定。
                        path: h.path.clone().unwrap_or_default(),
                        secure: h.secure.unwrap_or(false),
                        host_only: h.host_only.unwrap_or(false),
                    })
                    .collect(),
                headers: params
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
            };
            match hypernet_downloader::http::probe(&params.url, &curl, &ctx.for_url(&params.url), None) {
                Ok(info) => {
                    // 重定向后必须重新校验：初始 URL 合法不代表最终 URL 合法。
                    if let Err(reason) = hypernet_downloader::policy::check_url(&info.final_url) {
                        logging::warn(format!(
                            "download.probe 拒绝重定向目标: {reason} final={}",
                            info.final_url
                        ));
                        return proto::Response::err(
                            req.id.clone(),
                            proto::errors::SECURITY_POLICY_REJECTED,
                            format!("重定向目标被安全策略拒绝: {reason}"),
                        );
                    }
                    // 两阶段交接：先确认能接住并登记一次性令牌，扩展才取消浏览器副本。
                    let token = state.issue_handoff(&params.url);
                    let result = proto::DownloadProbeResult {
                        final_url: info.final_url,
                        bytes: info.bytes,
                        supports_range: info.supports_range,
                        etag: info.etag,
                        last_modified: info.last_modified,
                        handoff_token: Some(token),
                    };
                    proto::Response::ok(
                        req.id.clone(),
                        serde_json::to_value(result).unwrap_or_default(),
                    )
                }
                Err(e) => proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_PARAMS,
                    format!("Range/HEAD 探测失败: {e}"),
                ),
            }
        }

        DOWNLOAD_START => {
            let params: proto::DownloadStartParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_PARAMS,
                        format!("download.start 参数无效: {e}"),
                    )
                }
            };
            // P2-07：URL 策略（每个 RPC 独立校验，不信任 probe 结果）。
            if let Err(reason) = hypernet_downloader::policy::check_url(&params.url) {
                logging::warn(format!("download.start 拒绝: {reason} url={}", params.url));
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::SECURITY_POLICY_REJECTED,
                    format!("URL 被安全策略拒绝: {reason}"),
                );
            }
            // 目标目录白名单：仅允许浏览器默认下载目录（由 Bridge 传入），
            // 此处拒绝空目录与明显非法路径，防止任意路径写盘。
            if params.target_dir.trim().is_empty() || params.filename.trim().is_empty() {
                logging::warn(format!(
                    "download.start 被拒: target_dir/filename 为空（Bridge 环境可能缺 USERPROFILE）"
                ));
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::SECURITY_POLICY_REJECTED,
                    "target_dir 与 filename 不得为空",
                );
            }
            // 路径策略：拒绝穿越/盘符/UNC/ADS/保留名，并保证落在授权目录内。
            let safe_relative = match hypernet_downloader::policy::sanitize_relative_path(&params.filename) {
                Ok(p) => p,
                Err(reason) => {
                    logging::warn(format!("download.start 拒绝路径: {reason} filename={}", params.filename));
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::SECURITY_POLICY_REJECTED,
                        format!("文件名被安全策略拒绝: {reason}"),
                    );
                }
            };
            let target_dir = std::path::PathBuf::from(&params.target_dir);
            if let Err(reason) = hypernet_downloader::policy::ensure_within(
                &target_dir,
                &target_dir.join(&safe_relative),
            ) {
                logging::warn(format!("download.start 拒绝越界路径: {reason}"));
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::SECURITY_POLICY_REJECTED,
                    format!("目标路径被安全策略拒绝: {reason}"),
                );
            }
            // N-01：目标目录必须位于调用者（浏览器用户）的下载目录之下。
            // 上面 `ensure_within` 的 base 就是调用方自报的 target_dir，恒真；
            // 真正的安全边界是「调用者身份能写哪里」，只能由 impersonation
            // 解析出的已知文件夹决定，不能采信 RPC 参数。
            match caller_downloads {
                Some(root) => {
                    if let Err(reason) = hypernet_downloader::policy::ensure_under(&target_dir, root)
                    {
                        logging::warn(format!(
                            "download.start 拒绝越权目录: {reason} target={} root={}",
                            target_dir.display(),
                            root.display()
                        ));
                        return proto::Response::err(
                            req.id.clone(),
                            proto::errors::SECURITY_POLICY_REJECTED,
                            format!("目标目录被安全策略拒绝: {reason}"),
                        );
                    }
                }
                None => {
                    logging::warn(format!(
                        "download.start 拒绝: 无法确认调用者下载目录 pid={pid}"
                    ));
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::SECURITY_POLICY_REJECTED,
                        "无法确认调用者下载目录，拒绝写盘",
                    );
                }
            }
            // P2-08：幂等检查必须先于一次性令牌消费——扩展在 reply 丢失时
            // 会用同一 request_id 重发，若先消费令牌会因 HANDOFF_EXPIRED 拒绝重试。
            if let Some(existing) = state.downloads.get_by_request(params.request_id.as_deref()) {
                logging::info(format!(
                    "download.start 幂等命中 request_id={:?} → 既有任务 id={}",
                    params.request_id,
                    existing.id()
                ));
                let result = proto::DownloadStartResult {
                    task_id: existing.id().to_string(),
                };
                return proto::Response::ok(
                    req.id.clone(),
                    serde_json::to_value(result).unwrap_or_default(),
                );
            }
            // 两阶段交接：令牌绑定 probe 时的 URL，15 秒内一次性消费。
            // 不带令牌的旧版扩展仍按兼容路径受理（additive 演进）。
            if let Some(token) = params
                .handoff_token
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                if !state.consume_handoff(token, &params.url) {
                    logging::warn(format!(
                        "download.start 拒绝: 交接令牌缺失/过期/URL 不匹配 url={}",
                        params.url
                    ));
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::HANDOFF_EXPIRED,
                        "接管令牌已过期或与 URL 不匹配，请重新探测",
                    );
                }
            }
            let curl = hypernet_downloader::http::find_curl().unwrap_or_else(|| "curl.exe".into());
            // 出口绑定：代理池在运行时取健康出口源 IP（多网卡聚合），
            // 未运行返回 None → 引擎回退直连。
            let egress = state.tunnel.egress_source_ips();
            let ps = state.tunnel.proxy_status();
            // v4.81（V-01）：`proxy_status().running` 只表示「代理句柄存在」。
            // 链路切换时 ensure_proxy 会先 take 旧句柄再 bind 新端口，这百毫秒
            // 窗口内 running==false 但数据面仍在接管全机流量；旧逻辑据此走
            // 「数据面未启动，兼容直连」，等于让任务绕过用户限定的出口走默认
            // 路由。改为按 phase 判定，重建窗口返回可重试错误。
            match plan_egress(&egress, ps.running, state.tunnel.data_plane_running()) {
                EgressPlan::Bound => {
                    if let Some(ips) = &egress {
                        logging::info(format!("下载任务出口绑定: {ips:?}"));
                    }
                }
                EgressPlan::RejectReconfiguring => {
                    logging::warn(
                        "download.start 拒绝: 出口池正在重建（链路切换中），请稍后重试",
                    );
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::EGRESS_RECONFIGURING,
                        "出口池正在按新的链路配置重建，请稍后重试（不会回落默认路由）",
                    );
                }
                EgressPlan::RejectNoHealthy => {
                    let cooling: Vec<String> = ps
                        .egress
                        .clone()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|e| e.cooling)
                        .map(|e| e.name)
                        .collect();
                    let detail = if cooling.is_empty() {
                        "出口池内没有可用健康网卡".to_string()
                    } else {
                        format!("链路 {} 处于冷却/故障状态", cooling.join("、"))
                    };
                    logging::warn(format!(
                        "download.start 拒绝: {detail}（限定链路不健康，不回落默认路由）"
                    ));
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::NO_HEALTHY_EGRESS,
                        format!("所选链路不可用：{detail}。请在设置页恢复链路或勾选其他网卡后重试。"),
                    );
                }
                EgressPlan::Direct => {
                    logging::info("下载任务出口绑定: 数据面未启动，兼容直连（不计入聚合加速）");
                }
            }
            let request = hypernet_downloader::engine::DownloadRequest {
                url: params.url.clone(),
                filename: safe_relative,
                target_dir,
                total_bytes: params.total_bytes,
                egress,
                referrer: if params.referrer.trim().is_empty() {
                    None
                } else {
                    Some(params.referrer.clone())
                },
                headers: params
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
                cookies: params
                    .cookies
                    .iter()
                    .map(|h| hypernet_downloader::http::Cookie {
                        name: h.name.clone(),
                        value: h.value.clone(),
                        domain: h.domain.clone().unwrap_or_default(),
                        // HN-01：完整透传浏览器 Cookie 作用域，供下载器逐跳判定。
                        path: h.path.clone().unwrap_or_default(),
                        secure: h.secure.unwrap_or(false),
                        host_only: h.host_only.unwrap_or(false),
                    })
                    .collect(),
                user_agent: if params.user_agent.trim().is_empty() {
                    None
                } else {
                    Some(params.user_agent.clone())
                },
                // N-01：把调用者下载目录带给引擎，落盘前二次校验。
                allowed_root: caller_downloads.map(|p| p.to_path_buf()),
            };
            match state.downloads.start_with_id(
                request,
                curl,
                params.request_id.as_deref(),
            ) {
                Ok(task) => {
                    logging::info(format!(
                        "下载任务已受理 id={} url={} bytes={:?} request_id={:?}",
                        task.id(),
                        params.url,
                        params.total_bytes,
                        params.request_id
                    ));
                    // 任务结果异步落定，起一个轻量观察线程记日志（诊断用，不影响状态）。
                    let observed = Arc::clone(&task);
                    thread::spawn(move || {
                        loop {
                            let st = observed.status();
                            if matches!(
                                st.state,
                                hypernet_downloader::engine::TaskState::Completed
                                    | hypernet_downloader::engine::TaskState::Failed
                                    | hypernet_downloader::engine::TaskState::Canceled
                            ) {
                                logging::info(format!(
                                    "下载任务结束 id={} state={:?} bytes={}/{} path={:?} error={:?}",
                                    observed.id(),
                                    st.state,
                                    st.downloaded,
                                    st.total.unwrap_or(0),
                                    st.path,
                                    st.error,
                                ));
                                break;
                            }
                            thread::sleep(Duration::from_millis(500));
                        }
                    });
                    let result = proto::DownloadStartResult {
                        task_id: task.id().to_string(),
                    };
                    proto::Response::ok(
                        req.id.clone(),
                        serde_json::to_value(result).unwrap_or_default(),
                    )
                }
                Err(e) => {
                    logging::warn(format!("download.start 任务创建失败: {e:#}"));
                    proto::Response::err(
                        req.id.clone(),
                        proto::errors::START_FAILED,
                        format!("任务创建失败: {e}"),
                    )
                }
            }
        }

        DOWNLOAD_STATUS => {
            let params: proto::DownloadTaskParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_PARAMS,
                        format!("download.status 参数无效: {e}"),
                    )
                }
            };
            match state.downloads.status(&params.task_id) {
                Some(st) => {
                    let result = task_status_to_proto(params.task_id.clone(), st);
                    proto::Response::ok(
                        req.id.clone(),
                        serde_json::to_value(result).unwrap_or_default(),
                    )
                }
                None => proto::Response::err(
                    req.id.clone(),
                    proto::errors::TASK_NOT_FOUND,
                    format!("任务不存在: {}", params.task_id),
                ),
            }
        }

        DOWNLOAD_CANCEL => {
            let params: proto::DownloadTaskParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return proto::Response::err(
                        req.id.clone(),
                        proto::errors::INVALID_PARAMS,
                        format!("download.cancel 参数无效: {e}"),
                    )
                }
            };
            if state.downloads.cancel(&params.task_id) {
                let result = proto::DownloadStatusResult {
                    task_id: params.task_id.clone(),
                    started_at: 0,
                    state: proto::DownloadState::Canceled,
                    downloaded: 0,
                    total: None,
                    speed_bps: 0,
                    path: None,
                    error: None,
                    filename: String::new(),
                    url: String::new(),
                    egress: Vec::new(),
                    per_egress_bytes: Vec::new(),
                    peak_speed_bps: 0,
                    avg_speed_bps: 0,
                    per_egress_perf: Vec::new(),
                    chunks_total: 0,
                    chunks_done: 0,
                };
                proto::Response::ok(
                    req.id.clone(),
                    serde_json::to_value(result).unwrap_or_default(),
                )
            } else {
                proto::Response::err(
                    req.id.clone(),
                    proto::errors::TASK_NOT_FOUND,
                    format!("任务不存在: {}", params.task_id),
                )
            }
        }

        APP_STATS => {
            // 应用加速页数据源：进程级连接数 + 经代理字节/速率。
            // 口径：proxied>0 才是真的被加速；connections>0 且 proxied==0
            // 说明该进程在直连（Steam/WeGame 自带网络栈的典型状态）。
            let (proxy_running, proxy_port) = state.tunnel.proxy_snapshot();
            let totals = state.tunnel.app_totals();
            let rates = {
                let mut guard = state.app_sample.lock().expect("app_sample lock");
                let (last_at, last_totals) = &*guard;
                let dt = last_at.elapsed().as_secs_f64();
                let mut rates = std::collections::HashMap::new();
                if dt > 0.2 {
                    for (pid, now) in totals.iter() {
                        let prev = last_totals.get(pid).copied().unwrap_or(0);
                        if *now > prev {
                            rates.insert(*pid, ((*now - prev) as f64 / dt) as u64);
                        }
                    }
                    *guard = (std::time::Instant::now(), totals.clone());
                } else {
                    // 采样过密（UI 误并发）：沿用上次基线，避免速率被除成 0。
                    for (pid, now) in totals.iter() {
                        let prev = last_totals.get(pid).copied().unwrap_or(0);
                        if *now > prev {
                            rates.insert(*pid, 0);
                        }
                    }
                }
                rates
            };
            // T-06：只有 TUN 真正在运行且适配器已建立，才用 tun_ip 判定 proxied；
            // 运行值取自隧道状态快照而非配置文件（审查②）。tun2socks_pid 用于
            // 排除 tun2socks 自身连接，避免把它的 TUN 连接算到应用名下。
            let tunnel = state.tunnel.status();
            let tun_ip = if tunnel.running && tunnel.if_index.is_some() {
                tunnel.tun_ip
            } else {
                None
            };
            let result = crate::appstats::build_result(
                proxy_port,
                proxy_running,
                tun_ip,
                tunnel.tun2socks_pid,
                &totals,
                &rates,
            );
            proto::Response::ok(
                req.id.clone(),
                serde_json::to_value(result).unwrap_or_default(),
            )
        }

        DOWNLOAD_LIST => {
            // UI 任务卡数据源：返回全部接管任务（含每出口字节贡献）。
            // M-05：100 个长 URL 任务序列化后可达上百 KiB，超过 64 KiB 帧上限
            // 会让 write_line 直接断连、UI 任务区静默清空。按字节预算裁剪，
            // 优先保留最近任务，并置 truncated 让 UI 如实提示。
            let all: Vec<proto::DownloadStatusResult> = state
                .downloads
                .list()
                .into_iter()
                .map(|st| task_status_to_proto(st.task_id.clone(), st))
                .collect();
            // 预留 10% 给响应信封（id/ok/state 等），避免恰好卡在边界。
            let budget = (hypernet_protocol::MAX_MESSAGE_BYTES * 9) / 10;
            let mut truncated = false;
            let mut tasks = all;
            loop {
                let json = serde_json::to_value(proto::DownloadListResult {
                    tasks: tasks.clone(),
                    truncated,
                })
                .unwrap_or_default();
                let bytes = serde_json::to_string(&json).map(|s| s.len()).unwrap_or(0);
                if bytes <= budget {
                    break;
                }
                if tasks.len() <= 1 {
                    // R-04：裁剪到一条仍超预算（极端长 URL/诊断文本）时不能
                    // 直接 write_line——那会再次断连。降级摘要字段后再发。
                    if let Some(first) = tasks.first_mut() {
                        compact_download_status(first, false);
                    }
                    let still = serde_json::to_string(&proto::DownloadListResult {
                        tasks: tasks.clone(),
                        truncated: true,
                    })
                    .map(|s| s.len())
                    .unwrap_or(usize::MAX);
                    if still > budget {
                        if let Some(first) = tasks.first_mut() {
                            compact_download_status(first, true);
                        }
                    }
                    truncated = true;
                    break;
                }
                // 去掉最早的一条（list() 按启动顺序返回，末尾为最新）。
                tasks.remove(0);
                truncated = true;
            }
            let result = proto::DownloadListResult { tasks, truncated };
            proto::Response::ok(
                req.id.clone(),
                serde_json::to_value(result).unwrap_or_default(),
            )
        }

        // 变更操作（不在 394 行只读白名单内）：仅授信客户端可调用。
        proto::methods::DOWNLOAD_CLEAR_COMPLETED => {
            let removed = state.downloads.clear_completed();
            logging::info(format!("已清除 {removed} 个终态接管任务"));
            proto::Response::ok(
                req.id.clone(),
                serde_json::json!({ "removed": removed }),
            )
        }

        // v4.81：任务列表的「指定清除」。只接受终态任务，活跃任务返回错误，
        // 避免 UI 误删正在写盘的任务（那会留下无句柄的孤儿下载）。
        proto::methods::DOWNLOAD_CLEAR => {
            let task_id = req
                .params
                .get("taskId")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if task_id.is_empty() {
                return proto::Response::err(
                    req.id.clone(),
                    proto::errors::INVALID_PARAMS,
                    "download.clear 缺少 taskId",
                );
            }
            if state.downloads.clear_one(&task_id) {
                logging::info(format!("已清除接管任务 {task_id}"));
                proto::Response::ok(req.id.clone(), serde_json::json!({ "removed": 1 }))
            } else {
                proto::Response::err(
                    req.id.clone(),
                    proto::errors::TASK_NOT_FOUND,
                    "任务不存在或仍在进行中（进行中的任务请先取消）",
                )
            }
        }

        other => proto::Response::err(
            req.id.clone(),
            proto::errors::UNKNOWN_METHOD,
            format!("未知方法: {other}"),
        ),
    }
}

/// 下载引擎 TaskStatus → 协议 DownloadStatusResult 的统一映射。
fn task_status_to_proto(
    task_id: String,
    st: hypernet_downloader::engine::TaskStatus,
) -> proto::DownloadStatusResult {
    let state_code = match st.state {
        hypernet_downloader::engine::TaskState::Pending => proto::DownloadState::Pending,
        hypernet_downloader::engine::TaskState::Running => proto::DownloadState::Running,
        hypernet_downloader::engine::TaskState::Completed => proto::DownloadState::Completed,
        hypernet_downloader::engine::TaskState::Canceled => proto::DownloadState::Canceled,
        hypernet_downloader::engine::TaskState::Failed => proto::DownloadState::Failed,
    };
    proto::DownloadStatusResult {
        task_id,
        started_at: st.started_at,
        state: state_code,
        downloaded: st.downloaded,
        total: st.total,
        speed_bps: st.speed_bps,
        path: st.path,
        error: st.error,
        filename: st.filename,
        url: st.url,
        egress: st.egress,
        per_egress_bytes: st.per_egress_bytes,
        peak_speed_bps: st.peak_speed_bps,
        avg_speed_bps: st.avg_speed_bps,
        per_egress_perf: st
            .per_egress_perf
            .into_iter()
            .map(|(ip, bytes, peak_bps, avg_bps)| proto::EgressPerf {
                ip,
                bytes,
                peak_bps,
                avg_bps,
            })
            .collect(),
        chunks_total: st.chunks_total,
        chunks_done: st.chunks_done,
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

/// 两个 IPv4 地址是否落在同一前缀网段（用于 tun_ip 冲突检查）。
fn same_subnet(a: std::net::Ipv4Addr, b: std::net::Ipv4Addr, prefix: u8) -> bool {
    let prefix = prefix.min(32);
    let mask = if prefix == 0 {
        0u32
    } else {
        u32::MAX << (32 - prefix)
    };
    (u32::from(a) & mask) == (u32::from(b) & mask)
}

/// 校验 tun_ip：拒绝保留地址，并拒绝与本机其它网卡网段重叠（复审 R11）。
///
/// 跳过与 `tun_name` 同名的适配器——它可能就是上次崩溃残留的 TUN，
/// 其地址正是本函数要接受的配置。
fn validate_tun_ip(ip: std::net::Ipv4Addr, tun_name: &str) -> Result<(), String> {
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_link_local()
        || ip.is_documentation()
    {
        return Err(format!("tun_ip 不能是保留/组播/广播/链路本地地址: {ip}"));
    }
    if let Ok(list) = hypernet_nics::enumerate_adapters() {
        for a in list {
            if a.name.eq_ignore_ascii_case(tun_name) {
                continue;
            }
            let (Some(addr), Some(prefix)) = (a.ipv4, a.prefix_length) else {
                continue;
            };
            if same_subnet(ip, addr, prefix) {
                return Err(format!(
                    "tun_ip {ip} 与网卡 {} 的 {addr}/{prefix} 网段冲突",
                    a.name
                ));
            }
        }
    }
    Ok(())
}

/// `download.start` 的出口绑定决策（纯函数，便于单测）。
#[derive(Debug, PartialEq, Eq)]
enum EgressPlan {
    /// 有健康出口：绑定这些源 IP。
    Bound,
    /// 数据面运行中但出口全部不健康（冷却/故障）：拒绝，不回落默认路由。
    RejectNoHealthy,
    /// 出口池正在重建（链路切换窗口）：拒绝并可重试，不回落默认路由。
    RejectReconfiguring,
    /// 数据面从未启动：兼容直连（不计入聚合加速）。
    Direct,
}

/// 判定顺序即安全性优先级：先看有无出口，再看「运行中但不可用」，
/// 最后才允许直连。`proxy_running` 只表示代理句柄存在，`data_plane_running`
/// 表示 TUN 接管仍在运行——重建窗口两者的组合是 `(false, true)`。
fn plan_egress(
    egress: &Option<Vec<String>>,
    proxy_running: bool,
    data_plane_running: bool,
) -> EgressPlan {
    if egress.is_some() {
        return EgressPlan::Bound;
    }
    if proxy_running {
        return EgressPlan::RejectNoHealthy;
    }
    if data_plane_running {
        return EgressPlan::RejectReconfiguring;
    }
    EgressPlan::Direct
}

#[cfg(test)]
mod tests {
    use super::*;

    // v4.81（V-01）：出口池重建窗口不得被误判为「数据面未启动」而直连。
    #[test]
    fn egress_plan_rejects_rebuild_window_instead_of_direct() {
        // 重建窗口：代理句柄已 take（false），但 TUN 仍在接管（true）。
        assert_eq!(
            plan_egress(&None, false, true),
            EgressPlan::RejectReconfiguring
        );
        // 从未启动：两者皆 false，才允许兼容直连。
        assert_eq!(plan_egress(&None, false, false), EgressPlan::Direct);
    }

    #[test]
    fn egress_plan_priority_and_bound_passthrough() {
        let ips = Some(vec!["192.168.1.2".to_string()]);
        assert_eq!(plan_egress(&ips, true, true), EgressPlan::Bound);
        // 运行中但出口全不健康：拒绝，且优先级高于重建判定。
        assert_eq!(plan_egress(&None, true, true), EgressPlan::RejectNoHealthy);
    }

    #[test]
    fn r04_compact_download_status_keeps_attribution_drops_long_text() {
        // v4.56 R-04：单条任务超帧预算时降级摘要，统计/归属字段必须保留。
        let mut st = proto::DownloadStatusResult {
            task_id: "dl-1".into(),
            started_at: 0,
            state: proto::DownloadState::Running,
            downloaded: 1024,
            total: Some(4096),
            speed_bps: 512,
            path: Some("D:\\".to_string() + &"p".repeat(400)),
            error: Some("e".repeat(400)),
            filename: "a".repeat(300) + ".bin",
            url: "http://example/".to_string() + &"x".repeat(100_000),
            egress: vec!["192.168.1.2".into()],
            per_egress_bytes: vec![("192.168.1.2".into(), 1024)],
            peak_speed_bps: 2048,
            avg_speed_bps: 1536,
            per_egress_perf: vec![proto::EgressPerf {
                ip: "192.168.1.2".into(),
                bytes: 1024,
                peak_bps: 2048,
                avg_bps: 1536,
            }],
            chunks_total: 8,
            chunks_done: 2,
        };
        compact_download_status(&mut st, false);
        assert!(st.url.is_empty(), "URL 必须剥离");
        // 逐出口明细优先丢弃；UI 会回退到 per_egress_bytes 只显示累计字节。
        assert!(st.per_egress_perf.is_empty(), "逐出口明细必须被裁掉");
        assert_eq!(st.error.as_ref().unwrap().chars().count(), 160);
        assert_eq!(st.path.as_ref().unwrap().chars().count(), 260);
        assert_eq!(st.downloaded, 1024);
        assert_eq!(st.per_egress_bytes, vec![("192.168.1.2".to_string(), 1024)]);
        assert_eq!(st.chunks_done, 2);
        compact_download_status(&mut st, true);
        assert!(st.error.is_none() && st.path.is_none(), "严重降级应去掉诊断文本");
        assert_eq!(st.filename.chars().count(), 255);
        assert_eq!(st.egress.len(), 1, "归属字段不能被裁掉");
        let json = serde_json::to_string(&st).expect("摘要应可序列化");
        assert!(json.len() < 1024, "摘要应远小于帧预算，实际 {}", json.len());
    }

    #[test]
    fn subnet_matching_is_prefix_aware() {
        assert!(same_subnet(
            std::net::Ipv4Addr::new(10, 99, 0, 1),
            std::net::Ipv4Addr::new(10, 99, 0, 254),
            24
        ));
        assert!(!same_subnet(
            std::net::Ipv4Addr::new(10, 99, 0, 1),
            std::net::Ipv4Addr::new(10, 98, 0, 1),
            24
        ));
        assert!(same_subnet(
            std::net::Ipv4Addr::new(10, 0, 0, 1),
            std::net::Ipv4Addr::new(192, 168, 1, 1),
            0
        ));
    }

    #[test]
    fn reserved_tun_ip_is_rejected() {
        for ip in [
            std::net::Ipv4Addr::UNSPECIFIED,
            std::net::Ipv4Addr::LOCALHOST,
            std::net::Ipv4Addr::new(224, 0, 0, 1),
            std::net::Ipv4Addr::BROADCAST,
            std::net::Ipv4Addr::new(169, 254, 1, 1),
        ] {
            assert!(
                validate_tun_ip(ip, "HyperNet").is_err(),
                "保留地址应被拒绝: {ip}"
            );
        }
    }

    #[test]
    fn download_clear_completed_requires_trust_and_auth() {
        // HN-NEW-01：clear_completed 是变更操作，必须同样受受信客户端 + 两阶段认证约束。
        let state = std::sync::Arc::new(CoreState::new("console"));
        let req = proto::Request {
            id: "c1".into(),
            method: proto::methods::DOWNLOAD_CLEAR_COMPLETED.into(),
            params: serde_json::json!({}),
        };

        // 未受信客户端 → UNAUTHORIZED
        let mut authed = true;
        let mut auth_ok = true;
        let mut sid = "s".to_string();
        let mut challenge = "c".to_string();
        let resp = dispatch(&req, &state, &mut authed, &mut auth_ok, &mut sid, &mut challenge, 1, false, None);
        assert_eq!(
            resp.error.map(|e| e.code),
            Some(proto::errors::UNAUTHORIZED.to_string()),
            "未受信客户端不得清除任务"
        );

        // 受信但未完成两阶段认证 → NOT_AUTHENTICATED
        let mut authed2 = false;
        let mut auth_ok2 = false;
        let resp2 = dispatch(&req, &state, &mut authed2, &mut auth_ok2, &mut sid, &mut challenge, 1, true, None);
        assert_eq!(
            resp2.error.map(|e| e.code),
            Some(proto::errors::NOT_AUTHENTICATED.to_string()),
            "未认证客户端不得清除任务"
        );

        // 受信 + 已认证 → 允许
        let mut authed3 = true;
        let mut auth_ok3 = true;
        let resp3 = dispatch(&req, &state, &mut authed3, &mut auth_ok3, &mut sid, &mut challenge, 1, true, None);
        assert!(resp3.error.is_none(), "受信且已认证应允许清除");
    }

    #[test]
    fn download_clear_single_requires_trust_and_rejects_active_or_missing() {
        // v4.81：单条清除同样是变更操作，必须受信 + 两阶段认证。
        // 授权通过后，空任务表应返回 TASK_NOT_FOUND（而不是 UNAUTHORIZED），
        // 证明确实走到了 handler 而不是被门禁挡住。
        let state = std::sync::Arc::new(CoreState::new("console"));
        let req = proto::Request {
            id: "c2".into(),
            method: proto::methods::DOWNLOAD_CLEAR.into(),
            params: serde_json::json!({ "taskId": "dl-missing" }),
        };
        let mut authed = true;
        let mut auth_ok = true;
        let mut sid = "s".to_string();
        let mut challenge = "c".to_string();
        let resp = dispatch(&req, &state, &mut authed, &mut auth_ok, &mut sid, &mut challenge, 1, false, None);
        assert_eq!(
            resp.error.map(|e| e.code),
            Some(proto::errors::UNAUTHORIZED.to_string()),
            "未受信客户端不得清除任务"
        );

        let mut authed2 = true;
        let mut auth_ok2 = true;
        let resp2 = dispatch(&req, &state, &mut authed2, &mut auth_ok2, &mut sid, &mut challenge, 1, true, None);
        assert_eq!(
            resp2.error.map(|e| e.code),
            Some(proto::errors::TASK_NOT_FOUND.to_string()),
            "受信且已认证后应进入 handler：不存在的任务返回 TASK_NOT_FOUND"
        );

        // 缺 taskId 属于参数错误，不能静默变成「全清」。
        let mut authed3 = true;
        let mut auth_ok3 = true;
        let bad = proto::Request {
            id: "c3".into(),
            method: proto::methods::DOWNLOAD_CLEAR.into(),
            params: serde_json::json!({}),
        };
        let resp3 = dispatch(&bad, &state, &mut authed3, &mut auth_ok3, &mut sid, &mut challenge, 1, true, None);
        assert_eq!(
            resp3.error.map(|e| e.code),
            Some(proto::errors::INVALID_PARAMS.to_string()),
            "缺 taskId 必须报参数错误"
        );
    }

    #[test]
    fn download_start_requires_auth_and_trust() {
        let state = std::sync::Arc::new(CoreState::new("console"));
        let mut authed = false;
        let mut auth_ok = false;
        let mut sid = String::new();
        let mut challenge = String::new();
        let req = proto::Request {
            id: "t1".into(),
            method: proto::methods::DOWNLOAD_START.into(),
            params: serde_json::json!({
                "url": "https://example.com/x",
                "filename": "x.bin",
                "target_dir": "C:\\Downloads",
                "total_bytes": 1024,
            }),
        };

        // console 模式 trusted=true，但未完成两阶段认证 → 拒绝
        let resp = dispatch(&req, &state, &mut authed, &mut auth_ok, &mut sid, &mut challenge, 1, true, None);
        assert_eq!(
            resp.error.map(|e| e.code),
            Some(proto::errors::NOT_AUTHENTICATED.to_string())
        );
    }

    #[test]
    fn download_start_rejects_empty_target_dir() {
        let state = std::sync::Arc::new(CoreState::new("console"));
        let mut authed = true;
        let mut auth_ok = true;
        let mut sid = "s-test".to_string();
        let mut challenge = "c-test".to_string();
        let req = proto::Request {
            id: "t2".into(),
            method: proto::methods::DOWNLOAD_START.into(),
            params: serde_json::json!({
                "url": "https://example.com/x",
                "filename": "x.bin",
                "target_dir": "  ",
                "total_bytes": 1024,
            }),
        };

        let resp = dispatch(&req, &state, &mut authed, &mut auth_ok, &mut sid, &mut challenge, 1, true, None);
        assert_eq!(
            resp.error.map(|e| e.code),
            Some(proto::errors::SECURITY_POLICY_REJECTED.to_string())
        );
    }

    #[test]
    fn download_start_rejects_target_outside_caller_downloads() {
        // N-01：即使 target_dir 非空且文件名合法，只要不在调用者下载目录之下
        // 就必须拒绝。这里用真实存在的 C:\Windows\System32 与临时目录作根，
        // 确保走的是「越界」分支而非「路径不存在」分支。
        let state = std::sync::Arc::new(CoreState::new("console"));
        let mut authed = true;
        let mut auth_ok = true;
        let mut sid = "s-test".to_string();
        let mut challenge = "c-test".to_string();
        let req = proto::Request {
            id: "t3".into(),
            method: proto::methods::DOWNLOAD_START.into(),
            params: serde_json::json!({
                "url": "https://example.com/x",
                "filename": "x.bin",
                "target_dir": "C:\\Windows\\System32",
                "total_bytes": 1024,
            }),
        };
        let root = std::env::temp_dir();
        let resp = dispatch(
            &req,
            &state,
            &mut authed,
            &mut auth_ok,
            &mut sid,
            &mut challenge,
            1,
            true,
            Some(root.as_path()),
        );
        assert_eq!(
            resp.error.map(|e| e.code),
            Some(proto::errors::SECURITY_POLICY_REJECTED.to_string())
        );
    }

    #[test]
    fn download_start_rejects_when_caller_dir_unknown() {
        // N-01：无法确认调用者下载目录时必须 fail-closed，不得写盘。
        let state = std::sync::Arc::new(CoreState::new("console"));
        let mut authed = true;
        let mut auth_ok = true;
        let mut sid = "s-test".to_string();
        let mut challenge = "c-test".to_string();
        let req = proto::Request {
            id: "t4".into(),
            method: proto::methods::DOWNLOAD_START.into(),
            params: serde_json::json!({
                "url": "https://example.com/x",
                "filename": "x.bin",
                "target_dir": std::env::temp_dir().to_string_lossy(),
                "total_bytes": 1024,
            }),
        };
        let resp = dispatch(
            &req,
            &state,
            &mut authed,
            &mut auth_ok,
            &mut sid,
            &mut challenge,
            1,
            true,
            None,
        );
        assert_eq!(
            resp.error.map(|e| e.code),
            Some(proto::errors::SECURITY_POLICY_REJECTED.to_string())
        );
    }
}
