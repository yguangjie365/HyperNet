//! Range 分块下载引擎骨架（P2 第一步）。
//!
//! 本 crate 只包含可单测的纯决策逻辑：
//! - [`chunks`]：按 Content-Length 与并发上限计算 Range 块方案；
//! - [`window`]：按主机动态并发窗口与限流冷却；
//! - [`integrity`]：续传校验器绑定与一致性判定。
//!
//! 明确不在本步实现：HTTP Range 请求、磁盘预分配/按偏移写入、工作窃取
//! 队列、尾块竞速、与 Core 调度器的连接。它们是下一步的接入工作，
//! 不会影响已实机验证的调度器与隧道生命周期。

pub mod chunks;
pub mod engine;
pub mod http;
pub mod integrity;
pub mod policy;
pub mod scheduler;
pub mod window;
