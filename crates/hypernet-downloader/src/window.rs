//! 按主机动态并发窗口（设计 §3.4 第 2 条）。
//!
//! 起步 2~4 并发；连续收到 `206 Partial Content` 且无限流信号时逐步提升；
//! 遇到 429/503/连接重置立即回退并进入冷却。每卡 8、全局 32 是硬上限，
//! 由调用方在构造时传入有效上限，本模块不硬编码网络拓扑。
//!
//! 时间用逻辑 tick 而非 `Instant`，使退避与恢复可完全单测；接入运行时时
//! 由调度器按固定间隔推进 tick。
//!
//! [`DownloadGate`] 是把窗口接入下载器的准入闸门：固定 worker 池作为硬上限，
//! 每次 Range 请求前 `admit()`、完成后 `release()` 并回报流信号。这样窗口
//! current 是**动态软上限**，worker 池只是永不超出的硬边界。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::http::HttpError;

/// 连续成功多少次提升一级。
///
/// 4 次对短任务太慢：24 块的任务总共只有 24 次成功机会，窗口从 3 爬到 8
/// 需要 20 次，整个下载过程并发都上不去，表现为「峰值高但平均低」。
/// 2 次让窗口在十几块内即可爬到硬上限。
const PROMOTE_AFTER: u32 = 2;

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

/// 从 curl 错误推断流信号：429 / 503 / 403 视为限流，立即回退并冷却；
/// 其余失败只打断提升证据，不缩窗口（避免把偶发网络抖动误判为服务端限流）。
pub fn flow_signal_from_error(err: &HttpError) -> FlowSignal {
    match err {
        HttpError::CurlFailed { stderr, .. } => {
            let s = stderr.to_ascii_lowercase();
            if s.contains("429") || s.contains("503") || s.contains("403") {
                FlowSignal::Throttled
            } else {
                FlowSignal::Failed
            }
        }
        _ => FlowSignal::Failed,
    }
}

/// 下载器准入闸门：把单个 [`HostWindow`] 的 current 作为在飞请求软上限。
///
/// worker 池按硬上限创建，但只有在 `admit()` 成功时才真正发起 Range 请求。
/// 冷却期间 available()=0，所有 worker 阻塞等待；ticker 线程按固定间隔推进
/// 逻辑 tick 并唤醒等待者，冷却到期后自动恢复。
pub struct DownloadGate {
    inner: Mutex<GateState>,
    wake: Condvar,
}

struct GateState {
    window: HostWindow,
    in_flight: usize,
}

impl DownloadGate {
    pub fn new(host: impl Into<String>, hard_cap: usize, initial: usize) -> Self {
        Self {
            inner: Mutex::new(GateState {
                window: HostWindow::new(host, hard_cap, initial),
                in_flight: 0,
            }),
            wake: Condvar::new(),
        }
    }

    /// 等待并获得一个在飞配额；取消时返回 false。
    /// 超时唤醒是为了周期性检查 cancel，不影响窗口语义。
    pub fn admit(&self, cancel: &AtomicBool) -> bool {
        let mut state = self.inner.lock().expect("gate lock");
        loop {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            if state.in_flight < state.window.available() {
                state.in_flight += 1;
                return true;
            }
            let (guard, _) = self
                .wake
                .wait_timeout(state, Duration::from_millis(50))
                .expect("gate condvar");
            state = guard;
        }
    }

    pub fn release(&self) {
        {
            let mut state = self.inner.lock().expect("gate lock");
            state.in_flight = state.in_flight.saturating_sub(1);
        }
        self.wake.notify_all();
    }

    pub fn signal(&self, signal: FlowSignal, cooldown_ticks: u64) {
        {
            let mut state = self.inner.lock().expect("gate lock");
            state.window.on_signal(signal, cooldown_ticks);
        }
        self.wake.notify_all();
    }

    pub fn tick(&self) {
        {
            let mut state = self.inner.lock().expect("gate lock");
            state.window.tick();
        }
        self.wake.notify_all();
    }

    pub fn snapshot(&self) -> (usize, usize, bool) {
        let state = self.inner.lock().expect("gate lock");
        (
            state.window.current(),
            state.in_flight,
            state.window.is_cooling(),
        )
    }
}

/// v4.66：每出口独立的并发闸门集合。
///
/// 与 `DownloadGate`（按目标主机）互补：同一出口可能被多个下载任务、多个
/// 主机共用，必须单独限制在飞请求数，避免弱链路被过度并发拖垮。每个出口
/// 一个 `HostWindow`，冷却/提升语义复用既有窗口逻辑。
pub struct EgressGateSet {
    gates: Vec<Arc<DownloadGate>>,
}

impl EgressGateSet {
    /// 为 n 个出口各建一个窗口，硬上限与初始并发均由调用方给出。
    pub fn new(n: usize, hard_cap: usize, initial: usize) -> Self {
        let cap = hard_cap.max(1);
        Self {
            gates: (0..n.max(1))
                .map(|i| Arc::new(DownloadGate::new(format!("egress-{i}"), cap, initial.min(cap))))
                .collect(),
        }
    }

    /// 为该出口申请一个在飞配额；出口索引越界时保守拒绝。
    pub fn admit(&self, slot: usize, cancel: &AtomicBool) -> bool {
        match self.gates.get(slot) {
            Some(g) => g.admit(cancel),
            None => false,
        }
    }

    pub fn release(&self, slot: usize) {
        if let Some(g) = self.gates.get(slot) {
            g.release();
        }
    }

    pub fn signal(&self, slot: usize, sig: FlowSignal, cooldown_ticks: u64) {
        if let Some(g) = self.gates.get(slot) {
            g.signal(sig, cooldown_ticks);
        }
    }

    /// 推进所有出口窗口的 tick（冷却恢复 / 并发提升）。
    pub fn tick_all(&self) {
        for g in &self.gates {
            g.tick();
        }
    }

    /// 每出口的 (当前窗口, 在飞数, 是否冷却) 快照，供诊断/UI 使用。
    pub fn snapshots(&self) -> Vec<(usize, usize, bool)> {
        self.gates.iter().map(|g| g.snapshot()).collect()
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
    fn egress_gates_limit_each_egress_independently() {
        // v4.66：每出口硬上限 2，两个出口可各拿到 2 个配额，互不挤占。
        let gates = EgressGateSet::new(2, 2, 2);
        let cancel = AtomicBool::new(false);
        assert!(gates.admit(0, &cancel));
        assert!(gates.admit(0, &cancel));
        assert!(gates.admit(1, &cancel));
        assert!(gates.admit(1, &cancel));
        let snapshots = gates.snapshots();
        assert_eq!(snapshots[0].1, 2);
        assert_eq!(snapshots[1].1, 2);
        gates.release(0);
        assert_eq!(gates.snapshots()[0].1, 1);
        assert_eq!(gates.snapshots()[1].1, 2, "释放出口 0 不应影响出口 1");
    }

    #[test]
    fn egress_gates_signal_only_affects_target_egress() {
        let gates = EgressGateSet::new(2, 4, 4);
        gates.signal(0, FlowSignal::Throttled, 6);
        assert!(gates.snapshots()[0].2, "被限流的出口应进入冷却");
        assert!(!gates.snapshots()[1].2, "另一出口不应受牵连");
        for _ in 0..6 {
            gates.tick_all();
        }
        assert!(!gates.snapshots()[0].2, "冷却到期后应恢复");
    }

    #[test]
    fn egress_gates_out_of_range_is_safe() {
        let gates = EgressGateSet::new(1, 2, 2);
        let cancel = AtomicBool::new(false);
        assert!(!gates.admit(5, &cancel));
        gates.release(5);
        gates.signal(5, FlowSignal::Throttled, 1);
    }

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
    fn gate_blocks_during_cooldown_and_recovers_on_tick() {
        use std::sync::Arc;
        let gate = Arc::new(DownloadGate::new("example.com", 8, 4));
        let cancel = Arc::new(AtomicBool::new(false));

        assert!(gate.admit(&cancel));
        assert!(gate.admit(&cancel));
        assert_eq!(gate.snapshot(), (4, 2, false));

        // 限流：回退到 2 并冷却，已发出的两个请求仍可正常释放。
        gate.signal(FlowSignal::Throttled, 3);
        assert_eq!(gate.snapshot(), (2, 2, true));

        // 在独立线程尝试准入：冷却期间必须阻塞（用 cancel 终止以便断言）。
        let g = Arc::clone(&gate);
        let c = Arc::clone(&cancel);
        let probe = std::thread::spawn(move || g.admit(&c));
        std::thread::sleep(Duration::from_millis(120));
        assert!(!probe.is_finished(), "冷却期间不得准入新请求");
        cancel.store(true, Ordering::Release);
        assert!(!probe.join().expect("probe thread"), "cancel 应终止等待");
        cancel.store(false, Ordering::Release);

        gate.release();
        gate.release();
        for _ in 0..3 {
            gate.tick();
        }
        assert_eq!(gate.snapshot(), (2, 0, false));
        assert!(gate.admit(&cancel), "冷却结束后恢复准入");
    }

    #[test]
    fn gate_respects_cancel_without_holding_slot() {
        use std::sync::Arc;
        let gate = DownloadGate::new("example.com", 2, 1);
        let cancel = Arc::new(AtomicBool::new(false));
        assert!(gate.admit(&cancel));
        cancel.store(true, Ordering::Release);
        assert!(!gate.admit(&cancel));
        assert_eq!(gate.snapshot(), (1, 1, false));
    }

    #[test]
    fn throttling_signals_detected_from_curl_stderr() {
        assert_eq!(
            flow_signal_from_error(&HttpError::CurlFailed {
                code: 22,
                stderr: "curl: (22) The requested URL returned error: 429".into(),
            }),
            FlowSignal::Throttled
        );
        assert_eq!(
            flow_signal_from_error(&HttpError::CurlFailed {
                code: 22,
                stderr: "curl: (22) HTTP 503 service unavailable".into(),
            }),
            FlowSignal::Throttled
        );
        assert_eq!(
            flow_signal_from_error(&HttpError::CurlFailed {
                code: 28,
                stderr: "curl: (28) Operation timed out".into(),
            }),
            FlowSignal::Failed
        );
    }

    #[test]
    fn zero_initial_is_clamped_to_one() {
        let window = HostWindow::new("example.com", 0, 0);
        assert_eq!(window.current(), 1);
        assert_eq!(window.hard_cap(), 1);
    }
}
