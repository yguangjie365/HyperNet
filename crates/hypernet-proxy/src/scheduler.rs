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
//! v4.19 融合 net-merge `sched.go` 与 HypoMux `adaptive_allocation.go`：
//! - **软抑制**：`effective_weight = weight / (1 + busy)`，等价于 net-merge 的
//!   `(load+1)/weight` 最少活跃流（倒数单调），但不完全排除忙碌出口；
//! - **三层优先级**：健康 > 未探测 > 冷却，只用最好的非空层，死链路不分流；
//! - **随机起点**：平局时从伪随机位置开始打破，避免与到达模式共振；
//! - **minWeight 下限**：自动容量权重不低于 0.5（见 [`crate::egress`]），
//!   防止一条慢链路被永久饿死。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// 连续超时失败达到该次数，出口进入冷却。
const FAIL_THRESHOLD: u32 = 2;
/// 冷却时长基数：第 n 次连续失败（n >= 阈值）冷却 base * 2^(n-阈值)。
const DEFAULT_COOLDOWN_BASE: Duration = Duration::from_secs(2);
/// 冷却封顶，防止长期坏链路退避到不可用的时长。
const DEFAULT_COOLDOWN_MAX: Duration = Duration::from_secs(30);

/// 单个出口的调度状态。
#[derive(Debug)]
struct EgressSlot {
    weight: f64,
    /// SWRR 累积值。
    current: f64,
    /// 活跃连接数（TCP 由 BusyGuard 维护；UDP 不计——DNS/QUIC 短会话，
    /// 会话级偏置意义有限，留给会话聚合阶段）。
    busy: usize,
    /// 连续超时失败计数（P1 健康管理）。成功一次即清零。
    consec_fail: u32,
    /// 冷却截止时刻；None = 健康。冷却中的出口被 pick 排除。
    cooldown_until: Option<Instant>,
}

/// 单个出口的健康快照（状态透出给 UI）。
#[derive(Debug, Clone)]
pub struct EgressHealth {
    pub consec_fail: u32,
    /// 是否正在冷却中。
    pub cooling: bool,
    /// 剩余冷却毫秒数（cooling=false 时为 0）。
    pub cooldown_left_ms: u64,
}

pub struct Scheduler {
    /// 状态（current/busy/weight/健康）统一由这把锁保护：pick 是微秒级操作，
    /// 不会影响转发吞吐（转发在锁外）。
    slots: std::sync::Mutex<Vec<EgressSlot>>,
    cooldown_base: Duration,
    cooldown_max: Duration,
    /// 手动设置权重的截止时刻（UI 调权后 60s 内自动容量估计不覆盖）。
    manual_until: std::sync::Mutex<Option<Instant>>,
    /// 平局打破的随机起点（net-merge 防共振：不让固定顺序与到达模式同步）。
    tie_seed: AtomicU64,
}

/// 手动权重保护期：UI `set_weight` 后这段时间内 AutoWeighter 不覆盖。
pub const MANUAL_OVERRIDE_SECS: u64 = 60;

impl Scheduler {
    pub fn new(n: usize) -> Self {
        Self::with_weights(vec![1.0; n])
    }

    /// 按给定权重创建。权重 <= 0 视为 1（防御配置错误）。
    pub fn with_weights(weights: Vec<f64>) -> Self {
        Self::with_backoff(weights, DEFAULT_COOLDOWN_BASE, DEFAULT_COOLDOWN_MAX)
    }

    /// 测试/调参用：自定义冷却退避参数。
    pub fn with_backoff(weights: Vec<f64>, base: Duration, max: Duration) -> Self {
        let slots = weights
            .into_iter()
            .map(|w| EgressSlot {
                weight: if w <= 0.0 { 1.0 } else { w },
                current: 0.0,
                busy: 0,
                consec_fail: 0,
                cooldown_until: None,
            })
            .collect();
        Self {
            slots: std::sync::Mutex::new(slots),
            cooldown_base: base,
            cooldown_max: max,
            manual_until: std::sync::Mutex::new(None),
            tie_seed: AtomicU64::new(0x9E37_79B9_7F4A_7C15),
        }
    }

    /// 调度一个出口。线程安全。
    ///
    /// 分层 + 软抑制（v4.19，融合 net-merge `sched.go`）：
    /// 1. **三层优先级**：健康（tier 0）> 未探测（tier 1）> 冷却（tier 2），
    ///    只用最好的非空层——死链路不分流；全层为空则退到最低层（总得选一个）。
    ///    本项目的"未探测"由冷却到期前的惰性检查覆盖，故当前占用 tier 0/2。
    /// 2. **有效权重软抑制**：`effective = weight / (1 + busy)`，等价于
    ///    net-merge 的 `(load+1)/weight` 最少活跃流（倒数单调）。忙碌出口
    ///    概率降低但不被完全排除——避免固定排除导致的可用容量浪费。
    /// 3. **SWRR 累积**：`current[i] += effective[i]`，`best = argmax(current)`，
    ///    `current[best] -= sum(effective)`。busy 全 0 时退化为经典 SWRR，
    ///    保持 2:1 精确分布与串行轮转（回归测试覆盖）。
    /// 4. **随机起点**：平局时从伪随机位置开始比较，避免与到达模式共振。
    /// 5. **冷却恢复重置**：被排除层出口的 current 归零，防止恢复后突发（MN-1）。
    pub fn pick(&self) -> usize {
        self.pick_excluding(&[])
    }

    /// 同 [`pick`]，但跳过 `exclude` 中的出口。
    ///
    /// 用于连接失败后的重试：确保 n 次重试覆盖 n 个**不同**出口，而不是被
    /// 高权重坏出口反复命中（复审 N-18）。排除后若已无候选，回退为不排除，
    /// 避免在只剩一个出口时直接判失败。
    pub fn pick_excluding(&self, exclude: &[usize]) -> usize {
        let mut slots = self.slots.lock().unwrap();
        if slots.is_empty() {
            return 0;
        }

        // 冷却到期的出口就地恢复（惰性检查，省一个定时器线程）
        let now = Instant::now();
        for s in slots.iter_mut() {
            if let Some(t) = s.cooldown_until {
                if t <= now {
                    s.cooldown_until = None;
                }
            }
        }

        // 分层：tier 0 = 健康，tier 2 = 冷却；只用最好的非空层。
        let healthy: Vec<usize> = (0..slots.len())
            .filter(|&i| slots[i].cooldown_until.is_none() && !exclude.contains(&i))
            .collect();
        let cooling: Vec<usize> = (0..slots.len())
            .filter(|&i| slots[i].cooldown_until.is_some() && !exclude.contains(&i))
            .collect();
        let (candidates, excluded_layer) = if !healthy.is_empty() {
            (healthy, cooling)
        } else if !cooling.is_empty() {
            (cooling, Vec::new())
        } else {
            // 排除后无候选（或本就没有健康/冷却区分）：回退为全部，
            // 保证调用方至少还能尝试一次。
            ((0..slots.len()).collect(), Vec::new())
        };
        // 被排除层恢复时用公平起点重新参与（MN-1）。
        for i in excluded_layer {
            slots[i].current = 0.0;
        }

        // 有效权重 = weight / (1 + busy)：软抑制忙碌出口。
        let mut effective = Vec::with_capacity(candidates.len());
        let mut total = 0.0_f64;
        for &i in &candidates {
            let e = slots[i].weight / (1.0 + slots[i].busy as f64);
            effective.push(e);
            total += e;
        }
        if total <= 0.0 {
            total = candidates.len() as f64;
            for e in effective.iter_mut() {
                *e = 1.0;
            }
        }
        for (k, &i) in candidates.iter().enumerate() {
            slots[i].current += effective[k];
        }

        // 随机起点 + argmax（严格大于 → 平局时起点位置胜出）。
        let start = (self.tie_seed.fetch_add(1, Ordering::Relaxed) as usize) % candidates.len();
        let mut best = candidates[start];
        let mut best_score = slots[best].current;
        for k in 1..candidates.len() {
            let i = candidates[(start + k) % candidates.len()];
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
    ///
    /// 手动设置后进入 [`MANUAL_OVERRIDE_SECS`] 保护期——自动容量估计
    /// 不覆盖用户刚刚做的决定。
    pub fn set_weight(&self, idx: usize, weight: f64) {
        let w = if weight <= 0.0 { 1.0 } else { weight };
        let mut slots = self.slots.lock().unwrap();
        slots[idx].weight = w;
        *self.manual_until.lock().unwrap() =
            Some(Instant::now() + Duration::from_secs(MANUAL_OVERRIDE_SECS));
    }

    /// 自动权重更新是否被手动保护期挡住。
    pub fn manual_override_active(&self) -> bool {
        let mut g = self.manual_until.lock().unwrap();
        match *g {
            Some(t) if t > Instant::now() => true,
            _ => {
                *g = None;
                false
            }
        }
    }

    /// 自动权重更新专用：不触发手动保护期（AutoWeighter 用）。
    pub fn set_weight_auto(&self, idx: usize, weight: f64) {
        let w = if weight <= 0.0 { 1.0 } else { weight };
        self.slots.lock().unwrap()[idx].weight = w;
    }

    pub fn weights(&self) -> Vec<f64> {
        self.slots.lock().unwrap().iter().map(|s| s.weight).collect()
    }

    /// 报告一次**超时类**连接失败（出口健康输入）。
    ///
    /// 注意归因边界：只有超时才调用这里。ConnectionRefused / Reset 多半是
    /// 目标服务器的问题，与出口链路无关——拿它冷却好出口会误伤。
    /// 连续失败达到阈值后按指数退避进入冷却：base * 2^(n-阈值)，封顶 max。
    pub fn report_failure(&self, idx: usize) {
        let mut slots = self.slots.lock().unwrap();
        let s = &mut slots[idx];
        s.consec_fail = s.consec_fail.saturating_add(1);
        if s.consec_fail >= FAIL_THRESHOLD {
            let exp = (s.consec_fail - FAIL_THRESHOLD).min(5);
            let d = self.cooldown_base * (1u32 << exp);
            s.cooldown_until = Some(Instant::now() + d.min(self.cooldown_max));
        }
    }

    /// 报告一次连接成功：失败计数清零、冷却解除。
    pub fn report_success(&self, idx: usize) {
        let mut slots = self.slots.lock().unwrap();
        let s = &mut slots[idx];
        s.consec_fail = 0;
        s.cooldown_until = None;
    }

    /// 当前仍在冷却中的出口（索引, 剩余冷却毫秒）。
    /// 主动探测线程据此挑选探测对象；到期恢复不在此列（惰性检查不触发）。
    pub fn cooling_indices(&self) -> Vec<(usize, u64)> {
        let now = Instant::now();
        self.slots
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter_map(|(i, s)| match s.cooldown_until {
                Some(t) if t > now => Some((i, (t - now).as_millis() as u64)),
                _ => None,
            })
            .collect()
    }

    /// 健康快照（状态透出给 UI）。
    pub fn health_snapshot(&self) -> Vec<EgressHealth> {
        let now = Instant::now();
        self.slots
            .lock()
            .unwrap()
            .iter()
            .map(|s| match s.cooldown_until {
                Some(t) if t > now => EgressHealth {
                    consec_fail: s.consec_fail,
                    cooling: true,
                    cooldown_left_ms: (t - now).as_millis() as u64,
                },
                _ => EgressHealth {
                    consec_fail: s.consec_fail,
                    cooling: false,
                    cooldown_left_ms: 0,
                },
            })
            .collect()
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
    fn pick_excluding_skips_already_tried() {
        // 三个等权出口：排除 0、1 后只剩 2，必须选中 2（复审 N-18）。
        let s = Scheduler::new(3);
        assert_eq!(s.pick_excluding(&[0, 1]), 2);
        // 排除全部时回退为全部候选，仍返回合法索引而不是 panic。
        let any = s.pick_excluding(&[0, 1, 2]);
        assert!(any < 3, "回退后索引应合法: {any}");
    }

    #[test]
    fn pick_excluding_ignores_high_weight_bad_egress() {
        // 权重 [100,1,1]：不排除时几乎总选 0；排除 0 后必须落到 1 或 2。
        let s = Scheduler::with_weights(vec![100.0, 1.0, 1.0]);
        for _ in 0..20 {
            let idx = s.pick_excluding(&[0]);
            assert!(idx == 1 || idx == 2, "排除坏出口后不应再选 0: {idx}");
        }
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
        // 出口 0 挂 10 条连接：有效权重 1/11 vs 1，分布约 1:11。
        for _ in 0..10 {
            s.busy_inc(0);
        }
        let c = distribution(&s, 2, 110);
        assert!(
            c[0] <= 15,
            "busy 高的出口应被软抑制（110 次中不超过约 10 次）: {c:?}"
        );
        assert!(c[1] >= 95, "空闲出口应获得绝大多数连接: {c:?}");
        assert_eq!(s.busy_snapshot(), vec![10, 0]);
    }

    #[test]
    fn random_start_does_not_break_exact_weight_ratio() {
        // 随机起点只影响平局打破，不改变长期权重比例。
        let s = Scheduler::with_weights(vec![2.0, 1.0]);
        let c = distribution(&s, 2, 300);
        assert_eq!(c, vec![200, 100], "随机起点不得改变 2:1 精确分布");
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

    #[test]
    fn fractional_weights_distribute() {
        // AutoWeighter 会写入 0.25 这类小数权重（相对权重，最快者=1.0）。
        // SWRR 必须对小数比例同样精确：1.0:0.25 = 4:1 → 40 次应 32:8。
        let s = Scheduler::with_weights(vec![1.0, 0.25]);
        let c = distribution(&s, 2, 40);
        assert_eq!(c, vec![32, 8], "小数权重 4:1 应精确分布");
    }

    #[test]
    fn auto_weight_then_manual_lockout() {
        // 手动设权后 60s 内：manual_override_active 应为真（AutoWeighter 让位）
        let s = Scheduler::with_weights(vec![1.0, 1.0]);
        assert!(!s.manual_override_active());
        s.set_weight(0, 2.0);
        assert!(s.manual_override_active(), "手动设权应进入保护期");
        // set_weight_auto 不应触发保护期
        let s2 = Scheduler::with_weights(vec![1.0, 1.0]);
        s2.set_weight_auto(0, 0.5);
        assert!(!s2.manual_override_active(), "自动设权不应进入保护期");
    }

    // ---------- P1 健康冷却 ----------

    fn backoff_scheduler() -> Scheduler {
        // 测试用超短退避：base=10ms, max=80ms
        Scheduler::with_backoff(vec![1.0, 1.0], Duration::from_millis(10), Duration::from_millis(80))
    }

    #[test]
    fn failure_below_threshold_does_not_cooldown() {
        let s = backoff_scheduler();
        s.report_failure(0); // 只 1 次，未达阈值 2
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![5, 5], "未达阈值的失败不应触发冷却");
        assert!(!s.health_snapshot()[0].cooling);
    }

    #[test]
    fn consecutive_failures_cooldown_the_egress() {
        let s = backoff_scheduler();
        s.report_failure(0);
        s.report_failure(0); // 达阈值 → 冷却 10ms
        assert!(s.health_snapshot()[0].cooling);
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![0, 10], "冷却中的出口应被 pick 排除");
    }

    #[test]
    fn cooldown_expires_and_distribution_resumes() {
        let s = backoff_scheduler();
        s.report_failure(0);
        s.report_failure(0);
        std::thread::sleep(Duration::from_millis(15)); // 冷却 10ms 到期
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![5, 5], "冷却到期后应恢复参与调度");
        assert!(!s.health_snapshot()[0].cooling);
    }

    #[test]
    fn backoff_doubles_per_extra_failure() {
        let s = backoff_scheduler(); // base=10ms, max=80ms
        s.report_failure(0);
        s.report_failure(0);
        let h1 = s.health_snapshot()[0].clone();
        assert!(h1.cooling && h1.cooldown_left_ms <= 10, "首次冷却 = base");
        s.report_failure(0);
        let h2 = s.health_snapshot()[0].clone();
        assert!(h2.cooling && h2.cooldown_left_ms > 10 && h2.cooldown_left_ms <= 20, "第二次应翻倍到 ~20ms");
        s.report_failure(0);
        let h3 = s.health_snapshot()[0].clone();
        assert!(h3.cooling && h3.cooldown_left_ms > 20 && h3.cooldown_left_ms <= 40, "第三次应到 ~40ms");
    }

    #[test]
    fn backoff_capped_at_max() {
        let s = backoff_scheduler(); // max=80ms
        for _ in 0..20 {
            s.report_failure(0);
        }
        let h = s.health_snapshot()[0].clone();
        assert!(h.cooldown_left_ms <= 80, "退避必须封顶在 max");
    }

    #[test]
    fn success_resets_failure_count() {
        let s = backoff_scheduler();
        s.report_failure(0);
        s.report_success(0);
        s.report_failure(0); // 计数已清零，现在只有 1 次
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![5, 5], "成功后失败计数应清零");
    }

    #[test]
    fn success_lifts_active_cooldown() {
        let s = backoff_scheduler();
        s.report_failure(0);
        s.report_failure(0); // 冷却中
        s.report_success(0); // 主动恢复（如手动探测成功）
        let c = distribution(&s, 2, 10);
        assert_eq!(c, vec![5, 5], "成功应立即解除冷却");
    }

    #[test]
    fn all_cooled_down_falls_back_to_everyone() {
        let s = backoff_scheduler();
        s.report_failure(0);
        s.report_failure(0);
        s.report_failure(1);
        s.report_failure(1);
        let idx = s.pick(); // 候选为空也不能 panic
        assert!(idx == 0 || idx == 1);
    }
}
