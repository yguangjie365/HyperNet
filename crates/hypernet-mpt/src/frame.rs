//! E3 原型：多路径隧道线格式类型（仅骨架，不含编解码实现）。
//!
//! 参考 RFC 10069（Multipath QUIC, 2026-11）：路径由显式 `PathId` 标识，
//! 每条路径有独立的包号空间与 RTT/丢包状态；标准本身不规定流量调度策略。
//! 本原型只定义类型与接口，不实现 QUIC 传输、加密或拥塞控制。

use serde::{Deserialize, Serialize};

/// 路径标识。0 为初始路径，单调递增且不复用（RFC 10069 §3）。
pub type PathId = u32;

/// 逻辑流标识：对应用户态一条 TCP 语义连接。
pub type StreamId = u64;

/// 数据序号：用于远端按序重组、去重与重传。
pub type SeqNo = u64;

/// 会话标识：客户端与服务端约定的隧道会话（握手阶段分配）。
pub type SessionId = u64;

/// 帧类型。第一版只保留可靠数据、确认、路径管理三类，不做 FEC。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameKind {
    /// 逻辑流数据分片，携带 (stream, seq, payload)。
    StreamData,
    /// 累计确认：确认到 `seq` 为止（按流）。
    Ack,
    /// 请求建立新路径（携带客户端指定的 PathId）。
    PathNew,
    /// 路径可用性状态：Available / Backup。
    PathStatus,
    /// 请求关闭路径。
    PathAbandon,
    /// 保活 / RTT 探测。
    Ping,
}

/// 帧头（所有帧共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameHeader {
    pub session: SessionId,
    pub path: PathId,
    pub kind: FrameKind,
}

/// 数据帧载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataPayload {
    pub stream: StreamId,
    pub seq: SeqNo,
    /// 是否为该流的最后一片。
    pub fin: bool,
    pub data: Vec<u8>,
}

/// 确认帧载荷（累计确认 + 位图可选，位图留给后续）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckPayload {
    pub stream: StreamId,
    pub highest_acked: SeqNo,
}

/// 一条隧道帧的完整表示（骨架）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MptFrame {
    Data {
        header: FrameHeader,
        payload: DataPayload,
    },
    Ack {
        header: FrameHeader,
        payload: AckPayload,
    },
    PathNew {
        header: FrameHeader,
        /// 该路径的对端地址（客户端侧为本地出口描述，服务端侧为观察到的源地址）。
        hint: String,
    },
    PathStatus {
        header: FrameHeader,
        available: bool,
        backup: bool,
    },
    PathAbandon {
        header: FrameHeader,
        /// 错误码，0 表示正常关闭。
        code: u32,
    },
    Ping {
        header: FrameHeader,
        /// 发送端时间戳（毫秒），用于 RTT 估算。
        sent_ms: u64,
    },
}

impl MptFrame {
    /// 取出该帧所属路径。
    pub fn path(&self) -> PathId {
        match self {
            MptFrame::Data { header, .. }
            | MptFrame::Ack { header, .. }
            | MptFrame::PathNew { header, .. }
            | MptFrame::PathStatus { header, .. }
            | MptFrame::PathAbandon { header, .. }
            | MptFrame::Ping { header, .. } => header.path,
        }
    }
}

/// 路径状态（每条路径独立维护）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PathState {
    pub id: PathId,
    /// 是否已通过路径验证。
    pub validated: bool,
    /// 是否为备份路径（不承载主要数据）。
    pub backup: bool,
    /// 独立 RTT 估计（毫秒）。
    pub rtt_ms: f64,
    /// 独立丢率估计（0.0~1.0）。
    pub loss_rate: f64,
    /// 最近一次活动时间（毫秒时间戳）。
    pub last_active_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_exposes_its_path() {
        let f = MptFrame::Ping {
            header: FrameHeader { session: 1, path: 3, kind: FrameKind::Ping },
            sent_ms: 42,
        };
        assert_eq!(f.path(), 3);
    }
}
