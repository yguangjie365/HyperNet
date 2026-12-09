//! 出口调度器：SWRR 平滑加权轮转 + 活跃连接偏置。
//!
//! 替换验证阶段的简单轮询。设计目标（P0-0 开发方案 §调度）：
//!
//! 1. **权重分配**——两条链路带宽不同（如千兆 LAN / 300M WLAN）时，
//!    流量按权重比例分布，而不是平均。
//! 2. **活跃偏置**——已承担大量并发连接的出口被临时抑制，
//!    新连接优先导向空闲出口（`busy` 偏置）。
//! 3. **串行场景正确**——即使请求一个接一个（busy 始终为 0），
//!    权重分布依然成立。这排除了简单的 `(busy+1)/weight` 公式
//!    （busy 全 0 时它永远选第一个出口）。
//!
//! 算法：**SWRR（Smooth Weighted Round-Robin，nginx 同款）** 为基线分布，
//! 调度时叠加 busy 偏置：
//!
//! ```text
//! current[i] += weight[i]                    // SWRR 累积
//! best = argmax( current[i] / (1 + busy[i]) ) // busy 高的出口被抑制
//! current[best] -= total_weight              // SWRR 回吐
//! ```
//!
//! 未实现（后续阶段）：滑动窗口容量估计、探索性分配、低置信度状态机。

/// 单个出口的调度状态。
#[derive(Debug)]
struct EgressSlot {
    weight: f64,
    /// SWRR 累积值。
    current: f64,
    /// 活跃连接数（TCP 由 BusyGuard 维护；UDP 不计——DNS/QUIC 短会话，
    /// 会话级偏置意义有限，留给会话聚合阶段）。
    busy: usize,
}

pub struct Scheduler {
    /// 状态（current/busy/weight）统一由这把锁保护：pick 是微秒级操作，
    /// 不会影响转发吞吐（转发在锁外）。
    slots: std::sync::Mutex<Vec<EgressSlot>>,
}

impl Scheduler {
    pub fn new(n: usize) -> Self {
        Self::with_weights(vec![1.0; n])
    }

    /// 按给定权重创建。权重 <= 0 视为 1（防御配置错误）。
    pub fn with_weights(weights: Vec<f64>) -> Self {
        let slots = weights
            .into_iter()
            .map(|w| EgressSlot {
                weight: if w <= 0.0 { 1.0 } else { w },
                current: 0.0,
                busy: 0,
            })
            .collect();
        Self {
            slots: std::sync::Mutex::new(slots),
        }
    }

    /// 调度一个出口。线程安全。
    ///
    /// 规则：
    /// 1. SWRR 累积决定基线分布（权重比例、平滑轮转）；
    /// 2. **忙碌出口（busy > 0）排除出候选**，其配额转移给空闲者——
    ///    语义是"饱和抑制"，比除法公式可预测（除法会让被抑制者
    ///    的累积值无界增长、最终压过抑制）；
    /// 3. 全员忙碌则全员参与（总得选一个）。
    pub fn pick(&self) -> usize {
        let mut slots = self.slots.lock().unwrap();
        let total: f64 = slots.iter().map(|s| s.weight).sum();

        for s in slots.iter_mut() {
            s.current += s.weight;
        }

        let idle: Vec<usize> = (0..slots.len()).filter(|&i| slots[i].busy == 0).collect();
        let candidates: Vec<usize> = if idle.is_empty() {
            (0..slots.len()).collect()
        } else {
            idle
        };

        let mut best = candidates[0];
        let mut best_score = f64::NEG_INFINITY;
        for &i in &candidates {
            if slots[i].current > best_score {
                best_score = slots[i].current;
                best = i;
            }
        }
        slots[best].current -= total;
        best
    }

    /// 活跃连接 +1（连接建立成功时调用）。
    pub fn busy_inc(&self, idx: usize) {
        self.slots.lock().unwrap()[idx].busy += 1;
    }

    /// 活跃连接 -1（连接结束时调用）。
    pub fn busy_dec(&self, idx: usize) {
        let mut slots = self.slots.lock().unwrap();
        slots[idx].busy = slots[idx].busy.saturating_sub(1);
    }

    /// 当前活跃数快照（状态透出用）。
    pub fn busy_snapshot(&self) -> Vec<usize> {
        self.slots.lock().unwrap().iter().map(|s| s.busy).collect()
    }

    /// 权重设置（运行时可调，UI 用）。
    pub fn set_weight(&self, idx: usize, weight: f64) {
        let w = if weight <= 0.0 { 1.0 } else { weight };
        self.slots.lock().unwrap()[idx].weight = w;
    }

    pub fn weights(&self) -> Vec<f64> {
        self.slots.lock().unwrap().iter().map(|s| s.weight).collect()
    }
}

/// RAII：持有期间该出口 busy 计数 +1，Drop 自动 -1。
///
/// TCP 路径：`tcp_connect` 成功后交给调用方，转发结束（relay 返回）guard
/// 离开作用域自动归还——不依赖调用方记得清理。
pub struct BusyGuard<'a> {
    scheduler: &'a Scheduler,
    idx: usize,
}

impl BusyGuard<'_> {
    pub fn index(&self) -> usize {
        self.idx
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.scheduler.busy_dec(self.idx);
    }
}

impl Scheduler {
    pub fn guard(&self, idx: usize) -> BusyGuard<'_> {
        self.busy_inc(idx);
        BusyGuard {
            scheduler: self,
            idx,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 统计 pick 序列的分布（counts 按出口数建桶）。
    fn distribution(s: &Scheduler, n: usize, rounds: usize) -> Vec<usize> {
        let mut counts = vec![0usize; n];
        for _ in 0..rounds {
            counts[s.pick()] += 1;
        }
        counts
    }

    #[test]
    fn equal_weights_alternate() {
        let s = Scheduler::with_weights(vec![1.0, 1.0]);
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![5, 5], "等权重应精确 1:1 交替");
    }

    #[test]
    fn two_to_one_distribution() {
        let s = Scheduler::with_weights(vec![2.0, 1.0]);
        let c = distribution(&s, 2, 30);
        // SWRR 对 2:1 的分布是 A,B,A | A,B,A...
        assert_eq!(c, vec![20, 10], "2:1 权重应精确 20:10");
    }

    #[test]
    fn three_links_weighted() {
        let s = Scheduler::with_weights(vec![3.0, 2.0, 1.0]);
        let c = distribution(&s, 3, 60);
        assert_eq!(c, vec![30, 20, 10], "3:2:1 应精确分布");
    }

    #[test]
    fn busy_bias_suppresses_loaded_egress() {
        let s = Scheduler::with_weights(vec![1.0, 1.0]);
        // 出口 0 挂 10 条连接
        for _ in 0..10 {
            s.busy_inc(0);
        }
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![0, 10], "busy 高的出口应被完全抑制");
        assert_eq!(s.busy_snapshot(), vec![10, 0]);
    }

    #[test]
    fn guard_releases_busy() {
        let s = Scheduler::with_weights(vec![1.0, 1.0]);
        {
            let _g = s.guard(0);
            assert_eq!(s.busy_snapshot(), vec![1, 0]);
        }
        assert_eq!(s.busy_snapshot(), vec![0, 0], "guard Drop 应自动归还");
    }

    #[test]
    fn zero_weight_treated_as_one() {
        let s = Scheduler::with_weights(vec![0.0, 1.0]);
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![5, 5], "非法权重应回退为 1，不 panic 不偏斜");
    }

    #[test]
    fn serial_requests_still_rotate() {
        // 关键回归：串行场景（busy 恒为 0）下权重分布依然成立。
        // 简单的 (busy+1)/weight 公式在这种场景下永远选第一个出口。
        let s = Scheduler::with_weights(vec![2.0, 1.0]);
        let mut last: Vec<usize> = Vec::new();
        for _ in 0..9 {
            let idx = s.pick();
            let _g = s.guard(idx); // 模拟：连接结束立即释放
            drop(_g);
            last.push(idx);
        }
        assert_eq!(
            last,
            vec![0, 1, 0, 0, 1, 0, 0, 1, 0],
            "SWRR 序列应为 0,1,0 | 0,1,0 | 0,1,0"
        );
    }

    #[test]
    fn set_weight_changes_distribution() {
        let s = Scheduler::with_weights(vec![1.0, 1.0]);
        let _ = distribution(&s, 2, 10); // 热身，让 SWRR 进入稳态
        s.set_weight(0, 3.0);
        s.set_weight(1, 1.0);
        let c = distribution(&s, 2, 40);
        assert_eq!(c, vec![30, 10], "运行时改权重应生效");
    }
}
