//! 按主机动态并发窗口（设计 §3.4 第 2 条）。
//!
//! 起步 2~4 并发；连续收到 `206 Partial Content` 且无限流信号时逐步提升；
//! 遇到 429/503/连接重置立即回退并进入冷却。每卡 8、全局 32 是硬上限，
//! 由调用方在构造时传入有效上限，本模块不硬编码网络拓扑。
//!
//! 时间用逻辑 tick 而非 `Instant`，使退避与恢复可完全单测；接入运行时时
//! 由调度器按固定间隔推进 tick。

use std::collections::HashMap;

/// 连续成功多少次提升一级。
const PROMOTE_AFTER: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowSignal {
    /// 收到 206 Partial Content：可积累提升证据。
    PartialContent,
    /// 429 / 503 / 连接重置：限流信号，立即回退并冷却。
    Throttled,
    /// 其它失败：不清空窗口，只打断连续成功计数。
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostWindow {
    host: String,
    initial: usize,
    current: usize,
    hard_cap: usize,
    consecutive_success: u32,
    tick: u64,
    cooldown_until_tick: u64,
}

impl HostWindow {
    /// `initial` 会被 clamp 到 [1, hard_cap]，避免调用方误传 0 造成死锁。
    pub fn new(host: impl Into<String>, hard_cap: usize, initial: usize) -> Self {
        let hard_cap = hard_cap.max(1);
        Self {
            host: host.into(),
            initial: initial.clamp(1, hard_cap),
            current: initial.clamp(1, hard_cap),
            hard_cap,
            consecutive_success: 0,
            tick: 0,
            cooldown_until_tick: 0,
        }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn current(&self) -> usize {
        self.current
    }

    pub fn hard_cap(&self) -> usize {
        self.hard_cap
    }

    pub fn is_cooling(&self) -> bool {
        self.tick < self.cooldown_until_tick
    }

    /// 冷却期间可用并发为 0（设计 §3.4：冷却期间不重试同一主机）。
    pub fn available(&self) -> usize {
        if self.is_cooling() {
            0
        } else {
            self.current
        }
    }

    pub fn on_signal(&mut self, signal: FlowSignal, cooldown_ticks: u64) {
        match signal {
            FlowSignal::PartialContent => {
                if self.is_cooling() {
                    return;
                }
                self.consecutive_success += 1;
                if self.consecutive_success >= PROMOTE_AFTER && self.current < self.hard_cap {
                    self.current += 1;
                    self.consecutive_success = 0;
                }
            }
            FlowSignal::Throttled => {
                self.current = (self.initial / 2).max(1);
                self.consecutive_success = 0;
                self.cooldown_until_tick = self.tick.saturating_add(cooldown_ticks);
            }
            FlowSignal::Failed => {
                // 失败不等于限流：不缩窗口，避免误伤好主机；但打断提升证据。
                self.consecutive_success = 0;
            }
        }
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.saturating_add(1);
    }
}

/// 多主机窗口表。骨架阶段提供查询与信号入口，工作窃取队列在接入下载器时补齐。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HostWindowTable {
    windows: HashMap<String, HostWindow>,
}

impl HostWindowTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// 首次见到主机时按 `initial` 起步；已存在则保留当前状态。
    pub fn entry(&mut self, host: &str, hard_cap: usize, initial: usize) -> &mut HostWindow {
        self.windows
            .entry(host.to_owned())
            .or_insert_with(|| HostWindow::new(host, hard_cap, initial))
    }

    pub fn get(&self, host: &str) -> Option<&HostWindow> {
        self.windows.get(host)
    }

    pub fn promote_tick(&mut self) {
        for window in self.windows.values_mut() {
            window.tick();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_starts_within_design_range() {
        let window = HostWindow::new("example.com", 8, 3);
        assert_eq!(window.current(), 3);
        assert_eq!(window.available(), 3);
        assert!(!window.is_cooling());
    }

    #[test]
    fn consecutive_partial_content_promotes_one_step() {
        let mut window = HostWindow::new("example.com", 8, 2);
        for _ in 0..(PROMOTE_AFTER - 1) {
            window.on_signal(FlowSignal::PartialContent, 0);
        }
        assert_eq!(window.current(), 2);
        window.on_signal(FlowSignal::PartialContent, 0);
        assert_eq!(window.current(), 3);
    }

    #[test]
    fn promotion_never_exceeds_hard_cap() {
        let mut window = HostWindow::new("example.com", 4, 3);
        for _ in 0..100 {
            window.on_signal(FlowSignal::PartialContent, 0);
        }
        assert_eq!(window.current(), 4);
    }

    #[test]
    fn throttling_rolls_back_and_cools_down() {
        let mut window = HostWindow::new("example.com", 8, 4);
        window.on_signal(FlowSignal::PartialContent, 0);
        window.on_signal(FlowSignal::Throttled, 3);

        assert_eq!(window.current(), 2); // initial / 2
        assert_eq!(window.available(), 0);
        assert!(window.is_cooling());

        // 冷却期间的 206 不累积提升证据。
        window.on_signal(FlowSignal::PartialContent, 0);
        assert_eq!(window.current(), 2);

        window.tick();
        window.tick();
        assert_eq!(window.available(), 0);
        window.tick();
        assert_eq!(window.available(), 2);
    }

    #[test]
    fn generic_failure_does_not_shrink_window() {
        let mut window = HostWindow::new("example.com", 8, 4);
        for _ in 0..(PROMOTE_AFTER - 1) {
            window.on_signal(FlowSignal::PartialContent, 0);
        }
        window.on_signal(FlowSignal::Failed, 0);
        assert_eq!(window.current(), 4, "failed must not be treated as throttling");
        window.on_signal(FlowSignal::PartialContent, 0);
        assert_eq!(window.current(), 4, "success streak must restart after failure");
    }

    #[test]
    fn table_keeps_per_host_state() {
        let mut table = HostWindowTable::new();
        table.entry("a.com", 8, 2).on_signal(FlowSignal::PartialContent, 0);
        table.entry("b.com", 8, 4);
        table.promote_tick();
        assert_eq!(table.get("a.com").expect("a").current(), 2);
        assert_eq!(table.get("b.com").expect("b").current(), 4);
        assert!(table.get("missing.com").is_none());
    }

    #[test]
    fn zero_initial_is_clamped_to_one() {
        let window = HostWindow::new("example.com", 0, 0);
        assert_eq!(window.current(), 1);
        assert_eq!(window.hard_cap(), 1);
    }
}
