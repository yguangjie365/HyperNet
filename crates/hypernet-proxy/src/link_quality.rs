//! 链路质量管理器（v4.67 阶段一）。
//!
//! 在已有 `ThroughputMeter`（总吞吐）与 `HealthProber`（可达性）之上，维护每出口
//! 的 RTT / 抖动 / 丢包 / 上下行速率 / health_score / confidence。
//!
//! 设计原则（来自《架构升级建议整理与评估》§3.2）：
//! - 零业务流量 != 零带宽：样本不足必须标记低置信度，不能判成 0 权重；
//! - 单目标失败 != 网卡故障：多目标探测结果独立记录，综合判定；
//! - 质量分只做观测与建议，实际权重仍需滞回与变化上限（v4.67 阶段二）。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 单个出口的滚动采样窗口大小。
const SAMPLE_WINDOW: usize = 32;
/// 超过该时间没有新样本，置信度衰减为 0。
const SAMPLE_TTL: Duration = Duration::from_secs(30);

/// 一次探测/业务观测的原始样本。
#[derive(Debug, Clone, Copy)]
pub struct QualitySample {
    /// 往返时延（毫秒）；探测未拿到时延可为 None。
    pub rtt_ms: Option<f64>,
    /// 本次观测是否成功（探测连通 / 请求未被限流）。
    pub ok: bool,
    /// 上行字节（客户端 → 目标）。
    pub up_bytes: u64,
    /// 下行字节（目标 → 客户端）。
    pub down_bytes: u64,
}

impl QualitySample {
    /// 一次纯探测（只有 RTT 与成败，无流量）。
    pub fn probe(rtt_ms: Option<f64>, ok: bool) -> Self {
        Self { rtt_ms, ok, up_bytes: 0, down_bytes: 0 }
    }
}

/// 单个出口的实时质量快照。
#[derive(Debug, Clone, PartialEq)]
pub struct LinkQuality {
    pub if_index: u32,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub loss_rate: f64,
    pub up_bps: f64,
    pub down_bps: f64,
    /// 0.0（不可用）~ 1.0（理想）。
    pub health_score: f64,
    /// 0.0（无样本/陈旧）~ 1.0（样本充足且新鲜）。
    pub confidence: f64,
}

/// 每出口一个滚动采样器。
struct EgressSamples {
    rtt: VecDeque<f64>,
    ok: VecDeque<bool>,
    up: u64,
    down: u64,
    last: Instant,
}

impl EgressSamples {
    fn new() -> Self {
        Self {
            rtt: VecDeque::with_capacity(SAMPLE_WINDOW),
            ok: VecDeque::with_capacity(SAMPLE_WINDOW),
            up: 0,
            down: 0,
            last: Instant::now(),
        }
    }

    fn push(&mut self, s: QualitySample) {
        if let Some(r) = s.rtt_ms {
            if r.is_finite() && r >= 0.0 {
                if self.rtt.len() == SAMPLE_WINDOW { self.rtt.pop_front(); }
                self.rtt.push_back(r);
            }
        }
        if self.ok.len() == SAMPLE_WINDOW { self.ok.pop_front(); }
        self.ok.push_back(s.ok);
        self.up = self.up.saturating_add(s.up_bytes);
        self.down = self.down.saturating_add(s.down_bytes);
        self.last = Instant::now();
    }
}

/// 链路质量管理器：从探测与业务流量采样，产出每出口的 [`LinkQuality`]。
pub struct LinkQualityManager {
    samples: Vec<std::sync::Mutex<EgressSamples>>,
    if_indices: Vec<u32>,
}

impl LinkQualityManager {
    pub fn new(if_indices: &[u32]) -> Self {
        Self {
            samples: (0..if_indices.len().max(1))
                .map(|_| std::sync::Mutex::new(EgressSamples::new()))
                .collect(),
            if_indices: if_indices.to_vec(),
        }
    }

    /// 记录一次样本；越界索引静默忽略（出口池重建后旧线程可能仍持有旧 idx）。
    pub fn record(&self, idx: usize, sample: QualitySample) {
        if let Some(s) = self.samples.get(idx) {
            if let Ok(mut s) = s.lock() {
                s.push(sample);
            }
        }
    }

    /// 计算 idx 出口的质量快照（从当前样本派生）。
    pub fn snapshot(&self, idx: usize) -> Option<LinkQuality> {
        let guard = self.samples.get(idx)?.lock().ok()?;
        let s = &*guard;
        let now = Instant::now();
        let age = now.duration_since(s.last);
        let rtts: Vec<f64> = s.rtt.iter().copied().collect();
        let rtt = median(rtts);
        let jitter = if s.rtt.len() >= 2 {
            let mean = s.rtt.iter().sum::<f64>() / s.rtt.len() as f64;
            s.rtt.iter().map(|v| (v - mean).abs()).sum::<f64>() / s.rtt.len() as f64
        } else {
            0.0
        };
        let fails = s.ok.iter().filter(|ok| !**ok).count();
        let loss_rate = if s.ok.is_empty() { 0.0 } else { fails as f64 / s.ok.len() as f64 };
        let elapsed = age.as_secs_f64().max(0.001);
        let up_bps = s.up as f64 / elapsed;
        let down_bps = s.down as f64 / elapsed;
        // 置信度：样本越多越高，超过 TTL 未更新则快速衰减（不允许陈旧数据冒充实时）。
        let freshness = if age >= SAMPLE_TTL { 0.0 } else { 1.0 - age.as_secs_f64() / SAMPLE_TTL.as_secs_f64() };
        let volume = (s.ok.len() as f64 / SAMPLE_WINDOW as f64).min(1.0);
        let confidence = (freshness * volume).clamp(0.0, 1.0);
        // health_score：RTT 越低越好（100ms 为基准），丢包线性惩罚。
        let rtt_factor = (1.0 - (rtt / 200.0)).clamp(0.0, 1.0);
        let health_score = (rtt_factor * (1.0 - loss_rate)).clamp(0.0, 1.0)
            * if confidence > 0.0 { 1.0 } else { 0.5 }; // 无样本给中性分，不判死
        Some(LinkQuality {
            if_index: self.if_indices.get(idx).copied().unwrap_or(0),
            rtt_ms: rtt,
            jitter_ms: jitter,
            loss_rate,
            up_bps,
            down_bps,
            health_score,
            confidence,
        })
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() { return 0.0; }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = v.len() / 2;
    if v.len() % 2 == 0 { (v[mid - 1] + v[mid]) / 2.0 } else { v[mid] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_samples_yields_neutral_health_not_zero() {
        // 零流量 != 零带宽：无样本时 health 中性、confidence 为 0。
        let mgr = LinkQualityManager::new(&[11, 14]);
        let q = mgr.snapshot(0).unwrap();
        assert_eq!(q.confidence, 0.0);
        assert_eq!(q.health_score, 0.5, "无样本不能判死，给中性分");
        assert_eq!(q.rtt_ms, 0.0);
    }

    #[test]
    fn samples_raise_confidence_and_score() {
        let mgr = LinkQualityManager::new(&[11]);
        for _ in 0..SAMPLE_WINDOW {
            mgr.record(0, QualitySample::probe(Some(20.0), true));
        }
        let q = mgr.snapshot(0).unwrap();
        assert_eq!(q.rtt_ms, 20.0);
        assert_eq!(q.loss_rate, 0.0);
        assert!(q.confidence > 0.9, "样本充足且新鲜，置信度应高");
        assert!(q.health_score > 0.8, "低 RTT 无丢包应得高分");
    }

    #[test]
    fn loss_and_rtt_lower_health_score() {
        let mgr = LinkQualityManager::new(&[11]);
        for i in 0..SAMPLE_WINDOW {
            mgr.record(0, QualitySample::probe(Some(150.0), i % 2 == 0));
        }
        let q = mgr.snapshot(0).unwrap();
        assert_eq!(q.loss_rate, 0.5);
        assert!(q.health_score < 0.3, "高 RTT + 50% 丢包应得低分");
    }
}
