//! HyperNet E3 原型：Multipath Tunnel（骨架）。
//!
//! 定位：**独立原型**，不加入主 workspace，不进入正式产品构建。
//! 目标：验证「Windows 多出口 UDP socket 绑定 + Linux VPS 远端重组」的
//! 可行性，接口稳定后再决定是否产品化。
//!
//! 分层（自下而上）：
//! 1. [`frame`]   —— 线格式类型（PathId / StreamId / SeqNo / 帧种类）；
//! 2. [`traits`]  —— 路径传输、调度、重组、会话、编解码 trait；
//! 3. client/server —— 待实现的端点（本骨架只给出模块边界）。
//!
//! 关键设计约束（来自 RFC 10069 与架构评估）：
//! - 一条逻辑连接可同时使用多条路径，每条路径有独立包号空间与拥塞状态；
//! - 调度策略不由标准规定，由 [`traits::PathScheduler`] 承担；
//! - 零流量不等于零容量，调度不得把无样本路径判死（与 v4.67 口径一致）；
//! - 第一版不做 FEC / 预测调度，先做可靠发送、确认、重组、故障迁移。

pub mod codec;
pub mod e2e;
pub mod frame;
pub mod quic;
pub mod quic_e2e;
pub mod reassembly;
pub mod scheduler;
pub mod traits;
pub mod transport;

/// 客户端侧（Windows）：负责按物理网卡建立多条 UDP 路径。
pub mod client {
    //! 原型阶段仅保留模块边界，不提供实现。
    //! 计划接口：`MptClient::connect(server_addr) -> impl MptSession`，
    //! 内部用 `hypernet_proxy::EgressPool::udp_socket` 绑定每块网卡。
}

/// 服务端侧（Linux VPS）：负责路径验证、按序重组、统一出口。
pub mod server {
    //! 原型阶段仅保留模块边界，不提供实现。
    //! 计划接口：`MptServer::listen(addr)`，每会话一个 `Reassembler`，
    //! 重组后向目标服务器建立普通 TCP/UDP 连接。
}

/// 当前原型版本标识。
pub const PROTOCOL_VERSION: u8 = 0x01;
