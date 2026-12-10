//! 尾块竞速与磁盘背压的纯决策逻辑（借鉴 Plexo `scheduler.ts` / `concurrency.ts`）。
//!
//! 设计约束：本项目用 `curl.exe` 把 Range 直接写入文件句柄，进程级下载无
//! 应用层流控接口，因此 Plexo 的字节级 `split`（reader 动态截断、abort）
//! 不能照搬。等效收益由两处承担：
//! - 尾块加速由 `hedge`（整块竞速 + 完成标记去重）实现——空闲 worker 对
//!   最慢的在飞块发起第二个请求，先完成者累加字节，后完成者丢弃；
//! - 分块计划保留 3 倍余量（[`crate::chunks::CHUNKS_PER_CONNECTION`]），
//!   使最后阶段每块更小，等效于 Plexo 的 split 收益。
//!
//! 本模块无 I/O、无时钟：输入快照，输出决策，便于精确单测。

/// 磁盘读写状态（Plexo `DiskReading`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskReading {
    /// 多数在飞块持有未落盘字节，磁盘拖慢写入。
    Behind,
    /// 多数在飞块写入及时。
    KeepingUp,
    /// 无在飞块，或久无落地（磁盘停摆，等它而非降流）。
    Unknown,
}

/// 磁盘判定参数（Plexo `concurrency.ts` 同名常量）。
pub const DISK_PATIENCE_MS: u64 = 500;
pub const DISK_RECOVER_MS: u64 = 10_000;
pub const DISK_STALLED_MS: u64 = 500;

/// 磁盘观察器：以"在飞块久未完成"近似 Plexo 的"writer 持有未落盘字节"。
///
/// curl 直接写文件句柄，没有应用层写缓冲可观测；块完成即视为一次写入落地。
/// 判定用时钟而非采样频率：两次采样之间只延长或打断当前读数。
#[derive(Debug)]
pub struct DiskWatch {
    reading: DiskReading,
    since_ms: u64,
    landed_ms: u64,
}

impl Default for DiskWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl DiskWatch {
    pub fn new() -> Self {
        Self {
            reading: DiskReading::Unknown,
            since_ms: 0,
            landed_ms: 0,
        }
    }

    /// 一个块写入落地。
    pub fn landed(&mut self, now_ms: u64) {
        self.landed_ms = now_ms;
    }

    /// 一次观测：`writing` 在飞块数，`held` 其中久未完成的数量。
    pub fn sample(&mut self, now_ms: u64, writing: usize, held: usize) {
        let reading = if writing == 0 {
            DiskReading::Unknown
        } else if held * 2 <= writing {
            DiskReading::KeepingUp
        } else if now_ms.saturating_sub(self.landed_ms) < DISK_STALLED_MS {
            DiskReading::Behind
        } else {
            // 久无落地：磁盘停摆（另一程序占用、盘休眠），降流无益。
            DiskReading::Unknown
        };
        if reading == self.reading {
            return;
        }
        self.reading = reading;
        self.since_ms = now_ms;
    }

    /// 当前读数，以及它已持续多久（毫秒）。
    pub fn reading(&self) -> DiskReading {
        self.reading
    }

    pub fn lasted_ms(&self, reading: DiskReading, now_ms: u64) -> u64 {
        if self.reading == reading {
            now_ms.saturating_sub(self.since_ms)
        } else {
            0
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

/// 在飞块视图（由 engine 填充快照）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptView {
    pub block: usize,
    /// 绑定出口索引；单出口为 0。
    pub egress: usize,
    /// 请求发出的相对时刻（毫秒）。
    pub started_ms: u64,
    /// 该请求尚未完成的字节数（curl 进程模型下保守取整个块长度）。
    pub remaining_bytes: u64,
}

/// 尾块竞速策略（Plexo `SchedulerPolicy` 的安全简化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailPolicy {
    /// 一个块要被竞速，其所有在飞请求都需已运行这么久（测出真实速度）。
    pub hedge_after_ms: u64,
    /// 每块最多竞速次数，约束重复字节。
    pub max_hedges_per_block: u32,
    /// 新请求首字节到达前的固定开销，计入竞速收益估算。
    pub startup_ms: u64,
}

impl Default for TailPolicy {
    fn default() -> Self {
        Self {
            hedge_after_ms: 3_000,
            max_hedges_per_block: 2,
            startup_ms: 500,
        }
    }
}

/// 选择最值得竞速的在飞块。
///
/// 规则（对齐 Plexo `nextHedgeTarget`）：
/// - 磁盘落后时不做任何竞速（多一个请求只会多一份写入）；
/// - 只考虑尚未完成、且请求者自己未在下载的块；
/// - 竞速次数未达上限；
/// - 该块所有在飞请求都已运行 `hedge_after_ms` 以上；
/// - 持有者的网络已被排除（`avoid` 命中）时不再尝试；
/// - 选预计完成时间最长的块（最拖尾的一个）。
///
/// 每个在飞请求自带剩余字节数；`speed_of(egress)` 返回该出口近期观测速度
/// （0 = 未知）。速度未知时只要竞速窗口已过即可竞速。
pub fn hedge_target<F, A>(
    now_ms: u64,
    attempts: &[AttemptView],
    block_done: &[bool],
    hedges_used: &[u32],
    avoid_of: A,
    requester_egress: usize,
    requester_speed_bps: f64,
    speed_of: F,
    policy: &TailPolicy,
    disk_behind: bool,
) -> Option<usize>
where
    F: Fn(usize) -> f64,
    A: Fn(usize) -> Option<usize>,
{
    if disk_behind {
        return None;
    }
    let mut target = None;
    let mut slowest_eta = 0.0_f64;
    for a in attempts {
        if a.block >= block_done.len() || block_done[a.block] {
            continue;
        }
        if a.egress == requester_egress || avoid_of(a.block) == Some(requester_egress) {
            continue;
        }
        if hedges_used.get(a.block).copied().unwrap_or(0) >= policy.max_hedges_per_block {
            continue;
        }
        if now_ms.saturating_sub(a.started_ms) < policy.hedge_after_ms {
            continue;
        }
        // 同块可能有多个在飞请求：任一请求尚在测量窗口内就不竞速。
        if attempts
            .iter()
            .any(|x| x.block == a.block && now_ms.saturating_sub(x.started_ms) < policy.hedge_after_ms)
        {
            continue;
        }
        // 持有者按自身出口近期速度估算剩余时间；速度未知视为无限长。
        let speed = speed_of(a.egress);
        let eta_sec = if speed > 0.0 {
            a.remaining_bytes as f64 / speed
        } else {
            f64::INFINITY
        };
        let worth = if requester_speed_bps > 0.0 {
            // 请求者明显更快（不到持有者 ETA 的一半）才值得重复下载。
            eta_sec > 2.0 * (policy.startup_ms as f64 / 1_000.0
                + a.remaining_bytes as f64 / requester_speed_bps)
        } else {
            eta_sec > policy.hedge_after_ms as f64 / 1_000.0
        };
        if worth && eta_sec > slowest_eta {
            slowest_eta = eta_sec;
            target = Some(a.block);
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_watch_reports_behind_only_when_landing_recent() {
        let mut w = DiskWatch::new();
        // 4 个在飞块，3 个久未完成，且刚刚有落地 → behind。
        w.landed(1_000);
        w.sample(1_100, 4, 3);
        assert_eq!(w.reading(), DiskReading::Behind);
        assert_eq!(w.lasted_ms(DiskReading::Behind, 1_400), 300);
        // 久无落地 → unknown（停摆不降流）。
        w.sample(2_000, 4, 3);
        assert_eq!(w.reading(), DiskReading::Unknown);
    }

    #[test]
    fn disk_watch_keeping_up_when_half_or_fewer_held() {
        let mut w = DiskWatch::new();
        w.landed(100);
        w.sample(200, 4, 2);
        assert_eq!(w.reading(), DiskReading::KeepingUp);
        w.sample(300, 0, 0);
        assert_eq!(w.reading(), DiskReading::Unknown);
    }

    #[test]
    fn hedge_skips_recent_slow_and_capped_blocks() {
        let p = TailPolicy::default();
        let attempts = vec![
            AttemptView { block: 0, egress: 0, started_ms: 0, remaining_bytes: 10_000 },
            AttemptView { block: 1, egress: 1, started_ms: 0, remaining_bytes: 10_000 },
        ];
        let done = [false, false];
        let used = [0, 3];
        let now = 10_000;
        // 持有者慢（100 B/s → ETA 100s），请求者快（1000 B/s → 约 10s），值得竞速。
        // block 1 已达上限，只剩 block 0；请求者在出口 0，故 block 0 被排除（自己在跑）。
        assert_eq!(
            hedge_target(now, &attempts, &done, &used, |_| None, 0, 1_000.0, |_| 100.0, &p, false),
            None
        );
        // 请求者换到出口 2：block 0 仍可竞速（block 1 达上限）。
        assert_eq!(
            hedge_target(now, &attempts, &done, &used, |_| None, 2, 1_000.0, |_| 100.0, &p, false),
            Some(0)
        );
    }

    #[test]
    fn hedge_disabled_while_disk_behind() {
        let p = TailPolicy::default();
        let attempts = vec![AttemptView {
            block: 0,
            egress: 1,
            started_ms: 0,
            remaining_bytes: 10_000,
        }];
        let done = [false];
        let used = [0];
        assert_eq!(
            hedge_target(10_000, &attempts, &done, &used, |_| None, 0, 1.0, |_| 0.0, &p, true),
            None
        );
    }
}
