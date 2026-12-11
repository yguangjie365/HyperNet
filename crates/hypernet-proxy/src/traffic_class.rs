//! 业务流量分类与选路策略（v4.67）。
//!
//! 来自《架构升级建议整理与评估》§3.8：并非所有流量都追求最大吞吐。
//! 这里提供纯决策函数，把「业务类型 + 链路质量」映射到出口选择策略。
//!
//! 当前接入状态：本模块定义策略真源与单测；实际流量分类（PID/端口/进程规则）
//! 的自动识别属于后续接线工作，调用方可以先用显式分类。

/// 业务类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrafficClass {
    /// 交互：网页、SSH —— 最低延迟优先。
    Interactive,
    /// 实时：游戏、语音、视频会议 —— 低延迟 + 出口粘性。
    RealTime,
    /// 批量：下载、网盘同步 —— 最大吞吐，多出口加权。
    BulkTransfer,
    /// 后台：更新、遥测 —— 空闲链路，不影响其它业务。
    Background,
}

/// 出口选择策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickStrategy {
    /// 选 RTT 最低的出口（含置信度门槛）。
    MinRtt,
    /// 按容量加权分配（v4.66 pick_weighted_slot）。
    Weighted,
    /// 保持当前出口，不主动切换（粘性）。
    Sticky,
    /// 选当前负载最低的出口。
    LeastLoaded,
}

impl TrafficClass {
    /// 该业务的默认选路策略。
    pub fn default_strategy(self) -> PickStrategy {
        match self {
            TrafficClass::Interactive => PickStrategy::MinRtt,
            TrafficClass::RealTime => PickStrategy::Sticky,
            TrafficClass::BulkTransfer => PickStrategy::Weighted,
            TrafficClass::Background => PickStrategy::LeastLoaded,
        }
    }
}

/// 链路质量概要（只取决策需要的字段，解耦具体采集实现）。
#[derive(Debug, Clone, Copy)]
pub struct QualityView {
    pub rtt_ms: f64,
    pub loss_rate: f64,
    /// 样本置信度：低于门槛的质量数据不可信，不据此切换。
    pub confidence: f64,
    pub busy: usize,
}

/// 按策略从候选出口中选型；`current` 为当前粘性出口（无则 None）。
///
/// 返回选中的出口在 `candidates` 中的下标；候选为空返回 None。
pub fn pick_by_strategy(
    strategy: PickStrategy,
    candidates: &[usize],
    quality: impl Fn(usize) -> Option<QualityView>,
    current: Option<usize>,
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    match strategy {
        PickStrategy::Sticky => current
            .filter(|c| candidates.contains(c))
            .or_else(|| candidates.first().copied()),
        PickStrategy::MinRtt => {
            // 只在置信度足够的样本里挑 RTT 最低者；否则退回第一个候选。
            candidates
                .iter()
                .filter_map(|&i| quality(i).filter(|q| q.confidence >= 0.3).map(|q| (i, q.rtt_ms)))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(i, _)| i)
                .or_else(|| candidates.first().copied())
        }
        PickStrategy::LeastLoaded => candidates
            .iter()
            .filter_map(|&i| quality(i).map(|q| (i, q.busy)))
            .min_by_key(|(_, busy)| *busy)
            .map(|(i, _)| i)
            .or_else(|| candidates.first().copied()),
        PickStrategy::Weighted => {
            // 批量下载的加权分配由 downloader 的 pick_weighted_slot 负责；
            // 这里返回首个候选表示该策略不在此层做单点决策。
            candidates.first().copied()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_defaults_match_intent() {
        assert_eq!(TrafficClass::Interactive.default_strategy(), PickStrategy::MinRtt);
        assert_eq!(TrafficClass::RealTime.default_strategy(), PickStrategy::Sticky);
        assert_eq!(TrafficClass::BulkTransfer.default_strategy(), PickStrategy::Weighted);
        assert_eq!(TrafficClass::Background.default_strategy(), PickStrategy::LeastLoaded);
    }

    #[test]
    fn sticky_keeps_current_until_unavailable() {
        let q = |_| Some(QualityView { rtt_ms: 10.0, loss_rate: 0.0, confidence: 1.0, busy: 0 });
        assert_eq!(pick_by_strategy(PickStrategy::Sticky, &[0, 1], q, Some(1)), Some(1));
        assert_eq!(pick_by_strategy(PickStrategy::Sticky, &[0, 1], q, Some(9)), Some(0));
    }

    #[test]
    fn min_rtt_uses_only_confident_samples() {
        let q = |i: usize| {
            Some(QualityView {
                rtt_ms: if i == 0 { 5.0 } else { 50.0 },
                loss_rate: 0.0,
                confidence: if i == 0 { 0.1 } else { 0.9 }, // 出口0低置信度，不能据其低 RTT 选中
                busy: 0,
            })
        };
        assert_eq!(pick_by_strategy(PickStrategy::MinRtt, &[0, 1], q, None), Some(1));
    }

    #[test]
    fn least_loaded_picks_smallest_busy() {
        let q = |i: usize| {
            Some(QualityView { rtt_ms: 10.0, loss_rate: 0.0, confidence: 1.0, busy: if i == 0 { 8 } else { 2 } })
        };
        assert_eq!(pick_by_strategy(PickStrategy::LeastLoaded, &[0, 1], q, None), Some(1));
    }

    #[test]
    fn empty_candidates_return_none() {
        let q = |_| None;
        assert_eq!(pick_by_strategy(PickStrategy::MinRtt, &[], q, None), None);
    }
}
