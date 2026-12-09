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
    /// 当前版本（P0 收口）：IPv4 聚合 + TUN 入口 + UDP 转发均已实测；
    /// 下载接管与 ICMP 聚合尚未实现。
    pub fn p0_baseline() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            ipv4_aggregation: true,
            ipv6_aggregation: false,
            udp: true,
            icmp: false,
            download_takeover: false,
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
