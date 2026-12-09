//! 共享状态与生命周期标志。

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

pub struct CoreState {
    pub started_at: Instant,
    /// 数据面（tun2socks + TUN 网络配置）生命周期管理器。
    pub tunnel: crate::tunnel::TunnelManager,
    /// "service"（由 SCM 启动）或 "console"（前台调试）
    pub mode: &'static str,
    pub sessions: AtomicUsize,
    pub requests: AtomicU64,
    /// 置位后，accept 循环退出、会话线程读完当前请求即关闭
    pub shutdown: AtomicBool,
}

impl CoreState {
    pub fn new(mode: &'static str) -> Self {
        Self {
            started_at: Instant::now(),
            tunnel: crate::tunnel::TunnelManager::new(),
            mode,
            sessions: AtomicUsize::new(0),
            requests: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn begin_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        // 顺带停掉 P1 出口健康探测线程（后台循环，不随会话结束）
        self.tunnel.stop_prober();
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }
}
