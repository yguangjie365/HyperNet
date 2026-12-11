//! E3 原型：核心接口契约（trait 骨架）。
//!
//! 目标：把「传输」「调度」「重组」「会话」解耦，后续可分别替换为
//! MPTCP 或 Multipath QUIC 实现，而不改动上层调用方。

use anyhow::Result;

use crate::frame::{AckPayload, DataPayload, FrameHeader, MptFrame, PathId, PathState, SeqNo, StreamId};

/// 一条物理路径的抽象（Windows 侧通常是一个绑定了特定网卡源 IP 的 UDP socket）。
///
/// 实现者负责：绑定源 IP / `IP_UNICAST_IF`、发送与接收原始帧、测量该路径 RTT。
pub trait PathTransport: Send + Sync {
    /// 该路径的标识。
    fn id(&self) -> PathId;

    /// 当前路径质量状态。
    fn state(&self) -> PathState;

    /// 在该路径上发送一帧。实现者需处理分包与发送缓冲。
    fn send(&self, frame: &MptFrame) -> Result<()>;

    /// 从该路径读取下一帧；非阻塞语义由实现者决定。
    fn recv(&self) -> Result<Option<MptFrame>>;

    /// 关闭该路径并释放底层 socket。
    fn close(&self) -> Result<()>;
}

/// 路径选择策略。标准不规定此算法，由实现者决定。
///
/// 三种基础策略对应《架构升级建议》§4.4：
/// - MinimumRtt：游戏/实时语音/交互；
/// - WeightedStriping：大文件、持续大流量；
/// - AdaptiveHybrid：多数普通应用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulePolicy {
    MinimumRtt,
    WeightedStriping,
    AdaptiveHybrid,
}

/// 调度器：把逻辑流的数据片分配到具体路径。
pub trait PathScheduler: Send + Sync {
    /// 为指定流与序号选择一条路径；无可用路径返回 None。
    fn pick_path(&self, stream: StreamId, seq: SeqNo, bytes: usize) -> Option<PathId>;

    /// 上报某路径上某片的发送结果，供调度器更新容量/拥塞状态。
    fn report(&self, path: PathId, stream: StreamId, seq: SeqNo, acked: bool, rtt_ms: f64);

    /// 当前策略。
    fn policy(&self) -> SchedulePolicy;
}

/// 重组器：远端按流重组乱序/重复的数据片，幂等交付。
pub trait Reassembler: Send + Sync {
    /// 提交一个数据片；返回本次是否有新的连续字节可交付。
    fn push(&mut self, stream: StreamId, seq: SeqNo, payload: &DataPayload) -> Result<bool>;

    /// 取出已连续可交付的数据（两次调用之间不重复）。
    fn take_ready(&mut self, stream: StreamId) -> Option<Vec<u8>>;

    /// 记录确认（累计确认语义）。
    fn ack(&mut self, stream: StreamId, highest: SeqNo) -> Result<()>;

    /// 返回该流尚未确认的最小序号，用于重传。
    fn oldest_unacked(&self, stream: StreamId) -> Option<SeqNo>;
}

/// 隧道会话：上层应用看到的「一条逻辑连接」。
pub trait MptSession: Send + Sync {
    /// 会话标识。
    fn id(&self) -> u64;

    /// 打开一条逻辑流（对应一条用户态连接）。
    fn open_stream(&self) -> Result<StreamId>;

    /// 写入逻辑流数据；实际分片与路径分配由调度器决定。
    fn write(&self, stream: StreamId, data: &[u8]) -> Result<()>;

    /// 读取已重组完成的逻辑流数据。
    fn read(&self, stream: StreamId) -> Result<Vec<u8>>;

    /// 新增一条路径（客户端新建绑定另一网卡的 socket）。
    fn add_path(&self, hint: &str) -> Result<PathId>;

    /// 关闭一条路径；未确认数据由调度器决定是否经其它路径重发。
    fn abandon_path(&self, path: PathId) -> Result<()>;

    /// 正常关闭会话。
    fn close(&self) -> Result<()>;
}

/// 帧编解码：第一版可用任意二进制格式，接口保持稳定。
pub trait FrameCodec: Send + Sync {
    fn encode(&self, frame: &MptFrame) -> Result<Vec<u8>>;
    fn decode(&self, bytes: &[u8]) -> Result<MptFrame>;
}

/// 仅用于 trait 对象能编译的占位实现引用（骨架阶段无真实逻辑）。
pub fn frame_header(session: u64, path: PathId, kind: crate::frame::FrameKind) -> FrameHeader {
    FrameHeader { session, path, kind }
}

pub fn ack_payload(stream: StreamId, highest: SeqNo) -> AckPayload {
    AckPayload { stream, highest_acked: highest }
}
