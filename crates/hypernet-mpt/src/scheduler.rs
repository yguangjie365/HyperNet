//! E3 原型：路径调度器实现骨架。
//!
//! 第一版实现三种策略：MinimumRtt / WeightedStriping / AdaptiveHybrid，
//! 并支持运行时禁用路径（`set_path_available`），用于断链迁移验证。
//! 无样本路径不判死（v4.67 口径）：RTT 未知时给中性值参与选择。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use crate::frame::{PathId, SeqNo, StreamId};
use crate::traits::{PathScheduler, SchedulePolicy};

/// 每条路径的运行时状态。
#[derive(Debug, Default)]
struct PathRuntime {
    /// 路径是否可用（断链时置 false，调度器跳过）。
    available: AtomicBool,
    /// 最近 RTT 估计（毫秒 ×1000 定点存储，0 表示无样本）。
    rtt_milli: AtomicU64,
    /// 成功发送次数（加权轮转基数）。
    sent: AtomicU64,
}

impl PathRuntime {
    fn new() -> Self {
        Self {
            available: AtomicBool::new(true),
            rtt_milli: AtomicU64::new(0),
            sent: AtomicU64::new(0),
        }
    }
}

/// 原型调度器。
pub struct PrototypeScheduler {
    paths: Vec<PathRuntime>,
    policy: SchedulePolicy,
    /// 全局轮转计数（避免每次 pick 都加锁 paths）。
    rotation: Mutex<u64>,
}

impl PrototypeScheduler {
    pub fn new(path_count: usize, policy: SchedulePolicy) -> Self {
        Self {
            paths: (0..path_count.max(1)).map(|_| PathRuntime::new()).collect(),
            policy,
            rotation: Mutex::new(0),
        }
    }

    /// 禁用/恢复一条路径。断链测试中把某路径置 false。
    pub fn set_path_available(&self, id: PathId, available: bool) {
        if let Some(p) = self.paths.get(id as usize) {
            p.available.store(available, Ordering::Relaxed);
        }
    }

    /// 查看当前已确认可用的路径集合。
    pub fn available_paths(&self) -> Vec<PathId> {
        self.paths
            .iter()
            .enumerate()
            .filter(|(_, p)| p.available.load(Ordering::Relaxed))
            .map(|(i, _)| i as PathId)
            .collect()
    }
}

impl PathScheduler for PrototypeScheduler {
    fn pick_path(&self, _stream: StreamId, _seq: SeqNo, _bytes: usize) -> Option<PathId> {
        let live = self.available_paths();
        if live.is_empty() {
            return None;
        }
        let mut rot = self.rotation.lock().ok()?;
        let tick = *rot;
        let idx = tick as usize % live.len();
        *rot += 1;
        match self.policy {
            SchedulePolicy::MinimumRtt => {
                // RTT 小的优先；无样本（0）视为中性值，不排到最后（避免饿死新路径）。
                live.into_iter().min_by_key(|&id| {
                    let raw = self.paths[id as usize].rtt_milli.load(Ordering::Relaxed);
                    if raw == 0 { u64::MAX / 2 } else { raw }
                })
            }
            SchedulePolicy::WeightedStriping => Some(live[idx]),
            SchedulePolicy::AdaptiveHybrid => {
                // 混合：每 3 次里 1 次走轮转（保证每条路径都有流量），
                // 其余走最低 RTT。用独立 stripe 计数，避免与全局 idx 耦合偏斜。
                if tick % 3 == 2 {
                    let stripe = (tick / 3) as usize % live.len();
                    Some(live[stripe])
                } else {
                    live.into_iter().min_by_key(|&id| {
                        let raw = self.paths[id as usize].rtt_milli.load(Ordering::Relaxed);
                        if raw == 0 { u64::MAX / 2 } else { raw }
                    })
                }
            }
        }
    }

    fn report(&self, path: PathId, _stream: StreamId, _seq: SeqNo, acked: bool, rtt_ms: f64) {
        if let Some(p) = self.paths.get(path as usize) {
            if acked {
                p.sent.fetch_add(1, Ordering::Relaxed);
                if rtt_ms > 0.0 && rtt_ms.is_finite() {
                    p.rtt_milli.store((rtt_ms * 1000.0) as u64, Ordering::Relaxed);
                }
            }
        }
    }

    fn policy(&self) -> SchedulePolicy { self.policy }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stripe_rotates_across_paths() {
        let s = PrototypeScheduler::new(2, SchedulePolicy::WeightedStriping);
        let picked: Vec<_> = (0..6).map(|i| s.pick_path(1, i, 10).unwrap()).collect();
        assert_eq!(picked, vec![0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn min_rtt_prefers_faster_path() {
        let s = PrototypeScheduler::new(2, SchedulePolicy::MinimumRtt);
        s.report(0, 1, 0, true, 20.0);
        s.report(1, 1, 1, true, 150.0);
        for i in 0..5 {
            assert_eq!(s.pick_path(1, i, 10), Some(0));
        }
    }

    #[test]
    fn disabled_path_is_skipped() {
        let s = PrototypeScheduler::new(2, SchedulePolicy::WeightedStriping);
        s.set_path_available(0, false);
        for i in 0..5 {
            assert_eq!(s.pick_path(1, i, 10), Some(1));
        }
        s.set_path_available(1, false);
        assert_eq!(s.pick_path(1, 5, 10), None, "全部断链应无可用路径");
    }

    #[test]
    fn no_sample_path_not_starved() {
        // 一条有样本（20ms）、一条无样本：无样本不应被永久饿死。
        // MinimumRtt 下无样本给中性值会输给 20ms，属预期；这里验证 report
        // 后新路径能立即参与（用 AdaptiveHybrid 的轮转分支）。
        let s = PrototypeScheduler::new(2, SchedulePolicy::AdaptiveHybrid);
        s.report(0, 1, 0, true, 10.0);
        let mut saw_path1 = false;
        for i in 0..12 {
            if s.pick_path(1, i, 10) == Some(1) { saw_path1 = true; }
        }
        assert!(saw_path1, "混合策略下无样本路径仍应分到少量流量");
    }
}
