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

/// JSONL 单帧最大字节数（1 MiB）。
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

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
    /// 当前版本（P0）：仅 IPv4 聚合，无下载接管、无 UDP/ICMP 聚合。
    pub fn p0_baseline() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            ipv4_aggregation: true,
            ipv6_aggregation: false,
            udp: false,
            icmp: false,
            download_takeover: false,
            proxy_entry: false,
            tun_entry: false,
        }
    }
}

/// 请求-ID 追踪用前缀（探针阶段独立使用，不与 RPC 混淆）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestId(pub String);
