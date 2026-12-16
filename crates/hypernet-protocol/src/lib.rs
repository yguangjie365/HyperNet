//! HyperNet 协议唯一真源（SSOT）。
//!
//! 所有 RPC 方法名、载荷字段、能力声明与错误码以此处类型定义为准。
//! 来源：`Doc/详细设计.md` v0.7 §3.1（v0.5 统一命名）。
//!
//! 本阶段（P0-0 技术验证）仅定义最小骨架；完整方法集在协议层实现阶段补全。

use serde::{Deserialize, Serialize};

/// 协议版本。additive 演进：已有字段永不改名/改类型/改语义。
pub const PROTOCOL_VERSION: u32 = 1;

/// 命名管道路径。
pub const CORE_PIPE_PATH: &str = r"\\.\pipe\hypernet-core";

/// JSONL 单帧最大字节数（64 KiB）。
///
/// 与管道读取缓冲一致（审查 MN-3）：此前声明 1 MiB，但管道缓冲只有
/// 64 KiB，缓冲填满即报"单帧超长"——按 1 MiB 构造请求的客户端会被
/// 意外断开。RPC 消息是 JSON（实际几十 KB 量级），64 KiB 足够；
/// 服务端按此常量强制执行。
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// 客户端类型。权限以服务端进程身份校验为准，此字段仅作声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientType {
    Ui,
    Bridge,
}

/// 能力协商声明（engine.hello）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub protocol: u32,
    pub ipv4_aggregation: bool,
    pub ipv6_aggregation: bool,
    pub udp: bool,
    pub icmp: bool,
    pub download_takeover: bool,
    pub proxy_entry: bool,
    pub tun_entry: bool,
}

impl Capabilities {
    /// 当前版本（P2 起）：IPv4 聚合 + TUN 入口 + UDP 转发均已实测；
    /// 下载接管在 P2 接入（ICMP 聚合仍未实现）。
    ///
    /// 注意：方法名保持 `p0_baseline` 不改（additive 演进纪律），
    /// 仅 `download_takeover` 能力位随 P2 实现打开。
    pub fn p0_baseline() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            ipv4_aggregation: true,
            ipv6_aggregation: false,
            udp: true,
            icmp: false,
            download_takeover: true,
            proxy_entry: true,
            tun_entry: true,
        }
    }
}

/// 请求-ID 追踪用前缀（探针阶段独立使用，不与 RPC 混淆）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestId(pub String);

// ---------------------------------------------------------------------------
// RPC 信封（JSONL：一行一帧）
// ---------------------------------------------------------------------------

/// 方法名常量。additive 演进：只增不改。
pub mod methods {
    /// 握手：协商协议版本与能力，返回会话信息。必须是连接后的第一个请求。
    pub const ENGINE_HELLO: &str = "engine.hello";
    /// 两阶段认证第二阶段：用 hello 返回的 challenge 完成认证。
    pub const ENGINE_AUTH: &str = "engine.auth";
    /// 存活探测。
    pub const ENGINE_PING: &str = "engine.ping";
    /// 运行状态快照（版本、能力、链路、任务计数）。
    pub const ENGINE_STATUS: &str = "engine.status";
    /// 请求服务端退出。**仅控制台模式可用**，服务模式下由 SCM 控制生命周期。
    pub const ENGINE_SHUTDOWN: &str = "engine.shutdown";

    /// 启动数据面（tun2socks + TUN 网络配置 + 内置代理）。
    pub const TUNNEL_START: &str = "engine.tunnel.start";
    /// 停止数据面（先回滚网络，再终止 tun2socks）。
    pub const TUNNEL_STOP: &str = "engine.tunnel.stop";
    /// 查询数据面状态。
    pub const TUNNEL_STATUS: &str = "engine.tunnel.status";

    /// 仅启动内置代理（系统代理/E1 模式，不创建 TUN、不改路由）。
    pub const PROXY_START: &str = "engine.proxy.start";
    /// 停止内置代理（数据面运行中不可用）。
    pub const PROXY_STOP: &str = "engine.proxy.stop";
    /// 查询内置代理状态（代理独立模式与隧道模式共用）。
    pub const PROXY_STATUS: &str = "engine.proxy.status";

    // ---- P2 下载接管（设计 §3.0 方法集，additive 演进：只增不改） ----

    /// 探测最终 URL 的大小、Range 支持与校验器。扩展侧 HEAD 不可用时由 Bridge 代发。
    pub const DOWNLOAD_PROBE: &str = "download.probe";
    /// 接管下载：取消浏览器原生下载后由 Range 引擎接管。
    pub const DOWNLOAD_START: &str = "download.start";
    /// 取消接管任务。
    pub const DOWNLOAD_CANCEL: &str = "download.cancel";
    /// 查询接管任务进度。
    pub const DOWNLOAD_STATUS: &str = "download.status";
    /// 列出全部接管任务（UI 任务卡数据源）。
    pub const DOWNLOAD_LIST: &str = "download.list";
    /// 清除所有终态任务（完成/失败/取消），供 UI 手动清理任务列表。
    pub const DOWNLOAD_CLEAR_COMPLETED: &str = "download.clear_completed";
    /// 清除单条终态任务（`{ taskId }`）。活跃任务会被拒绝，需先 cancel。
    pub const DOWNLOAD_CLEAR: &str = "download.clear";
    /// 进程级连接与速率统计（应用加速页数据源，只读）。
    pub const APP_STATS: &str = "app.stats";
    /// 一键诊断包：汇总网卡/隧道/代理/调度快照（P3 §8.1，只读）。
    pub const DIAGNOSTIC_RUN: &str = "diagnostic.run";
}

/// 扩展 ↔ Bridge（Native Messaging）消息类型常量（设计 §3.2）。
///
/// 这些是 `download.*` Core RPC 在 Native Messaging 传输层的映射标签，
/// 不是独立协议。映射关系由 [`native_to_rpc`] 定义并单测。
pub mod native_messages {
    /// 扩展 → Bridge：探测资源元信息。
    pub const PROBE_SIZE: &str = "probeSize";
    /// 扩展 → Bridge：请求接管下载。
    pub const TAKE_OVER: &str = "takeOver";
    /// 扩展 → Bridge：查询任务进度。
    pub const QUERY_STATUS: &str = "queryStatus";
    /// 扩展 → Bridge：取消任务。
    pub const CANCEL: &str = "cancel";
    /// v4.56 R-06：扩展 → Bridge，查询接管文件是否已落盘（Core 重启后任务表丢失时用）。
    /// 这是 Bridge 本地只读查询，不映射为 Core RPC。
    pub const CHECK_FILE: &str = "checkFile";

    /// Bridge → 扩展：`probeSize` 的成功响应。
    pub const SIZE: &str = "size";
    /// Bridge → 扩展：`takeOver` 的成功响应。
    pub const ACCEPTED: &str = "accepted";
    /// Bridge → 扩展：`takeOver` 的拒绝响应。
    pub const REJECTED: &str = "rejected";
    /// Bridge → 扩展：`queryStatus` 的进度推送。
    pub const PROGRESS: &str = "progress";
    /// Bridge → 扩展：任务完成。
    pub const COMPLETED: &str = "completed";
    /// Bridge → 扩展：任务失败。
    pub const FAILED: &str = "failed";
    /// Bridge → 扩展：`checkFile` 的只读结果。
    pub const FILE_STATUS: &str = "fileStatus";

    /// 消息类型字段名（所有 Native Messaging 帧统一使用）。
    pub const TYPE_FIELD: &str = "type";
}

/// 扩展消息类型 → Core RPC 方法名的唯一映射表（设计 §3.0）。
///
/// 返回 `None` 表示该消息不是发往 Core 的请求（例如 Bridge → 扩展的
/// `size`/`progress` 等下行通知，或未知类型）。
pub fn native_to_rpc(msg_type: &str) -> Option<&'static str> {
    match msg_type {
        native_messages::PROBE_SIZE => Some(methods::DOWNLOAD_PROBE),
        native_messages::TAKE_OVER => Some(methods::DOWNLOAD_START),
        native_messages::QUERY_STATUS => Some(methods::DOWNLOAD_STATUS),
        native_messages::CANCEL => Some(methods::DOWNLOAD_CANCEL),
        _ => None,
    }
}

/// 错误码常量。
pub mod errors {
    /// 帧不是合法 JSON 或缺少必需字段。
    pub const INVALID_REQUEST: &str = "invalid_request";
    /// 方法名未知。
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    /// 未握手就调用了需要会话的方法。
    pub const NOT_AUTHENTICATED: &str = "not_authenticated";
    /// 客户端进程身份校验失败。
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// 协议版本不兼容。
    pub const PROTOCOL_MISMATCH: &str = "protocol_mismatch";
    /// 服务端内部错误。
    pub const INTERNAL: &str = "internal";

    // ---- P2 下载接管错误码 ----

    /// 方法参数缺失或类型错误（与 INVALID_REQUEST 的 JSON 语法错误区分）。
    pub const INVALID_PARAMS: &str = "invalid_params";
    /// 当前模式不支持该操作（例如能力协商中 download_takeover=false）。
    pub const UNSUPPORTED_MODE: &str = "unsupported_mode";
    /// 目标资源不支持 Range，已降级为单流。
    pub const RANGE_UNSUPPORTED: &str = "range_unsupported";
    /// 下载任务创建失败。
    pub const START_FAILED: &str = "start_failed";
    /// 任务 ID 不存在或已结束。
    pub const TASK_NOT_FOUND: &str = "task_not_found";
    /// 安全策略拒绝（路径越界、校验器不一致、未授权等）。
    pub const SECURITY_POLICY_REJECTED: &str = "security_policy_rejected";
    /// 两阶段交接令牌缺失、过期或与 URL 不匹配。
    pub const HANDOFF_EXPIRED: &str = "handoff_expired";
    /// 数据面运行中但用户限定的出口全部不健康（冷却/故障），
    /// 拒绝接管以避免静默回落默认路由（v4.52）。扩展侧据此回退浏览器原生下载。
    pub const NO_HEALTHY_EGRESS: &str = "no_healthy_egress";
    /// 数据面正在运行，但出口池处于**重建窗口**（用户切换链路时的
    /// 停旧池 → bind 新端口 → 发布新池，百毫秒级）。
    ///
    /// 该窗口内 `proxy` 句柄为空，与「数据面从未启动」在 `proxy_status`
    /// 上表现一致；若按「未启动」处理会静默走系统默认路由，等于绕过用户
    /// 限定的出口。此错误码是**可重试**的：扩展侧应稍后重试或回退浏览器
    /// 原生下载，而不是直连。
    pub const EGRESS_RECONFIGURING: &str = "egress_reconfiguring";
}

/// 客户端请求帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    /// 客户端生成的请求 ID，响应原样带回。
    pub id: String,
    pub method: String,
    /// 方法参数；无参数时可为 null。
    #[serde(default)]
    pub params: serde_json::Value,
}

/// 服务端响应帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: impl Into<String>, result: serde_json::Value) -> Self {
        Self {
            id: id.into(),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            result: None,
            error: Some(RpcError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

/// `engine.hello` 参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloParams {
    pub protocol: u32,
    pub client: ClientType,
    /// 客户端自报的版本号（仅记录，不用于鉴权）。
    #[serde(default)]
    pub client_version: String,
}

/// `engine.hello` 结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol: u32,
    pub capabilities: Capabilities,
    /// 服务端分配的会话 ID。
    pub session_id: String,
    /// 两阶段认证 challenge：客户端必须在 `engine.auth` 原样回传。
    #[serde(default)]
    pub challenge: String,
    pub server_version: String,
    /// 服务运行模式："service" 或 "console"。
    pub mode: String,
}

/// `engine.auth` 参数（两阶段认证第二阶段）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthParams {
    pub session_id: String,
    pub challenge: String,
}

/// `engine.tunnel.start` 参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelStartParams {
    /// Wintun 适配器名（tun2socks 创建，控制面按名字接管）。
    pub tun_name: String,
    /// TUN 的 IPv4（如 "10.99.0.1"，配 /24）。
    pub tun_ip: String,
    /// 出口池（物理网卡 IfIndex 列表）。
    pub if_indices: Vec<u32>,
    /// 内置代理监听端口（SOCKS5/HTTP 同端口自动识别）。
    pub proxy_port: u16,
    /// 可选：显式指定 tun2socks 路径；缺省查 HYPERNET_TUN2SOCKS 或
    /// `%USERPROFILE%\go\bin\tun2socks.exe`。
    #[serde(default)]
    pub tun2socks_path: Option<String>,
}

/// `engine.proxy.start` 参数（E1 系统代理模式，不改路由）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyStartParams {
    pub if_indices: Vec<u32>,
    pub proxy_port: u16,
}

/// `engine.proxy.*` 结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyStatusResult {
    pub running: bool,
    pub port: Option<u16>,
    /// 出口池健康快照；代理未运行时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<Vec<EgressHealthResult>>,
}

/// `engine.tunnel.status` 结果（start/stop 也返回同一结构）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelStatusResult {    pub running: bool,
    pub tun_name: String,
    pub if_index: Option<u32>,
    pub tun2socks_pid: Option<u32>,
    pub proxy_port: Option<u16>,
    pub error: Option<String>,
    /// 出口池健康快照（数据面未启动时为 null）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<Vec<EgressHealthResult>>,
}

/// 单个出口的运行状态（P1 健康管理透出）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressHealthResult {
    pub if_index: u32,
    pub name: String,
    pub ipv4: Option<String>,
    /// 活跃连接数。
    pub busy: usize,
    /// 连续超时失败次数。
    pub consec_fail: u32,
    /// 是否正在冷却（连续超时触发的退避）。
    pub cooling: bool,
    /// 剩余冷却毫秒数（cooling=false 时为 0）。
    pub cooldown_left_ms: u64,
    /// 窗口吞吐（字节/秒），来自代理流式记账；旧客户端缺省为 0。
    #[serde(default)]
    pub bytes_per_sec: f64,
    /// v4.66：该出口累计上行字节（旧版本缺省 0）。
    #[serde(default)]
    pub upload_bytes: u64,
    /// v4.66：该出口累计下行字节（旧版本缺省 0）。
    #[serde(default)]
    pub download_bytes: u64,
    /// v4.67：链路质量（旧版本缺省 0；样本不足时 confidence=0）。
    #[serde(default)]
    pub rtt_ms: f64,
    #[serde(default)]
    pub loss_rate: f64,
    #[serde(default)]
    pub health_score: f64,
    #[serde(default)]
    pub confidence: f64,
}

/// `engine.status` 结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResult {
    pub protocol: u32,
    pub server_version: String,
    pub mode: String,
    pub uptime_seconds: u64,
    /// 当前已建立的客户端会话数。
    pub sessions: usize,
    /// 已处理的请求总数。
    pub requests_handled: u64,
    /// 枚举到的网卡数量（P0-1 仅做只读透出）。
    pub adapters: usize,
}

// ---------------------------------------------------------------------------
// P2 下载接管类型（设计 §3.2 / §3.4；本轮只定义协议骨架，不接真实下载）
// ---------------------------------------------------------------------------

/// 单个 HTTP 头（大小写保留，便于原样转发给源站）。
///
/// Cookie 复用同一结构，但必须带上浏览器 Cookie 的完整作用域属性：
/// `domain` + `path` + `secure` + `host_only`。下载器按 RFC 6265 在每一跳
/// 重定向上重新判定，避免把登录态发给重定向后的第三方域名、子域、HTTP
/// 地址或路径范围外的请求（HN-01）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Cookie 的 Path 作用域；普通请求头为 None（等价 `/`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Cookie 的 Secure 属性；普通请求头为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,
    /// Cookie 是否 host-only（无 Domain 属性，只发给精确主机）；
    /// 普通请求头为 None。扩展按 camelCase `hostOnly` 发送。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "hostOnly"
    )]
    pub host_only: Option<bool>,
}

/// `download.probe` 参数（扩展 `probeSize` 消息映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProbeParams {
    /// 跟随重定向后的最终 URL 由实现侧探测得出；此处为原始 URL。
    pub url: String,
    #[serde(default)]
    pub headers: Vec<Header>,
    /// 仅当前下载 URL 的 Cookie；认证下载探测必需。
    #[serde(default)]
    pub cookies: Vec<Header>,
    /// 浏览器下载来源页；非空时以 `-e` 附加为 Referer（部分 CDN 校验）。
    #[serde(default)]
    pub referrer: String,
    /// 浏览器真实 UA；为空时下载器使用内置主流浏览器 UA。
    #[serde(default)]
    pub user_agent: String,
}

/// `download.probe` 结果（Bridge `size` 消息映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProbeResult {
    /// 最终 URL（重定向链末端），分块判定必须基于此 URL。
    pub final_url: String,
    /// Content-Length；缺失或 chunked 时为 None，实现须降级单流。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// 是否支持 Range 请求（Accept-Ranges / 探测性 206）。
    pub supports_range: bool,
    /// 强校验器：用于续传一致性绑定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// 两阶段交接令牌：扩展必须先确认 Core 能接住，才取消浏览器副本。
    /// 旧版扩展不带该字段时，`download.start` 仍按兼容路径受理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_token: Option<String>,
}

/// `download.start` 参数（扩展 `takeOver` 消息映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadStartParams {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<Header>,
    /// 仅为认证态所需域名返回的 Cookie；无授权不传。
    #[serde(default)]
    pub cookies: Vec<Header>,
    /// 浏览器原下载项的文件名，仅作展示与落盘命名参考。
    pub filename: String,
    /// 目标目录由用户会话侧（Bridge）决定，Core 不自行假定。
    pub target_dir: String,
    /// 浏览器下载来源页（`downloads.DownloadItem.referrer`）；非空时
    /// 引擎以 `-e` 附加为 Referer——实测 NVIDIA CDN 校验 Referer，
    /// 缺失则 Range GET 403。
    #[serde(default)]
    pub referrer: String,
    /// 接管判定时的资源大小（来自 Range 探针、HEAD 或 onChanged）。
    #[serde(default)]
    pub total_bytes: Option<u64>,
    /// `download.probe` 返回的一次性令牌；15 秒内有效，与 URL 绑定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_token: Option<String>,
    /// 浏览器真实 UA；为空时下载器使用内置主流浏览器 UA。
    #[serde(default)]
    pub user_agent: String,
    /// P2-08 客户端请求 ID：同一 ID 重复提交只创建一个任务，返回既有 task_id。
    /// 扩展侧重试（如 onChanged 二次触发）必须携带相同 ID 才能幂等。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// `download.start` 结果（Bridge `accepted` 消息映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadStartResult {
    pub task_id: String,
}

/// `download.cancel` / `download.status` 参数（扩展 `cancel` / `queryStatus` 映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTaskParams {
    pub task_id: String,
}

/// 接管任务状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    /// 已受理，尚未开始分块。
    Pending,
    /// Range 分块下载中。
    Running,
    /// 全部块完成并已原子重命名。
    Completed,
    /// 用户取消。
    Canceled,
    /// 失败（原因见 error）。
    Failed,
}

/// `download.status` 结果（Bridge `progress` / `completed` / `failed` 映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadStatusResult {
    pub task_id: String,
    /// 任务开始时刻（Unix 秒，0 = 未知）。UI「最近任务」排序用。
    #[serde(default)]
    pub started_at: u64,
    pub state: DownloadState,
    pub downloaded: u64,
    #[serde(default)]
    pub total: Option<u64>,
    /// 字节/秒。
    #[serde(default)]
    pub speed_bps: u64,
    /// 完成后的落盘路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 文件名（UI 任务卡展示；旧 Core 缺字段默认空）。
    #[serde(default)]
    pub filename: String,
    /// 原始下载 URL。
    #[serde(default)]
    pub url: String,
    /// 绑定出口源 IP 列表。
    #[serde(default)]
    pub egress: Vec<String>,
    /// 每出口已交付字节 [(ip, bytes)]，聚合加速的直接证据。
    #[serde(default)]
    pub per_egress_bytes: Vec<(String, u64)>,
    /// 整体峰值速率（字节/秒）。任务完成后 `speed_bps` 归零，这里是
    /// 用户回看"这次到底跑多快"的唯一证据。旧 Core 缺省 0。
    #[serde(default)]
    pub peak_speed_bps: u64,
    /// 整体平均速率 = 已下载字节 / 任务运行秒数。旧 Core 缺省 0。
    #[serde(default)]
    pub avg_speed_bps: u64,
    /// 每出口性能明细（峰值/平均）。旧 Core 缺省为空，UI 应回退到
    /// `per_egress_bytes` 仅展示累计字节。
    #[serde(default)]
    pub per_egress_perf: Vec<EgressPerf>,
    /// 分块总数（0=单流）。
    #[serde(default)]
    pub chunks_total: usize,
    /// 已完成分块数。
    #[serde(default)]
    pub chunks_done: usize,
}

/// 单条出口在本次任务中的性能证据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EgressPerf {
    /// 出口源 IP（空串=默认路由直连）。
    pub ip: String,
    /// 该出口累计交付字节。
    pub bytes: u64,
    /// 该出口观测到的峰值速率（字节/秒）。
    #[serde(default)]
    pub peak_bps: u64,
    /// 该出口平均速率 = 累计字节 / 任务运行秒数。
    #[serde(default)]
    pub avg_bps: u64,
}

/// `download.list` 结果：全部接管任务状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadListResult {
    pub tasks: Vec<DownloadStatusResult>,
    /// M-05：任务列表按字节预算裁剪后为 true，UI 应提示"仅显示最近任务"。
    /// additive 字段，缺省视为 false。
    #[serde(default)]
    pub truncated: bool,
}

/// `app.stats` 结果：进程级连接与速率（应用加速页的真实数据源）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStatsResult {
    pub apps: Vec<AppStatEntry>,
    /// 本机系统代理端口（用于判定进程连接是否真的走了代理）。
    pub proxy_port: u16,
    /// 采样时刻的系统代理是否在运行；未运行时 `via_proxy` 恒为 false。
    pub proxy_running: bool,
}

/// 单个进程的连接与吞吐快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStatEntry {
    pub pid: u32,
    /// 进程可执行文件名（小写，如 `steam.exe`）。
    pub exe: String,
    /// 该进程当前 TCP 连接数（ESTABLISHED）。
    pub connections: usize,
    /// 其中真的走了加速通路的连接数：系统代理（127.0.0.1:proxy_port）
    /// 或 TUN 全局分流（本地地址为 TUN 适配器地址）。
    pub proxied: usize,
    /// 经本代理的累计字节（仅加速流量；直连流量系统无用户态计数）。
    pub proxied_bytes: u64,
    /// 经本代理的瞬时速率（字节/秒，按两次采样差值计算）。
    pub bytes_per_sec: u64,
}

// ---------------------------------------------------------------------------
// P3 诊断包（详细设计 §8.1）：一键导出结构化状态快照
// ---------------------------------------------------------------------------

/// `diagnostic.run` 结果：现场问题的结构化快照，避免"现场猜原因"。
///
/// 设计 §8.1 要求至少含网卡表、Wintun IfIndex、WFP 状态、活跃流、调度权重、
/// 最近安全事件。当前实现提供其中可由 Core 直接观测的子集；WFP 命中计数与
/// L3 出口验证尚未接入（如实标注 `unverified`），不伪造数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticResult {
    /// 导出时刻（Unix 秒）。
    pub timestamp: u64,
    /// Core 运行模式（console/service）。
    pub mode: String,
    /// 协议版本。
    pub protocol: u32,
    /// 网卡快照（真实枚举结果）。
    pub adapters: Vec<DiagnosticAdapter>,
    /// IPv4 路由表快照（排查 /1 路由残留与崩溃回滚）。
    pub routes: Vec<DiagnosticRoute>,
    /// 数据面状态摘要。
    pub data_plane: DiagnosticDataPlane,
    /// 接管任务数。
    pub download_tasks: usize,
    /// 尚未接入验证的维度（如实列出，不伪造）。
    pub unverified: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticAdapter {
    pub if_index: u32,
    pub name: String,
    pub kind: String,
    pub ipv4: Option<String>,
    pub mtu: u32,
    /// oper_status == Up 且非虚拟网卡。仅表示接口可用，不代表正在被聚合。
    pub healthy: bool,
}

/// 真实 IPv4 路由表条目（来自 GetIpForwardTable2），用于排查 /1 路由残留。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticRoute {
    pub destination: String,
    pub prefix_length: u8,
    pub next_hop: String,
    pub interface_index: u32,
    pub metric: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticDataPlane {
    /// 隧道（TUN）是否在跑。
    pub tunnel_running: bool,
    /// 系统代理是否在跑。
    pub proxy_running: bool,
    /// 代理端口。
    pub proxy_port: Option<u16>,
    /// 出口健康快照（每卡权重/locale）。
    pub egress: Vec<DiagnosticEgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticEgress {
    pub if_index: u32,
    pub name: String,
    pub ipv4: Option<String>,
    pub busy: usize,
    pub bytes_per_sec: f64,
    pub cooling: bool,
    pub consec_fail: u32,
    pub cooldown_left_ms: u64,
}

// ---------------------------------------------------------------------------
// 单测：协议映射表与类型序列化契约
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_to_rpc_maps_all_request_types() {
        assert_eq!(
            native_to_rpc(native_messages::PROBE_SIZE),
            Some(methods::DOWNLOAD_PROBE)
        );
        assert_eq!(
            native_to_rpc(native_messages::TAKE_OVER),
            Some(methods::DOWNLOAD_START)
        );
        assert_eq!(
            native_to_rpc(native_messages::QUERY_STATUS),
            Some(methods::DOWNLOAD_STATUS)
        );
        assert_eq!(
            native_to_rpc(native_messages::CANCEL),
            Some(methods::DOWNLOAD_CANCEL)
        );
    }

    #[test]
    fn native_to_rpc_rejects_downstream_and_unknown() {
        // 下行消息不是发往 Core 的请求，映射必须为 None。
        for t in [
            native_messages::SIZE,
            native_messages::ACCEPTED,
            native_messages::REJECTED,
            native_messages::PROGRESS,
            native_messages::COMPLETED,
            native_messages::FAILED,
            "unknown",
            "",
        ] {
            assert_eq!(native_to_rpc(t), None, "unexpected mapping for {t}");
        }
    }

    #[test]
    fn download_probe_result_omits_missing_validators() {
        let result = DownloadProbeResult {
            final_url: "https://example.com/file".into(),
            bytes: None,
            supports_range: false,
            etag: None,
            last_modified: None,
            handoff_token: None,
        };
        let json = serde_json::to_string(&result).expect("serialize");
        assert!(!json.contains("bytes"), "missing length must be omitted: {json}");
        assert!(!json.contains("etag"), "missing validator must be omitted: {json}");
        assert!(json.contains("\"supports_range\":false"));
    }

    #[test]
    fn egress_health_defaults_throughput_for_old_peers() {
        let old = r#"{"if_index":11,"name":"LAN","ipv4":"192.168.1.2","busy":0,"consec_fail":0,"cooling":false,"cooldown_left_ms":0}"#;
        let e: EgressHealthResult = serde_json::from_str(old).expect("deserialize old peer");
        assert_eq!(e.bytes_per_sec, 0.0, "旧客户端缺字段时按 0 兼容");
    }

    #[test]
    fn download_state_uses_lowercase_wire_format() {
        assert_eq!(
            serde_json::to_string(&DownloadState::Running).expect("serialize"),
            "\"running\""
        );
        let state: DownloadState = serde_json::from_str("\"completed\"").expect("deserialize");
        assert_eq!(state, DownloadState::Completed);
    }
}
