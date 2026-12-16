//! 下载任务引擎：编排 HEAD 探测 → 分块并发下载 → 按偏移写盘 → 原子收尾。
//!
//! 本步为直连版本（不接 Core 的出口绑定）。任务状态可被 Core 轮询查询，
//! 取消通过 `Arc<AtomicBool>` 协作式通知，各工作线程在块边界检查。

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::chunks::{plan_chunks_tuned, Chunk, ChunkPlan, ChunkTuning};
use crate::http::{self, HeadInfo, HttpError, RequestContext};
use crate::integrity::{Validator, PartMetadata};
use crate::scheduler::{
    hedge_target, AttemptView as HedgeAttempt, DiskWatch, TailPolicy, DISK_PATIENCE_MS,
};
use crate::window::{flow_signal_from_error, DownloadGate, EgressGateSet, FlowSignal};

/// 每主机并发硬上限（设计 §3.4：每卡 8 / 全局 32）。
/// 注意语义是【每出口】的连接数：总并发 = 每出口并发 × 出口数，
/// 否则多出口只是把固定 8 个连接重新分布，总吞吐不变（双出口实测）。
const DEFAULT_CONCURRENCY: usize = 8;

/// 相对速度爬行判定：块耗时需覆盖 Plexo 的 warmup 5s + 持续 10s 窗口。
const SLOW_BLOCK_MS: u64 = 15_000;
/// 每块最多 3 次尝试（首次 + 2 次换出口重试），与 Plexo 的 2 次刷新对齐。
const MAX_CHUNK_ATTEMPTS: usize = 3;
/// 出口被判定「死亡」前允许的连接级失败次数（坏出口剔除）。
///
/// 一条链路不可达时，每个块都要等 curl 的 30s 超时才失败；若不剔除，
/// 十几个块会白等数分钟，最后还因块缺失整体降级单流（实测 WLAN 断开
/// 导致 49 块中 10 块失败、176MB 全部退化为 LAN 单连接）。
const EGRESS_DEAD_AFTER: u32 = 3;
/// 动态并发窗口起步值（设计 §3.4：2~4 起步）。
const WINDOW_INITIAL: usize = 3;
/// 窗口 tick 间隔：500ms × 6 = 3s 冷却，与 §3.4 限流冷却量级一致。
const WINDOW_TICK: Duration = Duration::from_millis(500);
/// 限流后的冷却 tick 数。
const WINDOW_COOLDOWN_TICKS: u64 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Pending,
    Running,
    Completed,
    Canceled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct TaskStatus {
    pub task_id: String,
    pub state: TaskState,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed_bps: u64,
    pub path: Option<String>,
    pub error: Option<String>,
    /// 原始文件名（UI 任务卡展示）。
    pub filename: String,
    /// 下载 URL（UI 诊断用）。
    pub url: String,
    /// 绑定出口源 IP 列表；空 = 默认路由直连。
    pub egress: Vec<String>,
    /// 每出口已交付字节（按出口 IP 聚合的分块进度），聚合加速的直接证据。
    pub per_egress_bytes: Vec<(String, u64)>,
    /// 分块总数；0 = 单流。
    pub chunks_total: usize,
    /// 已完成分块数。
    pub chunks_done: usize,
    /// 整体峰值速率（字节/秒）。完成后 `speed_bps` 归零，靠它回看表现。
    pub peak_speed_bps: u64,
    /// 整体平均速率 = 已下载字节 / 运行秒数。
    pub avg_speed_bps: u64,
    /// 每出口 (ip, 累计字节, 峰值, 平均)。
    pub per_egress_perf: Vec<(String, u64, u64, u64)>,
    /// 任务开始时刻（Unix 秒，0 = 未知）。v4.82（R4-10）：UI 需要「最近」
    /// 的语义，不再拿 doneBytes 大小冒充时间。
    pub started_at: u64,
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub filename: String,
    pub target_dir: PathBuf,
    /// 扩展侧 HEAD 预检的结果（可选）；None 时由引擎自行探测。
    pub total_bytes: Option<u64>,
    /// 浏览器下载来源页；非空时作为 Referer 附加（NVIDIA CDN 实测必需）。
    pub referrer: Option<String>,
    /// 出口源 IP 列表（Core 从 EgressPool 提供）。None/空 = 直连（默认路由）。
    /// 分块下载按块索引轮转绑定，实现多网卡并行聚合。
    pub egress: Option<Vec<String>>,
    /// 浏览器上下文（Cookie / Referer / UA / 额外头），由 Core 从 Bridge 透传。
    pub headers: Vec<(String, String)>,
    pub cookies: Vec<http::Cookie>,
    pub user_agent: Option<String>,
    /// N-01：调用者下载目录（服务模式经 impersonation 解析）。下载线程在
    /// 打开 `.part` 前会再校验一次，缩小 RPC 校验与落盘之间的 TOCTOU 窗口。
    pub allowed_root: Option<PathBuf>,
}

impl Default for DownloadRequest {
    fn default() -> Self {
        Self {
            url: String::new(),
            filename: String::new(),
            target_dir: PathBuf::new(),
            total_bytes: None,
            referrer: None,
            egress: None,
            headers: Vec::new(),
            cookies: Vec::new(),
            user_agent: None,
            allowed_root: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadTask {
    id: String,
    state: Arc<std::sync::Mutex<TaskState>>,
    downloaded: Arc<AtomicU64>,
    total: Arc<std::sync::Mutex<Option<u64>>>,
    path: Arc<std::sync::Mutex<Option<String>>>,
    error: Arc<std::sync::Mutex<Option<String>>>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// 任务元信息（UI 任务卡展示）。
    filename: String,
    url: String,
    /// 实际参与下载的出口源 IP。预检/运行时剔除坏出口后会更新，因此用
    /// 共享锁而非创建时的快照——UI 据此只展示真正参与的链路。
    egress: Arc<std::sync::Mutex<Vec<String>>>,
    /// 每出口 + 每块已交付字节。由 run_download 的后台线程实时写入，
    /// status() 读取聚合值作为聚合加速证据。
    progress: Arc<std::sync::Mutex<BTreeMap<String, Vec<u64>>>>,
    chunks_total: Arc<std::sync::Mutex<usize>>,
    /// M-09：速率滑动窗口采样点（上次采样时刻、上次字节、缓存瞬时速率）。
    /// status() 每次调用做两点差分，间隔 ≥500ms 才刷新，避免高频调用打乱窗口。
    speed_sample: Arc<std::sync::Mutex<(Instant, u64, u64)>>,
    /// 峰值与每出口速率追踪。任务完成后 `speed_bps` 归零，用户仍需要
    /// "这次峰值多少、每条链路各自跑了多快"来判断加速效果。
    perf: Arc<std::sync::Mutex<TaskPerf>>,
}

/// 峰值统计窗口（秒）。与「当前速率」的 500ms 采样窗口**刻意分开**。
///
/// curl 回退路径是**整块记账**：每块下载完才 `downloaded += chunk.len()`，
/// 字节曲线是阶梯而不是斜线。若用 500ms 窗口取峰值，一个 1s 内连续落地的
/// 两块会被记成「27MB / 0.5s = 54MB/s」——实测 300 Mbps（37.5 MB/s 上限）
/// 链路上界面报出 55.1 MB/s 就是这么来的。峰值改用 1 秒窗口后，同样的
/// 阶梯最多记成 27MB/s，单窗口误差上限降到一个块。
const PEAK_WINDOW_SECS: f64 = 1.0;

/// 任务级性能证据：整体与每出口的峰值速率。
#[derive(Debug, Default)]
struct TaskPerf {
    /// 整体峰值（字节/秒）。
    peak_bps: u64,
    /// 每出口峰值（字节/秒）。
    egress_peak: std::collections::HashMap<String, u64>,
    /// 当前峰值窗口的起点时刻（None = 尚未取样，先建基线）。
    win_at: Option<Instant>,
    /// 窗口起点时的整体累计字节。
    win_bytes: u64,
    /// 窗口起点时的各出口累计字节。
    win_egress: std::collections::HashMap<String, u64>,
    /// 任务进入终态的时刻。平均速度必须用它冻结分母——否则任务完成后
    /// `started.elapsed()` 继续增长，平均值会一直往下掉。
    done_at: Option<Instant>,
}

impl TaskPerf {
    /// 每满 [`PEAK_WINDOW_SECS`] 闭一个窗口并更新峰值（整体 + 每出口）。
    ///
    /// 入参用显式 `now` 而非内部取时，便于单测直接构造阶梯样本。
    fn observe(
        &mut self,
        now: Instant,
        elapsed_s: f64,
        downloaded: u64,
        per_egress: &[(String, u64)],
    ) {
        let Some(t0) = self.win_at else {
            self.win_at = Some(now);
            self.win_bytes = downloaded;
            self.win_egress = per_egress.iter().cloned().collect();
            // 首帧没有区间：用「开始至今」的均值给峰值一个**不超过真实值**的
            // 下界，避免短任务（<1 个窗口）峰值恒为 0。均值天然 ≤ 峰值。
            if downloaded > 0 && elapsed_s > 0.0 {
                self.peak_bps = self.peak_bps.max((downloaded as f64 / elapsed_s) as u64);
                // 每出口同理：否则链路表格的「峰值」列首帧会是 —。
                for (ip, bytes) in per_egress {
                    if *bytes > 0 {
                        let slot = self.egress_peak.entry(ip.clone()).or_insert(0);
                        *slot = (*slot).max((*bytes as f64 / elapsed_s) as u64);
                    }
                }
            }
            return;
        };
        let dt = now.duration_since(t0).as_secs_f64();
        if dt < PEAK_WINDOW_SECS {
            return;
        }
        let rate = |cur: u64, prev: u64| -> u64 {
            ((cur.saturating_sub(prev)) as f64 / dt) as u64
        };
        self.peak_bps = self.peak_bps.max(rate(downloaded, self.win_bytes));
        for (ip, bytes) in per_egress {
            let prev = self.win_egress.get(ip).copied().unwrap_or(0);
            let inst = rate(*bytes, prev);
            let slot = self.egress_peak.entry(ip.clone()).or_insert(0);
            *slot = (*slot).max(inst);
        }
        self.win_at = Some(now);
        self.win_bytes = downloaded;
        self.win_egress = per_egress.iter().cloned().collect();
    }
}

/// M-09：滑动窗口瞬时速率。停滞后字节不增 → 速率归零，不再用
/// downloaded/elapsed 的生命周期均值冒充"当前速率"。
fn window_speed_bps(prev_bytes: u64, cur_bytes: u64, dt_secs: f64) -> u64 {
    if dt_secs <= 0.0 || cur_bytes <= prev_bytes {
        return 0;
    }
    ((cur_bytes - prev_bytes) as f64 / dt_secs) as u64
}

/// v4.56 R-07：把速率窗口基准重置到"当前已落盘字节"。
/// 续传任务在 run_download 中一次性把已恢复字节写入 `downloaded`，若仍以 0
/// 为基准，首个 ≥500ms 窗口会把历史字节当成瞬时新增，速率虚高一次。
/// 降级单流/重试把下载计数清零时也必须重置，否则同理产生假尖峰。
fn reset_speed_sample(sample: &Arc<std::sync::Mutex<(Instant, u64, u64)>>, bytes: u64) {
    if let Ok(mut guard) = sample.lock() {
        *guard = (Instant::now(), bytes, 0);
    }
}

impl DownloadTask {
    pub fn status(&self) -> TaskStatus {
        let state = *self.state.lock().expect("state lock");
        let total = *self.total.lock().expect("total lock");
        let path = self.path.lock().expect("path lock").clone();
        let error = self.error.lock().expect("error lock").clone();
        let downloaded = self.downloaded.load(Ordering::Acquire);
        // M-09：滑动窗口瞬时速率。距上次采样 ≥500ms 才刷新窗口并返回新速率，
        // 否则返回缓存值——避免 download.list / UI 高频查询把窗口缩成噪声。
        let speed = {
            let mut sample = self.speed_sample.lock().expect("speed sample lock");
            let (last_t, last_bytes, cached) = *sample;
            let dt = last_t.elapsed().as_secs_f64();
            if dt >= 0.5 {
                let inst = window_speed_bps(last_bytes, downloaded, dt);
                *sample = (Instant::now(), downloaded, inst);
                inst
            } else {
                cached
            }
        };
        // 按出口聚合已交付字节：进度表键为出口 IP（空串=默认路由），
        // 值为各块字节向量。求和即该出口的累计贡献。
        let progress_guard = self.progress.lock().expect("progress lock");
        let mut per_egress_bytes: Vec<(String, u64)> = progress_guard
            .iter()
            .map(|(ip, blocks)| (ip.clone(), blocks.iter().copied().sum::<u64>()))
            .filter(|(_, bytes)| *bytes > 0)
            .collect();
        per_egress_bytes.sort_by(|a, b| b.1.cmp(&a.1));
        // 已完成块数：幂等累加保证每个块只被一个出口记入进度表，
        // 统计所有块的非零条目即已完成块数。
        let chunks_done = progress_guard
            .values()
            .flat_map(|blocks| blocks.iter())
            .filter(|&&b| b > 0)
            .count();
        drop(progress_guard);
        let chunks_total = *self.chunks_total.lock().expect("chunks_total lock");
        let egress = self.egress.lock().map(|g| g.clone()).unwrap_or_default();

        // ---- 峰值与平均（任务完成后 speed_bps=0，用户靠这两项判断加速效果）----
        let (peak_speed_bps, egress_peak, elapsed_s) = {
            let mut perf = self.perf.lock().expect("perf lock");
            let now = Instant::now();
            // 终态冻结分母：否则 avg = 字节/已运行秒数 会随界面停留时间一直下降。
            if matches!(
                state,
                TaskState::Completed | TaskState::Failed | TaskState::Canceled
            ) && perf.done_at.is_none()
            {
                perf.done_at = Some(now);
            }
            let end = perf.done_at.unwrap_or(now);
            let elapsed = end.duration_since(self.started).as_secs_f64().max(0.001);

            // 峰值走独立的 1 秒窗口（见 PEAK_WINDOW_SECS）：整块记账的阶梯
            // 曲线用 500ms 窗口会叠出超过物理带宽的假峰值。
            perf.observe(now, elapsed, downloaded, &per_egress_bytes);
            (perf.peak_bps, perf.egress_peak.clone(), elapsed)
        };
        let avg_speed_bps = (downloaded as f64 / elapsed_s) as u64;
        let per_egress_perf: Vec<(String, u64, u64, u64)> = per_egress_bytes
            .iter()
            .map(|(ip, bytes)| {
                let peak = egress_peak.get(ip).copied().unwrap_or(0);
                let avg = (*bytes as f64 / elapsed_s) as u64;
                (ip.clone(), *bytes, peak, avg)
            })
            .collect();

        let started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            .saturating_sub(self.started.elapsed().as_secs());
        TaskStatus {
            task_id: self.id.clone(),
            state,
            downloaded,
            total,
            speed_bps: speed,
            path,
            error,
            filename: self.filename.clone(),
            url: self.url.clone(),
            egress,
            per_egress_bytes,
            chunks_total,
            chunks_done,
            peak_speed_bps,
            avg_speed_bps,
            per_egress_perf,
            started_at,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

/// 任务表上限（N-23）：长生命周期服务反复创建任务时防止内存线性增长，
/// 也避免 `download.list` 响应超过协议 64 KiB 帧上限。
const MAX_TRACKED_TASKS: usize = 100;
/// 幂等表上限（N-23）：按启动时间淘汰最旧项。
const MAX_IDEMPOTENCY_ENTRIES: usize = 200;

/// M-08 / v4.56 R-01：目标占用判定（纯函数，便于无时序依赖地单测）。
///
/// - 终态任务不占用目标，同名新任务可以创建；
/// - 同 URL 的活跃任务可复用（SW 重启丢失 requestId 后继续同一下载）；
/// - 同名但不同 URL 视为冲突：两个任务会交替写同一 `.part`/`.meta`，
///   必须拒绝新任务（由 Core/Bridge 回退浏览器，浏览器会 uniquify 文件名）。
enum TargetClaim {
    Free,
    Reuse(Arc<DownloadTask>),
    Conflict,
}

fn classify_target(
    by_target: &std::collections::HashMap<String, Arc<DownloadTask>>,
    key: &str,
    url: &str,
) -> TargetClaim {
    match by_target.get(key) {
        None => TargetClaim::Free,
        Some(t) => {
            let terminal = matches!(
                t.status().state,
                TaskState::Completed | TaskState::Failed | TaskState::Canceled
            );
            if terminal {
                TargetClaim::Free
            } else if t.url == url {
                TargetClaim::Reuse(Arc::clone(t))
            } else {
                TargetClaim::Conflict
            }
        }
    }
}

/// 目标比较键。Windows 路径大小写不敏感，统一小写避免 `D:\DL` 与 `d:\dl`
/// 被当成两个目标而并发写同一个文件；实际落盘路径仍用原始大小写。
fn target_key_for(request: &DownloadRequest) -> String {
    format!(
        "{}|{}",
        request.target_dir.to_string_lossy().to_lowercase(),
        sanitize_filename(&request.filename).to_lowercase()
    )
}

/// 任务管理器：Core 持有其 Arc，通过 RPC 创建/查询/取消任务。
#[derive(Debug, Default)]
pub struct DownloadManager {
    tasks: std::sync::Mutex<Vec<Arc<DownloadTask>>>,
    /// P2-08：客户端请求 ID → 已创建任务。同一 ID 的重复 submit 直接复用，
    /// 防止扩展侧 onCreated/onChanged 重入导致同一文件被两个任务并发落盘。
    by_request: std::sync::Mutex<std::collections::HashMap<String, Arc<DownloadTask>>>,
    /// M-08：目标路径（目录 + 安全文件名）→ 活跃任务。同名文件的两个不同
    /// request_id（如 SW 重启后生成新 ID）不得并发写同一 `.part`/`.meta`，
    /// 否则字节交错损坏。终态任务由后台线程从表中移除。
    by_target:
        Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<DownloadTask>>>>,
    next_id: AtomicU64,
    /// HN-NEW-04R2：任务 ID 的启动代次前缀。扩展把在监控中的任务按 taskId
    /// 持久化在 `chrome.storage.local`，Core 重启后序列若从 0 重新开始，
    /// 新 `dl-0` 会覆盖尚未回退的旧 `dl-0` 记录。混入启动时刻（纳秒）
    /// 与 PID 保证跨进程重启唯一。
    boot: String,
}

/// HN-NEW-04R2：任务 ID = `dl-<启动代次>-<序号>`，跨 Core 重启唯一。
/// `boot` 为空（`Default` 构造，测试用）时退回旧格式，保持既有断言兼容。
fn make_task_id(boot: &str, seq: u64) -> String {
    if boot.is_empty() {
        format!("dl-{seq}")
    } else {
        format!("dl-{boot}-{seq}")
    }
}

/// 生成一次性启动代次令牌（纳秒时间戳 + PID）。
fn boot_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}{:x}", std::process::id())
}

impl DownloadManager {
    pub fn new() -> Self {
        Self {
            boot: boot_token(),
            ..Self::default()
        }
    }

    /// 提交下载任务，立即返回（后台线程执行）。不带请求 ID（无幂等保证）。
    pub fn start(&self, request: DownloadRequest, curl: String) -> anyhow::Result<Arc<DownloadTask>> {
        self.start_with_id(request, curl, None)
    }

    /// P2-08：带客户端请求 ID 的幂等提交。
    /// 同一 `request_id` 无论状态如何都返回首次创建的任务，不重复启动下载。
    pub fn start_with_id(
        &self,
        request: DownloadRequest,
        curl: String,
        request_id: Option<&str>,
    ) -> anyhow::Result<Arc<DownloadTask>> {
        if let Some(key) = request_id.filter(|s| !s.trim().is_empty()) {
            if let Some(existing) = self
                .by_request
                .lock()
                .expect("by_request lock")
                .get(key)
                .cloned()
            {
                return Ok(existing);
            }
        }
        let target_key = target_key_for(&request);
        // 先构造任务（纯本地分配，无外部副作用），再在**同一把锁持有期**内
        // 完成"检查 + 登记"。原实现先加锁检查再解锁、构造后重新加锁插入，
        // 两个近乎同时到达的同名 takeOver 可双双通过检查，各自 spawn 后
        // 交替写同一 .part/.meta；现在单临界区彻底关闭 check-then-insert 窗口。
        let seq = self.next_id.fetch_add(1, Ordering::AcqRel);
        let id = make_task_id(&self.boot, seq);
        let state = Arc::new(std::sync::Mutex::new(TaskState::Pending));
        let downloaded = Arc::new(AtomicU64::new(0));
        let total = Arc::new(std::sync::Mutex::new(request.total_bytes));
        let path = Arc::new(std::sync::Mutex::new(None));
        let error = Arc::new(std::sync::Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let progress: Arc<std::sync::Mutex<BTreeMap<String, Vec<u64>>>> =
            Arc::new(std::sync::Mutex::new(BTreeMap::new()));
        let chunks_total = Arc::new(std::sync::Mutex::new(0usize));

        // 元信息在 move request 进后台线程前先提取，供 UI 查询。
        let filename = request.filename.clone();
        let url = request.url.clone();
        // 出口列表用共享锁：预检剔除坏出口后由下载线程回写，UI 只看到参与的链路。
        let egress: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(request.egress.clone().unwrap_or_default()));

        let task = Arc::new(DownloadTask {
            id: id.clone(),
            state: Arc::clone(&state),
            downloaded: Arc::clone(&downloaded),
            total: Arc::clone(&total),
            path: Arc::clone(&path),
            error: Arc::clone(&error),
            cancel: Arc::clone(&cancel),
            started: Instant::now(),
            filename,
            url,
            egress: Arc::clone(&egress),
            progress: Arc::clone(&progress),
            chunks_total: Arc::clone(&chunks_total),
            speed_sample: Arc::new(std::sync::Mutex::new((Instant::now(), 0, 0))),
            perf: Arc::new(std::sync::Mutex::new(TaskPerf::default())),
        });
        {
            let mut by_target = self.by_target.lock().expect("by_target lock");
            match classify_target(&by_target, &target_key, &request.url) {
                TargetClaim::Reuse(existing) => return Ok(existing),
                // R-01：同名不同 URL 不能再复用，否则第二个浏览器副本被取消
                // 却拿到第一个任务的 taskId，文件内容和请求不符。直接拒绝，
                // Core/Bridge 回退浏览器原生下载（浏览器自动 uniquify 文件名）。
                TargetClaim::Conflict => {
                    return Err(anyhow::anyhow!(
                        "目标文件正由另一个下载任务占用（同名不同源）：{}",
                        request.filename
                    ));
                }
                TargetClaim::Free => {}
            }
            by_target.insert(target_key.clone(), Arc::clone(&task));
        }
        // 传 Arc 克隆进后台线程，终态时按 key 移除（仅当仍指向自己）。
        let by_target_for_thread = Arc::clone(&self.by_target);
        let target_key_for_thread = target_key.clone();

        // 后台线程执行真实下载；状态通过 Arc 共享给查询方。
        let task_for_thread = Arc::clone(&task);
        let handle = thread::spawn(move || {
            // 状态推进：任务开始执行即 Running。此前从未设置，导致
            // download.list 在整个下载期间都显示 pending（UI 恰好把 pending
            // 映射为 active 才没露馅），状态语义不准确。
            *state.lock().expect("state lock") = TaskState::Running;
            let result = run_download(
                &request,
                &curl,
                &cancel,
                &downloaded,
                &total,
                &progress,
                &chunks_total,
                &egress,
                &task_for_thread.speed_sample,
            );
            match result {
                Ok(final_path) => {
                    *path.lock().expect("path lock") = Some(final_path.to_string_lossy().to_string());
                    let final_state = if cancel.load(Ordering::Acquire) {
                        TaskState::Canceled
                    } else {
                        TaskState::Completed
                    };
                    *state.lock().expect("state lock") = final_state;
                    // 性能佐证日志：块数/总耗时/平均与峰值。用户可据此判断
                    // 「下完一块顿一下」是否已由块大小调整解决——平均越接近
                    // 峰值，说明握手开销占比越低。
                    let st = task_for_thread.status();
                    crate::log(format!(
                        "下载完成 task={} chunks={} 耗时={:.1}s 平均={:.1}MB/s 峰值={:.1}MB/s 出口={}",
                        task_for_thread.id(),
                        st.chunks_total,
                        task_for_thread.started.elapsed().as_secs_f64(),
                        st.avg_speed_bps as f64 / (1024.0 * 1024.0),
                        st.peak_speed_bps as f64 / (1024.0 * 1024.0),
                        st.per_egress_perf.len(),
                    ));
                }
                Err(e) => {
                    *error.lock().expect("error lock") = Some(e.to_string());
                    let final_state = if cancel.load(Ordering::Acquire) {
                        TaskState::Canceled
                    } else {
                        TaskState::Failed
                    };
                    *state.lock().expect("state lock") = final_state;
                }
            }
            // M-08：任务进入终态，释放"目标路径"占用。仅当表中仍指向本任务
            // 时移除，避免误删已覆盖该 key 的新任务。
            {
                let mut by_target = by_target_for_thread.lock().expect("by_target lock");
                if by_target
                    .get(&target_key_for_thread)
                    .map(|t| Arc::ptr_eq(t, &task_for_thread))
                    .unwrap_or(false)
                {
                    by_target.remove(&target_key_for_thread);
                }
            }
        });

        // 后台线程自行运行至结束；查询方通过 Arc 共享状态读取进度。
        // JoinHandle 被丢弃即detached，任务生命周期由 Core 进程统一管控。
        drop(handle);
        // N-23：任务表有上限，只淘汰终态任务，进行中的永远保留。
        {
            let mut tasks = self.tasks.lock().expect("tasks lock");
            tasks.push(Arc::clone(&task));
            if tasks.len() > MAX_TRACKED_TASKS {
                let mut excess = tasks.len() - MAX_TRACKED_TASKS;
                tasks.retain(|t| {
                    if excess == 0 {
                        return true;
                    }
                    let terminal = matches!(
                        t.status().state,
                        TaskState::Completed | TaskState::Failed | TaskState::Canceled
                    );
                    if terminal {
                        excess -= 1;
                        false
                    } else {
                        true
                    }
                });
            }
        }
        if let Some(key) = request_id.filter(|s| !s.trim().is_empty()) {
            // N-23：幂等表同样有上限，按启动时间淘汰最旧项。
            let mut m = self.by_request.lock().expect("by_request lock");
            m.insert(key.to_string(), Arc::clone(&task));
            if m.len() > MAX_IDEMPOTENCY_ENTRIES {
                // N-23：只淘汰**终态**任务。未完成的幂等项必须保留，否则同一
                // request_id 重复提交会创建新任务，两个任务并发写同一文件。
                let mut entries: Vec<(String, Instant)> = m
                    .iter()
                    .filter(|(_, v)| {
                        matches!(
                            v.status().state,
                            TaskState::Completed | TaskState::Failed | TaskState::Canceled
                        )
                    })
                    .map(|(k, v)| (k.clone(), v.started))
                    .collect();
                entries.sort_by_key(|(_, t)| *t);
                let remove_n = m.len().saturating_sub(MAX_IDEMPOTENCY_ENTRIES);
                for (k, _) in entries.into_iter().take(remove_n) {
                    m.remove(&k);
                }
            }
        }
        Ok(task)
    }

    /// P2-08：查询请求 ID 对应的既有任务（供 Core 在消费一次性令牌前判定幂等）。
    pub fn get_by_request(&self, request_id: Option<&str>) -> Option<Arc<DownloadTask>> {
        request_id
            .filter(|s| !s.trim().is_empty())
            .and_then(|key| {
                self.by_request
                    .lock()
                    .expect("by_request lock")
                    .get(key)
                    .cloned()
            })
    }

    pub fn status(&self, id: &str) -> Option<TaskStatus> {
        self.tasks
            .lock()
            .expect("tasks lock")
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.status())
    }

    /// 列出全部接管任务的实时状态（供 UI `download.list` 查询）。
    /// 返回顺序为创建顺序；UI 侧按需倒序展示最新任务在前。
    pub fn list(&self) -> Vec<TaskStatus> {
        self.tasks
            .lock()
            .expect("tasks lock")
            .iter()
            .map(|t| t.status())
            .collect()
    }

    pub fn cancel(&self, id: &str) -> bool {
        self.tasks
            .lock()
            .expect("tasks lock")
            .iter()
            .find(|t| t.id == id)
            .map(|t| {
                t.cancel();
                true
            })
            .unwrap_or(false)
    }

    /// 清除所有终态任务（完成/失败/取消），供 UI 手动清理任务列表。
    /// 同步清理 by_request / by_target 索引，避免旧任务无限累积或重名冲突。
    /// 返回清除数量。活跃任务不受影响。
    pub fn clear_completed(&self) -> usize {
        let terminal = |s: &TaskState| {
            matches!(s, TaskState::Completed | TaskState::Failed | TaskState::Canceled)
        };
        let removed_ids: std::collections::HashSet<String> = {
            let tasks = self.tasks.lock().expect("tasks lock");
            tasks
                .iter()
                .filter(|t| terminal(&t.status().state))
                .map(|t| t.id.clone())
                .collect()
        };
        if removed_ids.is_empty() {
            return 0;
        }
        {
            let mut tasks = self.tasks.lock().expect("tasks lock");
            tasks.retain(|t| !removed_ids.contains(&t.id));
        }
        {
            let mut by_request = self.by_request.lock().expect("by_request lock");
            by_request.retain(|_, t| !removed_ids.contains(&t.id));
        }
        {
            let mut by_target = self.by_target.lock().expect("by_target lock");
            by_target.retain(|_, t| !removed_ids.contains(&t.id));
        }
        removed_ids.len()
    }

    /// 清除**单条**终态任务（v4.81：任务列表支持「指定清除已完成」）。
    ///
    /// 只允许终态：活跃任务必须走 `cancel`，否则会留下一个没有句柄、
    /// 仍在后台写盘的孤儿任务。返回是否真的删掉。
    pub fn clear_one(&self, id: &str) -> bool {
        let terminal = |s: &TaskState| {
            matches!(s, TaskState::Completed | TaskState::Failed | TaskState::Canceled)
        };
        let removable = {
            let tasks = self.tasks.lock().expect("tasks lock");
            tasks
                .iter()
                .find(|t| t.id == id)
                .map(|t| terminal(&t.status().state))
                .unwrap_or(false)
        };
        if !removable {
            return false;
        }
        {
            let mut tasks = self.tasks.lock().expect("tasks lock");
            tasks.retain(|t| t.id != id);
        }
        {
            let mut by_request = self.by_request.lock().expect("by_request lock");
            by_request.retain(|_, t| t.id != id);
        }
        {
            let mut by_target = self.by_target.lock().expect("by_target lock");
            by_target.retain(|_, t| t.id != id);
        }
        true
    }
}

/// 执行真实下载：Range 探测 → 分块计划 → 并发下载 → 校验 → 原子发布。
fn run_download(
    request: &DownloadRequest,
    curl: &str,
    cancel: &Arc<AtomicBool>,
    downloaded: &Arc<AtomicU64>,
    total_out: &Arc<std::sync::Mutex<Option<u64>>>,
    progress: &Arc<std::sync::Mutex<BTreeMap<String, Vec<u64>>>>,
    chunks_total_out: &Arc<std::sync::Mutex<usize>>,
    egress_out: &Arc<std::sync::Mutex<Vec<String>>>,
    speed_sample: &Arc<std::sync::Mutex<(Instant, u64, u64)>>,
) -> anyhow::Result<PathBuf> {
    // 1) 探测（GET Range 优先，HEAD 兜底），得到最终 URL 与元信息。
    //    Cookie 按「原始 URL → 最终 URL」两次过滤，重定向不泄漏登录态。
    let ctx = http::RequestContext {
        referrer: request.referrer.clone(),
        user_agent: request.user_agent.clone(),
        cookies: request.cookies.clone(),
        headers: request.headers.clone(),
    };
    let head: HeadInfo = http::probe(
        &request.url,
        curl,
        &ctx.for_url(&request.url),
        Some(cancel.as_ref()),
    )?;
    // N-07：**发生重定向时**必须重新过策略。初始 URL 合法不代表最终 URL
    // 合法——服务端可 302 到环回/内网地址，绕过入口校验（DNS rebind 同理）。
    // 未重定向（final == 原始）时入口已校验，不重复检查，避免误伤本地夹具。
    if head.final_url != request.url {
        if let Err(reason) = crate::policy::check_url(&head.final_url) {
            return Err(anyhow::anyhow!(
                "重定向目标被安全策略拒绝: {reason}（final={}）",
                head.final_url
            ));
        }
    }
    let total = head.bytes.ok_or_else(|| {
        anyhow::anyhow!("Content-Length 缺失，降级单流尚未实现")
    })?;
    *total_out.lock().expect("total lock") = Some(total);
    let dl_ctx = ctx.for_url(&head.final_url);

    // 1.5) 坏出口剔除（预检）：一条链路不可达时，每个块都要等 curl 的 30s
    //      超时才失败，十几个块白等数分钟，最终还因块缺失整体降级单流。
    //      先用短超时 HEAD 快速探测，只剔除**确定不可达**（连接失败/超时）
    //      的出口；HEAD 被 CDN 拒绝等无法判定的情况一律保留，避免误杀。
    let mut egress = request.egress.clone().unwrap_or_default();
    if egress.len() > 1 {
        let mut alive: Vec<String> = Vec::with_capacity(egress.len());
        for ip in &egress {
            if cancel.load(Ordering::Acquire) {
                return Err(anyhow::anyhow!("下载已取消"));
            }
            match http::egress_probe(&head.final_url, curl, ip, &dl_ctx, Some(cancel.as_ref())) {
                Some(false) => {}
                _ => alive.push(ip.clone()),
            }
        }
        // 全部不可达时保留原列表：宁可让块级重试去判定，也不要把出口清空
        // （空列表意味着默认路由直连，行为会突然改变）。
        if !alive.is_empty() && alive.len() < egress.len() {
            egress = alive;
        }
    }
    *egress_out.lock().expect("egress lock") = egress.clone();

    // 2) 分块计划。并发连接数按【每出口 8】计算：
    //    双出口 16 连接，各链路独立打满（单链路单连接实测仅 ~3MB/s）。
    let egress_count = egress.len().max(1);
    let total_connections = DEFAULT_CONCURRENCY * egress_count;
    let tuning = ChunkTuning::from_env();
    if !tuning.is_default() {
        crate::log(format!(
            "分块参数被环境变量覆盖：每连接 {} 块，单块上限 {} MB",
            tuning.chunks_per_connection,
            tuning.max_chunk_bytes / (1024 * 1024)
        ));
    }
    let plan = plan_chunks_tuned(Some(total), head.supports_range, total_connections, tuning);
    let safe_name = sanitize_filename(&request.filename);
    let part_path = request.target_dir.join(format!("{safe_name}.hypernet.part"));
    let meta_path = sidecar_path(&part_path, ".hypernet.meta.json");

    // 3) 续传判定：读旧 meta，校验器一致且 .part 完整时，只重下未完成块。
    //    与 Plexo `restoreBlocks` 一致——不可验证的进度一律丢弃重下。
    let validator = Validator::new(head.etag.clone(), head.last_modified.clone());
    let mut resume_set: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut resume_progress: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    // P2-03：续传块携带的强校验器（If-Range）。弱 ETag `strong_etag()` 返回 None。
    let mut if_range: Option<String> = None;
    if let ChunkPlan::Ranged {
        chunks, chunk_size, ..
    } = &plan
    {
        if let Ok(bytes) = std::fs::read(&meta_path) {
            if let Ok(old) = serde_json::from_slice::<PartMetadata>(&bytes) {
                if old.total_bytes == total && old.final_url == head.final_url {
                    // 先用客户端校验器比对筛出候选块；含弱 ETag 时 decide_resume
                    // 直接降级，resumable_chunks 返回空，天然满足"弱 ETag 不跨会话"。
                    // v4.82（R4-06）：同时校验分块布局（chunk_size）一致，避免
                    // 两次运行出口数变化但块数巧合相同时按旧索引错位跳块。
                    let candidates: std::collections::HashSet<usize> = old
                        .resumable_chunks(
                            &validator,
                            head.supports_range,
                            chunks.len(),
                            *chunk_size,
                        )
                        .into_iter()
                        .collect();
                    let strong = old.validator.strong_etag();
                    // 有强 ETag 时追加服务端验证：探测 206 才认可续传，
                    // 200（资源已变更）直接丢弃全部候选块。
                    let server_ok = match strong {
                        Some(v) => http::if_range_matches(
                            &head.final_url,
                            curl,
                            &dl_ctx,
                            v,
                            Some(cancel.as_ref()),
                        )
                            .unwrap_or(false),
                        None => true, // 仅 Last-Modified：客户端比对已足够。
                    };
                    if !candidates.is_empty() && server_ok {
                        resume_set = candidates;
                        resume_progress = old.progress;
                        if_range = strong.map(str::to_string);
                    }
                }
            }
        }
    }
    let has_resume = !resume_set.is_empty();

    // N-01：落盘前再校验一次目标目录。RPC 校验与真正 open 之间可能被替换
    // 为 junction（TOCTOU），这里缩小窗口；canonicalize 会展开重解析点。
    if let Some(root) = &request.allowed_root {
        crate::policy::ensure_under(&request.target_dir, root)
            .map_err(|e| anyhow::anyhow!("目标目录二次校验失败: {e}"))?;
    }

    // 预分配 .hypernet.part：有续传进度时保留已落盘字节，否则清空重写。
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(!has_resume)
        .open(&part_path)
        .map_err(|e| anyhow::anyhow!("创建 .part 失败: {e}"))?;
    file.set_len(total)
        .map_err(|e| anyhow::anyhow!("预分配 .part 失败: {e}"))?;
    // 已恢复块的字节先计入进度（与本次新下载合并）。
    if has_resume {
        let resumed: u64 = resume_set.iter().map(|&i| match &plan {
            ChunkPlan::Ranged { chunks, .. } => chunks[i].len(),
            _ => 0,
        }).sum();
        downloaded.store(resumed, Ordering::Release);
        // R-07：基准同步到恢复字节，避免首窗口把历史进度当成瞬时速率。
        reset_speed_sample(speed_sample, resumed);
    }

    // 恢复意图先落盘，发布成功后清除；崩溃/取消时留下线索供续传判定。
    let intent_path = sidecar_path(&part_path, ".hypernet.intent.json");
    write_intent(&intent_path, request, &head);

    // 按出口 + 块索引记录已交付字节（Plexo savedProgress 等价物）。
    // 键为空串表示默认路由（未绑定出口）；续传时先用旧 meta 的进度初始化。
    // 进度表由 DownloadTask 持有，UI 通过 download.list 读取以展示每出口贡献。
    *progress.lock().expect("progress lock") = resume_progress;
    *chunks_total_out.lock().expect("chunks_total lock") = plan.chunk_count();
    let total_connections = DEFAULT_CONCURRENCY * egress.len().max(1);

    let ranged_ok = match plan {
        ChunkPlan::Ranged {
            chunks, chunk_size, ..
        } => {
            let validator_changed = Arc::new(AtomicBool::new(false));
            // v4.79：连接复用路径已支持多出口。
            //
            // 旧路径每块一个 curl 子进程 → 每块一次完整 DNS+TCP+TLS 握手
            //（约 1s），而 2MB 块的传输只要 0.13s，握手开销是传输的 8 倍。
            // 新路径**每个出口一个 reqwest Client**（连接池按源 IP 隔离），
            // 块间 keep-alive 复用，只有首块付握手成本；分块从共享队列竞争
            // 领取，预分配首块保证每条链路参与（对齐 FluxDown / MDM / aria2）。
            //
            // 失败即回退：任何异常都重置进度后走既有 curl 路径，保证行为不变。
            let mut fast_result: Option<Result<crate::fastpath::FastOutcome, crate::http::HttpError>> =
                None;
            if !chunks.is_empty() && crate::fastpath::pooled_enabled() {
                fast_result = Some(crate::fastpath::run_ranged_pooled(
                    &head.final_url,
                    &chunks,
                    &part_path,
                    cancel,
                    downloaded,
                    &egress,
                    progress,
                    &resume_set,
                    if_range.as_deref(),
                    &dl_ctx,
                ));
            }

            let ranged = match fast_result {
                Some(Ok(crate::fastpath::FastOutcome::Done)) => {
                    crate::log(format!(
                        "分块下载完成（连接复用路径，{} 出口）",
                        egress.len().max(1)
                    ));
                    Ok(true)
                }
                Some(Ok(crate::fastpath::FastOutcome::Partial { completed, reason })) => {
                    // 部分成功：已完成块保留，只让 curl 补剩余块。旧实现一块
                    // 失败就整体 reset，已完成字节全部作废，遇到慢 CDN 时表
                    // 现为「下载很久后突然从 0 开始」。
                    crate::log(format!(
                        "连接复用路径部分完成（{reason}），已保留 {} 块，剩余块回退 curl",
                        completed.len()
                    ));
                    for idx in &completed {
                        resume_set.insert(*idx);
                    }
                    let done_bytes: u64 = chunks
                        .iter()
                        .filter(|c| resume_set.contains(&c.index))
                        .map(|c| c.len())
                        .sum();
                    downloaded.store(done_bytes, Ordering::Release);
                    reset_speed_sample(speed_sample, done_bytes);
                    run_ranged(
                        &head.final_url,
                        curl,
                        &chunks,
                        &part_path,
                        cancel,
                        downloaded,
                        total,
                        &egress,
                        total_connections,
                        &dl_ctx,
                        progress,
                        &resume_set,
                        if_range.as_deref(),
                        &validator_changed,
                    )
                }
                other => {
                    if let Some(res) = other {
                        match &res {
                            Ok(crate::fastpath::FastOutcome::NotApplicable(why)) => {
                                crate::log(format!("连接复用路径不适用（{why}），回退 curl"));
                            }
                            Err(e) => {
                                crate::log(format!("连接复用路径失败（{e}），回退 curl"));
                            }
                            Ok(_) => {}
                        }
                        // 回退前必须重置：新路径可能已写盘并累加了字节/进度，
                        // 不重置会让 curl 路径重复计数、进度翻倍。
                        downloaded.store(0, Ordering::Release);
                        reset_speed_sample(speed_sample, 0);
                        if let Ok(mut pg) = progress.lock() {
                            pg.clear();
                        }
                    }
                    run_ranged(
                        &head.final_url,
                        curl,
                        &chunks,
                        &part_path,
                        cancel,
                        downloaded,
                        total,
                        &egress,
                        total_connections,
                        &dl_ctx,
                        progress,
                        &resume_set,
                        if_range.as_deref(),
                        &validator_changed,
                    )
                }
            };
            // 无论成败都落盘进度：取消/超时后下次只重下未完成块。
            write_progress_meta(
                &meta_path,
                &head.final_url,
                total,
                chunk_size,
                &validator,
                progress,
            );
            let mut ok = ranged?;
            if validator_changed.load(Ordering::Acquire) {
                // P2-03：续传途中服务端校验器变更。探测阶段的 If-Range 已通过，
                // 但下载期间资源被替换——重置 .part 与进度，去掉校验器后重下一次。
                // 重下使用当前 validator（本次探测的 ETag），不再带 If-Range，
                // 避免无限循环；若再次变更则走常规块失败降级单流。
                downloaded.store(0, Ordering::Release);
                reset_speed_sample(speed_sample, 0);
                *progress.lock().expect("progress lock") = BTreeMap::new();
                if let Err(e) = file.set_len(0).and_then(|_| file.set_len(total)) {
                    return Err(anyhow::anyhow!("校验器变更后重置文件失败: {e}"));
                }
                let retry = run_ranged(
                    &head.final_url,
                    curl,
                    &chunks,
                    &part_path,
                    cancel,
                    downloaded,
                    total,
                    &egress,
                    total_connections,
                    &dl_ctx,
                    progress,
                    &std::collections::HashSet::new(),
                    None,
                    &Arc::new(AtomicBool::new(false)),
                )?;
                write_progress_meta(
                    &meta_path,
                    &head.final_url,
                    total,
                    chunk_size,
                    &validator,
                    progress,
                );
                ok = retry;
            }
            if !ok {
                // 服务器对 Range 限速/封禁（如 voidtools 实测 14KB/s）：
                // 如实降级单流，重置下载计数与文件偏移后重写。
                downloaded.store(0, Ordering::Release);
                reset_speed_sample(speed_sample, 0);
                if let Err(e) = file.set_len(0).and_then(|_| file.set_len(total)) {
                    return Err(anyhow::anyhow!("降级单流时重置文件失败: {e}"));
                }
            }
            ok
        }
        ChunkPlan::SingleStream { .. } => false,
    };

    if !ranged_ok {
        // 单流进度：`.part` 此前被预分配为 total，文件大小恒等于总量，
        // 无法据此反映进度（旧实现在降级期间 `downloaded` 全程为 0，完成
        // 瞬间才跳到 100%）。这里截断为 0 让 curl 顺序追加，另起线程按
        // 实际文件大小上报进度。
        file.set_len(0)
            .map_err(|e| anyhow::anyhow!("降级单流时截断文件失败: {e}"))?;
        // 必须重新 seek 到开头（分块下载移动了文件指针，set_len 不改位置）。
        file.seek(SeekFrom::Start(0))
            .map_err(|e| anyhow::anyhow!("降级单流 seek 失败: {e}"))?;
        downloaded.store(0, Ordering::Release);
        reset_speed_sample(speed_sample, 0);
        // 分块计划的进度表在降级时已经作废；单流只有一个"块"，如实收敛块数，
        // 并把每出口贡献从零开始记录（旧实现完全不写，UI 下载页来源为空）。
        *chunks_total_out.lock().expect("chunks_total lock") = 1;
        *progress.lock().expect("progress lock") = BTreeMap::new();

        // 当前单流尝试绑定的出口（None = 默认路由，键为空串）。监控线程据此
        // 实时写 progress，UI 才能在下载过程中就看到来源与字节贡献。
        let active_bind: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let mon_stop = Arc::new(AtomicBool::new(false));
        let monitor = {
            let path = part_path.clone();
            let dl = Arc::clone(downloaded);
            let stop = Arc::clone(&mon_stop);
            let bind = Arc::clone(&active_bind);
            let pg = Arc::clone(progress);
            thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if let Ok(meta) = std::fs::metadata(&path) {
                        // 不越过 total：服务端多给字节时不让 UI 超过 100%。
                        let len = meta.len().min(total);
                        dl.store(len, Ordering::Release);
                        if let Some(ip) = bind.lock().ok().and_then(|g| g.clone()) {
                            if let Ok(mut m) = pg.lock() {
                                m.clear();
                                m.insert(ip, vec![len]);
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            })
        };

        // 单流也要避开死出口：按出口顺序逐个尝试，全部失败后直连兜底。
        // 一次失败可能已写入部分字节，故每次尝试前都截断重来。
        let mut candidates: Vec<Option<String>> = egress.iter().cloned().map(Some).collect();
        candidates.push(None);
        let mut last_err: Option<HttpError> = None;
        let mut used_bind: Option<Option<String>> = None;
        for bind in candidates {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            // 每次尝试都从零记录：失败链路的部分字节不能算作它的贡献。
            *active_bind.lock().expect("active bind lock") = bind.clone();
            if let Ok(mut m) = progress.lock() {
                m.clear();
                m.insert(bind.clone().unwrap_or_default(), vec![0]);
            }
            file.set_len(0)
                .map_err(|e| anyhow::anyhow!("单流重试前截断失败: {e}"))?;
            file.seek(SeekFrom::Start(0))
                .map_err(|e| anyhow::anyhow!("单流重试前 seek 失败: {e}"))?;
            downloaded.store(0, Ordering::Release);
            reset_speed_sample(speed_sample, 0);
            match http::download_whole_ctx(
                &head.final_url,
                &file,
                curl,
                bind.as_deref(),
                &dl_ctx,
                Some(cancel.as_ref()),
            ) {
                Ok(()) => {
                    used_bind = Some(bind);
                    last_err = None;
                    break;
                }
                Err(HttpError::Cancelled) => {
                    last_err = Some(HttpError::Cancelled);
                    break;
                }
                Err(e) => {
                    // 只有链路级失败才值得换下一条出口；HTTP 错误换链路也没用。
                    let retryable = is_link_failure(&e)
                        || matches!(&e, HttpError::CurlFailed { code: 45, .. });
                    last_err = Some(e);
                    if !retryable {
                        break;
                    }
                }
            }
        }
        mon_stop.store(true, Ordering::Release);
        let _ = monitor.join();
        if let Some(e) = last_err {
            return Err(match e {
                HttpError::Cancelled => anyhow::anyhow!("下载已取消"),
                other => anyhow::anyhow!("单流下载失败: {other}"),
            });
        }

        // 单流成功后按实际落盘字节校验：curl `--fail` 已保证完整响应，
        // 若仍与 Content-Length 不符说明服务端给了不完整内容，必须失败
        // 而不是用 set_len 补零骗过 publish 的大小校验。
        let written = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        if written != total {
            return Err(anyhow::anyhow!(
                "单流下载字节数不符: {written}/{total}（服务端响应不完整）"
            ));
        }
        // 监控线程最后 50ms 可能少采一次，完成时以真实落盘字节为准覆盖。
        // 抽成纯函数 finalize_single_stream_progress 便于单测「完成覆盖」语义，
        // 真正的互斥仍在调用点的 progress 锁上完成（monitor 与完成共用同一把锁）。
        {
            let mut m = progress.lock().expect("progress lock");
            finalize_single_stream_progress(&mut m, used_bind.as_ref().and_then(|x| x.as_deref()).unwrap_or_default(), written);
        }
        // M-02：单流可能经 candidates 的 None 兜底直连完成，或绑定了与初始
        // egress 不同的出口。把实际使用的出口回写到 egress_out，避免 UI
        // 把直连字节错误归属到最初勾选的链路（导致"未归属"被均摊进加速统计）。
        // 直连兜底 → used_bind=None → 空列表，UI 的 direct 判定据此标记为
        // "直连未加速"，不计入今日加速/峰值。
        *egress_out.lock().expect("egress lock") = used_bind.flatten().into_iter().collect();
        downloaded.store(total, Ordering::Release);
    }

    // 4) 取消则不收尾，保留 .part 与 intent 供续传。
    if cancel.load(Ordering::Acquire) {
        return Err(anyhow::anyhow!("下载已取消"));
    }

    // 5) 关闭文件句柄后原子发布（Windows 下打开的文件无法重命名）。
    //    同名冲突时尝试 name (1).ext … name (10000).ext，不删除已有文件。
    drop(file);
    let final_path = publish(&part_path, &request.target_dir, &safe_name, total)?;
    let _ = std::fs::remove_file(&intent_path);

    // 6) 发布成功后清理续传元数据：正式文件已完成，无需保留旁车进度。
    let _ = std::fs::remove_file(&meta_path);

    Ok(final_path)
}

/// 旁车文件路径：把 `.hypernet.part` 整段后缀换成指定后缀。
/// `with_extension` 只替换最后一个扩展段，会产生双重后缀，故手动拼接。
fn sidecar_path(part_path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(
        part_path
            .as_os_str()
            .to_string_lossy()
            .trim_end_matches(".hypernet.part")
            .to_owned()
            + suffix,
    )
}

/// 单流下载完成时，用「真实落盘字节」覆盖进度表（审查建议 11）。
///
/// 背景：monitor 线程每 50ms 采样一次最后一块的写入量，完成瞬间可能少采一次，
/// 导致 `per_egress_bytes` 落后于磁盘真实字节。curl `--fail` 已保证响应完整，
/// 且调用方在调用本函数前已校验落盘字节 == Content-Length，因此这里直接以
/// `written` 为准覆盖整个进度表：只保留绑定出口一条记录、值为最终落盘字节，
/// 抹去 monitor 留下的中间采样（含此前分块降级残留的多出口条目）。
///
/// 纯函数：不持锁、不做 IO；互斥由调用方在同一把 progress 锁的临界区内保证，
/// 因此 monitor 与完成不会交错写入，便于单测「完成覆盖」语义。
fn finalize_single_stream_progress(
    progress: &mut BTreeMap<String, Vec<u64>>,
    egress_ip: &str,
    written: u64,
) {
    progress.clear();
    progress.insert(egress_ip.to_string(), vec![written]);
}

/// 落盘按块 + 按出口的进度（Plexo `savedProgress.ts` 的等价物）。
/// 只记录已验证字节；写失败不阻断下载（进度丢失仅导致下次重下）。
fn write_progress_meta(
    path: &Path,
    final_url: &str,
    total: u64,
    chunk_size: u64,
    validator: &Validator,
    progress: &Arc<std::sync::Mutex<BTreeMap<String, Vec<u64>>>>,
) {
    let pg = progress.lock().expect("progress lock").clone();
    let completed: Vec<usize> = if let Some(first) = pg.values().next() {
        (0..first.len())
            .filter(|&i| pg.values().map(|c| c.get(i).copied().unwrap_or(0)).sum::<u64>() > 0)
            .collect()
    } else {
        Vec::new()
    };
    let meta = PartMetadata {
        version: 1,
        final_url: final_url.to_string(),
        total_bytes: total,
        // v4.82（R4-06）：写**实际分块布局**，不是占位常量。旧实现硬编码
        // 1 MiB，导致续传按错误块长判定完成（16 MiB 块只下了 2 MiB 也会被
        // 当成已完成跳过），布局变化时还会静默错位。
        chunk_size,
        validator: validator.clone(),
        completed,
        progress: pg,
        complete: false,
    };
    // P2-05：旁车元数据必须原子落盘，否则进程在 write 中途退出会留下
    // 半截 JSON，下次续传误判为无进度并重下。write → rename 两步提交。
    let bytes = serde_json::to_vec(&meta).unwrap_or_default();
    let tmp = path.with_extension("hypernet.meta.tmp");
    if std::fs::write(&tmp, &bytes).is_ok() {
        // Windows 下 rename 不覆盖已存在目标；先移除旧 meta。
        let _ = std::fs::remove_file(path);
        let _ = std::fs::rename(&tmp, path);
    }
}

/// 恢复意图：发布前一旦崩溃，可由 part + intent 判定未完成，避免误当正式文件。
fn write_intent(path: &Path, request: &DownloadRequest, head: &HeadInfo) {
    let value = serde_json::json!({
        "version": 1,
        "url": request.url,
        "final_url": head.final_url,
        "filename": request.filename,
        "target_dir": request.target_dir.to_string_lossy(),
        "total_bytes": head.bytes,
        "via_range": head.via_range,
        "started_ns": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    });
    let _ = std::fs::write(path, serde_json::to_vec(&value).unwrap_or_default());
}

/// 拆分主名与扩展名（隐藏文件无主名时不拆）。
fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// 同名冲突时的候选名：`stem (n).ext`，按 UTF-8 字节数截断到 255 以内。
fn candidate_name(name: &str, index: usize) -> String {
    let (stem, ext) = split_name(name);
    let suffix = format!(" ({index})");
    let budget = 255usize.saturating_sub(suffix.len() + ext.len());
    let mut out = String::new();
    for c in stem.chars() {
        if out.len() + c.len_utf8() > budget {
            break;
        }
        out.push(c);
    }
    format!("{out}{suffix}{ext}")
}

/// 原子发布：校验完整字节数后 rename 到未占用候选名。
///
/// 借鉴 Plexo `downloadFile.publish`：不先删除同名文件（避免留下空窗），
/// 而是在 rename 前检查、遇到 AlreadyExists 换下一个候选名（上限 10000）。
fn publish(part: &Path, dir: &Path, safe_name: &str, expected: u64) -> anyhow::Result<PathBuf> {
    let size = std::fs::metadata(part)
        .map_err(|e| anyhow::anyhow!("读取 .part 大小失败: {e}"))?
        .len();
    if size != expected {
        return Err(anyhow::anyhow!(
            "文件大小不匹配，拒绝发布: {size}/{expected}"
        ));
    }

    let mut candidate = dir.join(safe_name);
    for index in 0..=10_000 {
        if index > 0 {
            candidate = dir.join(candidate_name(safe_name, index));
        }
        if candidate.exists() {
            continue;
        }
        match std::fs::rename(part, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(anyhow::anyhow!("原子重命名失败: {e}")),
        }
    }
    Err(anyhow::anyhow!("10000 个候选文件名均被占用，无法发布"))
}

/// 相对速度爬行判定的中位数（Plexo `refreshStuckConnections` 的核心阈值）。
fn median_f64(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

/// 同出口中位速的 10% 以下视为爬行；只与同出口连接比较（不同链路不可比）。
fn is_crawling(speed_bps: f64, peer_speeds: &[f64]) -> bool {
    if peer_speeds.is_empty() || speed_bps <= 0.0 {
        return false;
    }
    speed_bps < median_f64(peer_speeds.to_vec()) * 0.1
}

/// 并发下载所有 Range 块；每块写入预分配文件的对应偏移。
fn run_ranged(
    url: &str,
    curl: &str,
    chunks: &[Chunk],
    part_path: &std::path::Path,
    cancel: &Arc<AtomicBool>,
    downloaded: &Arc<AtomicU64>,
    total: u64,
    egress: &[String],
    total_connections: usize,
    ctx: &RequestContext,
    progress: &Arc<std::sync::Mutex<BTreeMap<String, Vec<u64>>>>,
    resume_set: &std::collections::HashSet<usize>,
    if_range: Option<&str>,
    validator_changed: &Arc<AtomicBool>,
) -> anyhow::Result<bool> {
    // 用通道分发块索引，工作线程竞争领取（工作窃取雏形）。
    let queue: Arc<std::sync::Mutex<Vec<usize>>> = Arc::new(std::sync::Mutex::new(
        (0..chunks.len()).filter(|i| !resume_set.contains(i)).collect(),
    ));
    // 同出口速度样本与每块重试次数：爬行连接换出口，失败块最多重试两次。
    let speeds: Arc<std::sync::Mutex<Vec<(usize, f64)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let attempts: Arc<std::sync::Mutex<std::collections::HashMap<usize, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    // —— Plexo 尾块竞速 + 磁盘背压（v4.19）——
    // in_flight：当前在飞块（含竞速副本），供 hedge 决策选最慢者；
    // finished：块完成标记，竞速副本只让第一个完成者累加字节（幂等覆盖）；
    // hedges_used：每块竞速次数上限，约束重复字节；
    // avoid：某块在某出口交付失败时记下，避免竞速再走同一出口；
    // disk：磁盘落盘观察，behind 时禁止竞速（多一个请求只会多一份写入）。
    let started = Instant::now();
    let in_flight: Arc<std::sync::Mutex<Vec<HedgeAttempt>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let finished: Arc<Vec<AtomicBool>> = Arc::new(
        (0..chunks.len())
            .map(|i| AtomicBool::new(resume_set.contains(&i)))
            .collect(),
    );
    let hedges_used: Arc<std::sync::Mutex<Vec<u32>>> =
        Arc::new(std::sync::Mutex::new(vec![0; chunks.len()]));
    let avoid: Arc<std::sync::Mutex<std::collections::HashMap<usize, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    // 坏出口剔除（运行时）：某出口连续连接级失败达阈值后标记死亡，
    // 后续块不再分配给该链路，避免每块都白等 curl 的 30s 超时。
    let dead: Arc<std::sync::Mutex<Vec<bool>>> =
        Arc::new(std::sync::Mutex::new(vec![false; egress.len().max(1)]));
    let link_fails: Arc<std::sync::Mutex<Vec<u32>>> =
        Arc::new(std::sync::Mutex::new(vec![0; egress.len().max(1)]));
    let disk: Arc<std::sync::Mutex<DiskWatch>> =
        Arc::new(std::sync::Mutex::new(DiskWatch::new()));
    // 审查⑤：任一块发现服务端忽略 Range（回 200 整文件）即置位，其余
    // worker 在下一轮循环边界退出。不能按块重试——每次重试都会传输
    // 整个文件，块数 × 重试上限的全量传输不可接受。
    let range_ignored: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let policy = TailPolicy::default();
    let mut handles = Vec::new();

    // —— 按主机动态并发窗口（v4.20，设计 §3.4）——
    // 起步 2~4，连续 206 逐步提升到硬上限；429/503/403 回退并冷却。
    // worker 池仍按硬上限创建，但只有 admit() 成功才真正发请求。
    let host = http::host_of(&url).unwrap_or("").to_string();
    let gate = Arc::new(DownloadGate::new(
        host,
        total_connections.max(1),
        WINDOW_INITIAL.min(total_connections.max(1)),
    ));
    // v4.66：每出口独立并发窗口。每出口硬上限 = 总连接数/出口数（至少 2），
    // 防止弱链路被过多在飞请求拖垮；与 host gate 形成二级准入。
    let n_egress = egress.len().max(1);
    let per_egress_cap = (total_connections / n_egress).max(2);
    let egress_gates = Arc::new(EgressGateSet::new(
        n_egress,
        per_egress_cap,
        WINDOW_INITIAL.min(per_egress_cap),
    ));
    let gate_stop = Arc::new(AtomicBool::new(false));
    let ticker_gate = Arc::clone(&gate);
    let ticker_egress = Arc::clone(&egress_gates);
    let ticker_stop = Arc::clone(&gate_stop);
    let ticker = thread::spawn(move || {
        while !ticker_stop.load(Ordering::Acquire) {
            thread::sleep(WINDOW_TICK);
            ticker_gate.tick();
            ticker_egress.tick_all();
        }
    });

    // worker 数 = 每出口并发 × 出口数（总连接数）；上限仍受块数约束。
    for _ in 0..total_connections.min(chunks.len()) {
        let queue = Arc::clone(&queue);
        let gate = Arc::clone(&gate);
        let egress_gates = Arc::clone(&egress_gates);
        let cancel = Arc::clone(cancel);
        let downloaded = Arc::clone(downloaded);
        let chunks = chunks.to_vec();
        let url = url.to_string();
        let curl = curl.to_string();
        let part_path = part_path.to_path_buf();
        let egress = egress.to_vec();
        let ctx = ctx.clone();
        let speeds = Arc::clone(&speeds);
        let attempts = Arc::clone(&attempts);
        let in_flight = Arc::clone(&in_flight);
        let finished = Arc::clone(&finished);
        let hedges_used = Arc::clone(&hedges_used);
        let avoid = Arc::clone(&avoid);
        let dead = Arc::clone(&dead);
        let link_fails = Arc::clone(&link_fails);
        let disk = Arc::clone(&disk);
        let progress = Arc::clone(progress);
        let validator_changed = Arc::clone(validator_changed);
        let range_ignored = Arc::clone(&range_ignored);
        let if_range = if_range.map(str::to_string);
        // 关键：每个工作线程必须用【独立文件句柄】——try_clone/DuplicateHandle
        // 会共享文件偏移，多线程 seek 相互覆盖导致写错位置。
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part_path)
            .map_err(|e| anyhow::anyhow!("打开分块写盘句柄失败: {e}"))?;

        handles.push(thread::spawn(move || -> Result<(), HttpError> {
            // 连接在本出口上被判定爬行后 +1，下一块换到另一出口。
            let mut rotation = 0usize;
            // 当前 worker 已登记的在飞请求（竞速副本与原始请求写同一块区间）。
            // (block, slot, started_ms)：每轮请求结束即 take 消费，无需跨轮保存。
            let n_egress = egress.len().max(1);
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(HttpError::Io("已取消".into()));
                }
                // If-Range 判定资源已变更：立即停止本 worker，主线程将重置
                // .part 并从头重下，避免把"完整文件写进块偏移"的脏字节落盘。
                if validator_changed.load(Ordering::Acquire) {
                    return Err(HttpError::ValidatorChanged);
                }
                // 审查⑤：其它 worker 已确认服务端忽略 Range（回 200 整文件）：
                // 单独重试只会再传一遍整个文件，退出交由主线程统一降级单流。
                if range_ignored.load(Ordering::Acquire) {
                    return Ok(());
                }

                // 1) 取工作：优先队列中的未开始块；队列空则尝试尾块竞速。
                let next = {
                    let mut q = queue.lock().expect("queue lock");
                    if q.is_empty() { None } else { Some(q.remove(0)) }
                };
                let (idx, is_hedge) = match next {
                    Some(i) => (i, false),
                    None => {
                        // 队列空：对最慢的在飞块发起一次竞速（Plexo hedge），
                        // 有界等待避免所有 worker 同时退出导致尾块无人加速。
                        let mut picked = None;
                        for _ in 0..5 {
                            let now_ms = started.elapsed().as_millis() as u64;
                            let (writing, held) = {
                                let fl = in_flight.lock().expect("in_flight lock");
                                let writing = fl.len();
                                let held = fl
                                    .iter()
                                    .filter(|a| now_ms.saturating_sub(a.started_ms) >= SLOW_BLOCK_MS)
                                    .count();
                                (writing, held)
                            };
                            {
                                let mut dw = disk.lock().expect("disk lock");
                                dw.sample(now_ms, writing, held);
                            }
                            let disk_behind = {
                                let dw = disk.lock().expect("disk lock");
                                dw.reading() == crate::scheduler::DiskReading::Behind
                                    && dw.lasted_ms(crate::scheduler::DiskReading::Behind, now_ms)
                                        >= DISK_PATIENCE_MS
                            };
                            let snapshots = {
                                let fl = in_flight.lock().expect("in_flight lock");
                                let done: Vec<bool> =
                                    finished.iter().map(|f| f.load(Ordering::Acquire)).collect();
                                let used = hedges_used.lock().expect("hedges_used lock").clone();
                                let sp = speeds.lock().expect("speeds lock").clone();
                                let av = avoid.lock().expect("avoid lock").clone();
                                (fl.clone(), done, used, sp, av)
                            };
                            let (fl, done, used, sp, av) = snapshots;
                            let speed_of = |slot: usize| -> f64 {
                                median_f64(
                                    sp.iter()
                                        .filter(|(s, _)| *s == slot)
                                        .map(|(_, v)| *v)
                                        .collect(),
                                )
                            };
                            // 竞速出口换一条链路：避免与持有者走同一物理网卡。
                            // 只在存活出口中挑，避免竞速也落到已判死的链路上。
                            let live = {
                                let d = dead.lock().expect("dead lock");
                                (0..n_egress).filter(|&i| !d[i]).collect::<Vec<usize>>()
                            };
                            let requester_slot =
                                pick_weighted_slot(&live, n_egress, &egress_speeds(&sp, n_egress), rotation + 1);
                            if let Some(t) = hedge_target(
                                now_ms,
                                &fl,
                                &done,
                                &used,
                                |b| av.get(&b).copied(),
                                requester_slot,
                                speed_of(requester_slot),
                                speed_of,
                                &policy,
                                disk_behind,
                            ) {
                                let mut hu = hedges_used.lock().expect("hedges_used lock");
                                if hu[t] < policy.max_hedges_per_block {
                                    hu[t] += 1;
                                    picked = Some(t);
                                }
                            }
                            if picked.is_some()
                                || in_flight.lock().expect("in_flight lock").is_empty()
                            {
                                break;
                            }
                            if cancel.load(Ordering::Acquire) {
                                return Err(HttpError::Io("已取消".into()));
                            }
                            thread::sleep(std::time::Duration::from_millis(200));
                        }
                        match picked {
                            Some(i) => (i, true),
                            None => break,
                        }
                    }
                };

                let chunk = &chunks[idx];
                // 出口选择：在存活出口中轮转。已判死的链路不再分配块，
                // 否则每块都要白等 curl 的 30s 超时（WLAN 断开的实测场景）。
                let (slot, bind_owned) = if egress.is_empty() {
                    (0usize, None)
                } else {
                    let live = {
                        let d = dead.lock().expect("dead lock");
                        (0..n_egress).filter(|&i| !d[i]).collect::<Vec<usize>>()
                    };
                    // v4.66：按近期实测吞吐加权分配分块，弱链路保底参与。
                    let weights = egress_speeds(&speeds.lock().expect("speeds lock"), n_egress);
                    let s = pick_weighted_slot(
                        &live,
                        n_egress,
                        &weights,
                        if is_hedge { rotation + 1 } else { idx + rotation },
                    );
                    (s, Some(egress[s].clone()))
                };
                let bind = bind_owned.as_deref();
                // seek 在拿配额之前完成：避免 seek 失败时泄漏已申请的窗口配额。
                file.seek(SeekFrom::Start(chunk.start))
                    .map_err(|e| HttpError::Io(e.to_string()))?;
                // 准入：先按主机、再按出口两级窗口。出口窗口冷却时阻塞等待，
                // 由 ticker 推进后唤醒；任一级取消都要归还已拿到的配额。
                if !gate.admit(&cancel) {
                    return Err(HttpError::Io("已取消".into()));
                }
                if !egress_gates.admit(slot, &cancel) {
                    gate.release();
                    return Err(HttpError::Io("已取消".into()));
                }
                let req_started_ms = started.elapsed().as_millis() as u64;
                in_flight.lock().expect("in_flight lock").push(HedgeAttempt {
                    block: idx,
                    egress: slot,
                    started_ms: req_started_ms,
                    remaining_bytes: chunk.len(),
                });
                let mine = (idx, slot, req_started_ms);

                let t0 = Instant::now();
                let result = http::download_chunk_ctx(
                    &url,
                    chunk,
                    &file,
                    &curl,
                    bind,
                    &ctx,
                    if_range.as_deref(),
                    // N-06：取消时立即 kill 在飞 curl，而不是等它跑完 30s。
                    Some(cancel.as_ref()),
                );
                let elapsed = t0.elapsed();

                // P2-03：任一块发现 If-Range 不匹配即置全局标记，所有 worker
                // 在下一轮循环边界停止；主线程 join 后重置文件从头重下。
                if matches!(result, Err(HttpError::ValidatorChanged)) {
                    validator_changed.store(true, Ordering::Release);
                }
                // 审查⑤：同理，任一块发现服务端忽略 Range 即置全局标记。
                if matches!(result, Err(HttpError::RangeIgnored(_))) {
                    range_ignored.store(true, Ordering::Release);
                }
                // 窗口反馈：206 积累提升证据；429/503/403 回退并冷却。
                let signal = match &result {
                    Ok(()) => FlowSignal::PartialContent,
                    Err(e) => flow_signal_from_error(e),
                };
                gate.signal(signal, WINDOW_COOLDOWN_TICKS);
                gate.release();
                // v4.66：出口级窗口同步反馈与归还配额。
                egress_gates.signal(slot, signal, WINDOW_COOLDOWN_TICKS);
                egress_gates.release(slot);

                // 请求结束即移出在飞表（无论成败）。
                {
                    let (b, s, t) = mine;
                    let mut fl = in_flight.lock().expect("in_flight lock");
                    if let Some(p) = fl
                        .iter()
                        .position(|a| a.block == b && a.egress == s && a.started_ms == t)
                    {
                        fl.remove(p);
                    }
                }

                match result {
                    Ok(()) => {
                        let now_ms = started.elapsed().as_millis() as u64;
                        disk.lock().expect("disk lock").landed(now_ms);
                        let speed = chunk.len() as f64 / elapsed.as_secs_f64().max(0.001);
                        let peers: Vec<f64> = {
                            let samples = speeds.lock().expect("speeds lock");
                            samples
                                .iter()
                                .filter(|(i, _)| *i == slot)
                                .map(|(_, v)| *v)
                                .collect()
                        };
                        // Plexo `refreshStuckConnections`：块耗时跨过 warmup+持续窗口，
                        // 且速度低于同出口中位速 10% 时，当前连接被视为爬行。
                        if elapsed.as_millis() >= SLOW_BLOCK_MS as u128 && is_crawling(speed, &peers)
                        {
                            rotation = rotation.wrapping_add(1);
                        }
                        speeds
                            .lock()
                            .expect("speeds lock")
                            .push((slot, speed));
                        // 幂等累加：竞速副本写同一块，只有第一个完成者计入字节数。
                        if !finished[idx].swap(true, Ordering::AcqRel) {
                            downloaded.fetch_add(chunk.len(), Ordering::AcqRel);
                            attempts.lock().expect("attempts lock").remove(&idx);
                            // 按出口 + 块记录已验证字节，供下次续传跳过完整块。
                            let ip = bind.unwrap_or("").to_string();
                            let mut pg = progress.lock().expect("progress lock");
                            let column = pg.entry(ip).or_insert_with(|| vec![0; chunks.len()]);
                            if idx < column.len() {
                                column[idx] = column[idx].saturating_add(chunk.len());
                            }
                        }
                    }
                    Err(e) => {
                        // 校验器变更不属于可重试的块级失败：不换出口、不重试，
                        // 立即退出交给主线程作废整个 .part。
                        // 取消同理：curl 已被 kill，重试无意义（N-06）。
                        // 审查⑤：服务端忽略 Range 同理——重试只会再传整个文件，
                        // 立即退出交给主线程降级单流。
                        if matches!(
                            e,
                            HttpError::ValidatorChanged
                                | HttpError::Cancelled
                                | HttpError::RangeIgnored(_)
                        ) {
                            return Err(e);
                        }
                        // 竞速副本失败不影响原始持有者；原始块已被竞速成功则视为完成。
                        if is_hedge || finished[idx].load(Ordering::Acquire) {
                            continue;
                        }
                        avoid.lock().expect("avoid lock").insert(idx, slot);
                        // 连接级失败（超时/连不上/域名解析失败）说明该出口
                        // 链路有问题：累计到阈值即判死，后续块不再分配给
                        // 它。HTTP 层错误（4xx/5xx）不计——那是资源的问题，
                        // 换出口也没用，不该把链路判死。
                        if is_link_failure(&e) && !egress.is_empty() {
                            let mut fc = link_fails.lock().expect("link_fails lock");
                            if slot < fc.len() {
                                fc[slot] = fc[slot].saturating_add(1);
                                if fc[slot] >= EGRESS_DEAD_AFTER {
                                    let mut d = dead.lock().expect("dead lock");
                                    if slot < d.len() {
                                        d[slot] = true;
                                    }
                                }
                            }
                        }
                        let tries = {
                            let mut map = attempts.lock().expect("attempts lock");
                            let n = map.entry(idx).or_insert(0);
                            *n += 1;
                            *n
                        };
                        rotation = rotation.wrapping_add(1);
                        if tries >= MAX_CHUNK_ATTEMPTS {
                            return Err(e);
                        }
                        // 关键：把失败的块放回队列，交给（已换到的）存活出口
                        // 重试。旧实现失败后直接丢弃该块——队列里再没有它，
                        // 收尾时 downloaded < total 即整体降级单流，这正是
                        // 「49 块只完成 39 块、176MB 退化为单连接」的根因。
                        queue.lock().expect("queue lock").push(idx);
                        thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
            Ok(())
        }));
    }

    // 收集结果：块失败不直接报错，而是标记需降级单流（设计 §3.4
    // 「一致性/Range 不可靠即降级」）。其余线程继续跑完再统一判断。
    //
    // 关键顺序：join 期间 ticker 必须仍在运行。冷却中的 worker 正阻塞在
    // gate.admit()，而 admit() 只靠 ticker 推进冷却才能被唤醒；若先停 ticker
    // 再 join，任务会永久挂起（曾因顺序颠倒引入死锁）。
    let mut had_failure = false;
    for h in handles {
        match h.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                had_failure = true;
                // 记录首个失败原因供诊断（不阻断降级）。
                let _ = e;
            }
            Err(_) => had_failure = true,
        }
    }

    // worker 全部退出后才停 ticker（顺序不可颠倒，见上）。
    gate_stop.store(true, Ordering::Release);
    let _ = ticker.join();

    if cancel.load(Ordering::Acquire) {
        return Err(anyhow::anyhow!("下载已取消"));
    }

    // 交叉校验：实际写入字节数必须与总大小一致，否则降级。
    let ok = !had_failure && downloaded.load(Ordering::Acquire) >= total;
    Ok(ok)
}

/// 在存活出口集合中按轮转索引选择；集合为空（全部判死）时退回全部出口，
/// 让块级重试去判定，而不是直接失败。
fn pick_live_slot(live: &[usize], n_egress: usize, index: usize) -> usize {
    let n = n_egress.max(1);
    if live.is_empty() {
        return index % n;
    }
    live[index % live.len()]
}

/// v4.66：按每出口近期实测吞吐加权选择分块出口。
///
/// `weights[slot]` 是该出口的近期中位速度（字节/秒），无样本或为 0 时用
/// `FLOOR_WEIGHT` 保底——弱链路仍参与，但不会被分到与强链路相当的任务量。
/// 采用确定性加权轮转（按权重份额累积 + `index` 取模），不引入跨线程可变
/// 状态，便于单测与复现。
fn pick_weighted_slot(live: &[usize], n_egress: usize, weights: &[f64], index: usize) -> usize {
    const FLOOR_WEIGHT: f64 = 1.0;
    if live.is_empty() {
        return pick_live_slot(live, n_egress, index);
    }
    let w: Vec<f64> = live
        .iter()
        .map(|&slot| {
            weights
                .get(slot)
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(FLOOR_WEIGHT)
                .max(FLOOR_WEIGHT)
        })
        .collect();
    let total: f64 = w.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return pick_live_slot(live, n_egress, index);
    }
    // 以最大权重为刻度把份额量化为整数槽位，保证确定性且不用浮点比较。
    let scale = w.iter().cloned().fold(0.0, f64::max).max(FLOOR_WEIGHT);
    let slots: Vec<u32> = w
        .iter()
        .map(|x| ((x / scale) * 1024.0).round().max(1.0) as u32)
        .collect();
    let total_slots: u32 = slots.iter().sum();
    // 用质数跨步把递增的 index 映射到权重区间：避免 total_slots 与步进值
    // 存在公约数时只命中少数出口（等权 + 按 1 步进会全落在第一个出口）。
    const STRIDE: u64 = 7919;
    let target = (index as u64).wrapping_mul(STRIDE) % total_slots as u64;
    let target = target as u32;
    let mut acc = 0u32;
    for (i, &count) in slots.iter().enumerate() {
        acc += count;
        if target < acc {
            return live[i];
        }
    }
    *live.last().expect("live 非空")
}

/// 由每块的速度样本聚合出每个出口的近期中位速度，供加权分配使用。
fn egress_speeds(samples: &[(usize, f64)], n_egress: usize) -> Vec<f64> {
    let mut out = vec![0.0f64; n_egress];
    for slot in 0..n_egress {
        let v: Vec<f64> = samples
            .iter()
            .filter(|(s, _)| *s == slot)
            .map(|(_, v)| *v)
            .collect();
        if !v.is_empty() {
            out[slot] = median_f64(v);
        }
    }
    out
}

/// 是否属于「出口链路」级失败（用于坏出口剔除）。
///
/// 只有连接层面不可达才算链路问题：6=域名解析失败、7=连接失败、以及
/// **连接阶段**超时（28 且 stderr 表明没连上）。传输过程中因服务端慢而
/// 超时（stderr 带 `bytes received`）不算——那是资源的问题，换链路也一样，
/// 把出口判死反而会误杀健康链路（python.org 这类慢站点实测会触发）。
fn is_link_failure(e: &HttpError) -> bool {
    match e {
        HttpError::CurlFailed { code, stderr } => match code {
            6 | 7 => true,
            28 => {
                let s = stderr.to_ascii_lowercase();
                s.contains("failed to connect")
                    || s.contains("connection timed out")
                    || s.contains("could not resolve")
            }
            _ => false,
        },
        _ => false,
    }
}

/// 按块索引轮转选择出口（多网卡聚合的核心分配逻辑）。
///
/// 纯函数便于单测；SWRR 权重语义由 Core 侧出口列表的排列顺序体现，
/// 引擎侧只做确定性轮转。块粒度的轮转让单块失败天然切换出口重试。
pub fn pick_egress<'a>(egress: &'a [String], index: usize) -> Option<&'a str> {
    if egress.is_empty() {
        return None;
    }
    Some(egress[index % egress.len()].as_str())
}

/// 清洗文件名：去除路径分隔符与 Windows 非法字符。
fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "download.bin".to_string());
    base.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/' => '_',
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {

    #[test]
    fn weighted_chunk_pick_favors_faster_egress() {
        // v4.66：80MB/s 与 15MB/s 的出口，快链路应拿到约 5/6 的分块。
        let live = vec![0usize, 1usize];
        let weights = vec![80_000_000.0, 15_000_000.0];
        let mut counts = [0usize; 2];
        for i in 0..6000 {
            let slot = pick_weighted_slot(&live, 2, &weights, i);
            counts[slot] += 1;
        }
        let ratio = counts[0] as f64 / 6000.0;
        assert!(ratio > 0.7 && ratio < 0.9, "快出口份额应约 84%，实际 {ratio}");
        assert!(counts[1] > 0, "弱链路必须保底参与，不能被饿死");
    }

    #[test]
    fn weighted_chunk_pick_falls_back_when_no_samples() {
        // 无速度样本时三个出口保底等权，不能全部分给一个出口。
        let live = vec![0usize, 1usize, 2usize];
        let weights = vec![0.0; 3];
        let mut counts = [0usize; 3];
        for i in 0..3000 {
            counts[pick_weighted_slot(&live, 3, &weights, i)] += 1;
        }
        for c in counts {
            assert!(c > 800, "等权保底时每个出口都应分到约 1/3，实际 {counts:?}");
        }
    }

    #[test]
    fn weighted_chunk_pick_skips_dead_and_handles_empty() {
        let live = vec![2usize];
        assert_eq!(pick_weighted_slot(&live, 3, &[10.0, 20.0, 30.0], 7), 2);
        assert_eq!(pick_weighted_slot(&[], 3, &[1.0, 1.0, 1.0], 4), 1);
    }

    #[test]
    fn egress_speeds_aggregates_median_per_slot() {
        let samples = vec![(0usize, 100.0), (0usize, 200.0), (0usize, 300.0), (1usize, 50.0)];
        let speeds = egress_speeds(&samples, 3);
        assert_eq!(speeds[0], 200.0, "应取中位而非均值");
        assert_eq!(speeds[1], 50.0);
        assert_eq!(speeds[2], 0.0, "无样本出口为 0，由 pick 保底");
    }
    use super::*;

    /// 审查建议 11：单流完成时以落盘字节覆盖进度，抹去 monitor 的中间采样
    /// 与分块降级残留的多出口条目，只保留实际绑定出口一条最终值。
    #[test]
    fn finalize_single_stream_progress_overwrites_monitor_samples() {
        let mut pg = BTreeMap::new();
        // monitor 留下的多出口中间采样（含分块降级前的旧出口）。
        pg.insert("192.168.1.2".to_string(), vec![1024, 2048, 4096]);
        pg.insert("10.0.0.5".to_string(), vec![512]);
        finalize_single_stream_progress(&mut pg, "192.168.1.2", 8192);
        assert_eq!(pg.len(), 1, "完成覆盖后只应保留绑定出口一条记录");
        let only = pg.get("192.168.1.2").expect("绑定出口应存在");
        assert_eq!(only.len(), 1, "覆盖后每个出口只保留一个最终值");
        assert_eq!(only[0], 8192, "值必须等于落盘字节，而非 monitor 最后一次采样");
        assert!(!pg.contains_key("10.0.0.5"), "旧出口残留必须被清除");
    }

    /// 直连（空出口 IP）也必须以落盘字节覆盖，键为空串表示直连未加速。
    #[test]
    fn finalize_single_stream_progress_direct_connection() {
        let mut pg = BTreeMap::new();
        pg.insert("".to_string(), vec![100]);
        pg.insert("192.168.1.2".to_string(), vec![999]);
        finalize_single_stream_progress(&mut pg, "", 4096);
        assert_eq!(pg.len(), 1, "直连覆盖后只保留空串键");
        assert_eq!(pg.get(""), Some(&vec![4096u64]), "值必须等于落盘字节");
        assert!(!pg.contains_key("192.168.1.2"));
    }

    /// 坏出口剔除：死出口被跳过，剩余链路按轮转分担。
    #[test]
    fn live_slot_skips_dead_egress() {
        // 两个出口都活：与旧行为一致（0/1 交替）。
        assert_eq!(pick_live_slot(&[0, 1], 2, 0), 0);
        assert_eq!(pick_live_slot(&[0, 1], 2, 1), 1);
        // 出口 1 判死：所有索引都落到出口 0，不再白等超时。
        assert_eq!(pick_live_slot(&[0], 2, 0), 0);
        assert_eq!(pick_live_slot(&[0], 2, 1), 0);
        assert_eq!(pick_live_slot(&[0], 2, 7), 0);
        // 全部判死：退回全部出口（交给块级重试判定，而不是直接失败）。
        assert_eq!(pick_live_slot(&[], 2, 3), 1);
        // 无出口配置（直连）：恒为 0。
        assert_eq!(pick_live_slot(&[], 0, 5), 0);
    }

    /// 只有连接级失败才算链路故障；HTTP 层错误与「服务端慢导致的超时」
    /// 都不得把出口判死（否则慢站点会误杀健康链路）。
    #[test]
    fn link_failure_only_counts_connection_errors() {
        let e = |code: i32, stderr: &str| HttpError::CurlFailed {
            code,
            stderr: stderr.to_string(),
        };
        for code in [6, 7] {
            assert!(is_link_failure(&e(code, "")), "curl {code} 应视为链路失败");
        }
        // 连接阶段超时（curl 的典型措辞）。
        assert!(is_link_failure(&e(
            28,
            "curl: (28) Failed to connect to host port 443 after 3001 ms: Timeout was reached"
        )));
        assert!(is_link_failure(&e(28, "curl: (28) Connection timed out after 3001 ms")));
        // 传输阶段超时：服务端慢，链路是通的。
        assert!(!is_link_failure(&e(
            28,
            "curl: (28) Operation timed out after 30001 milliseconds with 1048576 bytes received"
        )));
        assert!(!is_link_failure(&e(28, "")));
        for code in [0, 22, 45, 52, 56] {
            assert!(!is_link_failure(&e(code, "")), "curl {code} 不应把出口判死");
        }
        assert!(!is_link_failure(&HttpError::Cancelled));
        assert!(!is_link_failure(&HttpError::ValidatorChanged));
    }

    #[test]
    fn egress_rotation_is_deterministic_round_robin() {
        let egress = vec!["192.168.1.2".to_string(), "10.0.0.5".to_string()];
        assert_eq!(pick_egress(&egress, 0), Some("192.168.1.2"));
        assert_eq!(pick_egress(&egress, 1), Some("10.0.0.5"));
        assert_eq!(pick_egress(&egress, 2), Some("192.168.1.2"));
        // 空列表 = 直连。
        assert_eq!(pick_egress(&[], 0), None);
    }

    #[test]
    fn sanitize_removes_path_and_illegal_chars() {
        assert_eq!(
            sanitize_filename("C:\\foo\\bar:baz?.exe"),
            "bar_baz_.exe"
        );
        assert_eq!(sanitize_filename(""), "download.bin");
    }

    #[test]
    fn p2_08_request_id_is_idempotent() {
        let dir = std::env::temp_dir();
        let mgr = DownloadManager::new();
        let req = |name: &str| DownloadRequest {
            url: "http://127.0.0.1:1/x".into(),
            filename: name.into(),
            target_dir: dir.clone(),
            total_bytes: Some(100),
            ..Default::default()
        };
        let first = mgr
            .start_with_id(req("p2-08-a.bin"), "curl.exe".into(), Some("rq-1"))
            .expect("first");
        let dup = mgr
            .start_with_id(req("p2-08-a.bin"), "curl.exe".into(), Some("rq-1"))
            .expect("duplicate");
        // 不同文件名 = 不同下载目标，必须新建任务（M-08 的目标冲突只针对同名）。
        let other = mgr
            .start_with_id(req("p2-08-b.bin"), "curl.exe".into(), Some("rq-2"))
            .expect("other");
        assert_eq!(first.id(), dup.id(), "同一 request_id 必须返回同一任务");
        assert_ne!(first.id(), other.id(), "不同目标必须新建任务");
        assert_eq!(
            mgr.get_by_request(Some("rq-1")).map(|t| t.id().to_string()),
            Some(first.id().to_string())
        );
        assert!(mgr.get_by_request(Some("missing")).is_none());
        assert!(mgr.get_by_request(None).is_none());
        // 空 ID 不参与幂等，不同目标两次调用应得到不同任务。
        let a = mgr.start_with_id(req("p2-08-c.bin"), "curl.exe".into(), Some("  ")).expect("blank a");
        let b = mgr.start_with_id(req("p2-08-d.bin"), "curl.exe".into(), Some("  ")).expect("blank b");
        assert_ne!(a.id(), b.id());
    }

    #[test]
    fn task_status_reports_speed() {
        let dir = std::env::temp_dir();
        let mgr = DownloadManager::new();
        let task = mgr
            .start(
                DownloadRequest {
                    url: "http://127.0.0.1:1/x".into(),
                    filename: "x.bin".into(),
                    target_dir: dir,
                    total_bytes: Some(100),
                    egress: None,
                    referrer: None,
                    ..Default::default()
                },
                "curl.exe".into(),
            )
            .expect("start");
        // 立即查询不应 panic；状态为 Pending 或 Running 或已失败均可。
        let status = task.status();
        assert!(status.total.is_some());
    }

    /// 峰值必须有值（首次采样用「开始至今」窗口），且平均在终态后冻结。
    ///
    /// 这两条各对应一个真实缺陷：
    /// 1) `last_at` 初始 None + `dt >= 0.5` 判据 → dt 恒为 0，峰值永远是 0，
    ///    UI 只能显示 "—"；
    /// 2) avg 用 `started.elapsed()` 做分母 → 任务完成后界面停留越久平均值越小。
    #[test]
    fn peak_recorded_on_first_sample_and_avg_frozen_after_terminal() {
        let downloaded = Arc::new(AtomicU64::new(0));
        let state = Arc::new(std::sync::Mutex::new(TaskState::Running));
        let progress = Arc::new(std::sync::Mutex::new(BTreeMap::<String, Vec<u64>>::new()));
        let task = Arc::new(DownloadTask {
            id: "dl-perf".into(),
            state: Arc::clone(&state),
            downloaded: Arc::clone(&downloaded),
            total: Arc::new(std::sync::Mutex::new(Some(4_000_000))),
            path: Arc::new(std::sync::Mutex::new(None)),
            error: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
            started: std::time::Instant::now(),
            filename: "p.bin".into(),
            url: "https://example.com/p.bin".into(),
            egress: Arc::new(std::sync::Mutex::new(vec!["10.0.0.2".into()])),
            progress: Arc::clone(&progress),
            chunks_total: Arc::new(std::sync::Mutex::new(4)),
            speed_sample: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0, 0))),
            perf: Arc::new(std::sync::Mutex::new(TaskPerf::default())),
        });

        // 模拟已下载 2 MB（分布在一个出口），并让窗口跨过 1 秒峰值窗口。
        downloaded.store(2_000_000, Ordering::Release);
        progress
            .lock()
            .unwrap()
            .insert("10.0.0.2".into(), vec![2_000_000, 0, 0, 0]);
        std::thread::sleep(std::time::Duration::from_millis(1100));

        let s1 = task.status();
        assert!(
            s1.peak_speed_bps > 0,
            "跨过一个峰值窗口后应给出峰值（旧实现的 None+dt>=0.5 死锁会得到 0）"
        );
        assert!(
            s1.per_egress_perf[0].2 > 0,
            "每出口峰值也应被记录，否则链路表格显示 —"
        );
        let avg_before = s1.avg_speed_bps;
        assert!(avg_before > 0);

        // 转终态：平均值必须冻结，不再随时间下降。
        *state.lock().unwrap() = TaskState::Completed;
        let s2 = task.status();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let s3 = task.status();
        assert_eq!(
            s2.avg_speed_bps, s3.avg_speed_bps,
            "终态后平均速度必须冻结（旧实现分母随 elapsed 增长而持续下降）"
        );
        // 终态时刻比首次采样略晚，分母稍大，均值允许极小的自然回落。
        assert!(
            s3.avg_speed_bps <= avg_before,
            "平均值不能因界面停留而反向增长"
        );
        assert!(s3.peak_speed_bps >= s3.avg_speed_bps, "峰值不应低于平均");
    }

    #[test]
    fn peak_window_is_one_second_not_chunk_staircase() {
        // v4.81：curl 回退整块记账 → 字节阶梯。旧实现用 500ms 窗口取峰值，
        // 1 秒内落地的 27MB 会被记成 27MB/0.5s = 54MB/s，超过 300Mbps 链路
        // 的物理上限（37.5 MB/s），界面因此显示过 55 MB/s 的假峰值。
        use std::time::{Duration, Instant};
        const MB: u64 = 1024 * 1024;
        let t0 = Instant::now();
        let mut perf = TaskPerf::default();

        // 首次只是建基线
        perf.observe(t0, 0.001, 0, &[]);
        assert_eq!(perf.peak_bps, 0, "没有区间就不该有峰值");

        // 前 0.5s 无字节落地（块还在下），0.5s 时仍为 0
        perf.observe(t0 + Duration::from_millis(500), 0.5, 0, &[]);
        // 1.0s 时两块连续落地共 27MB（阶梯跳变）
        perf.observe(
            t0 + Duration::from_millis(1000),
            1.0,
            27 * MB,
            &[("10.0.0.2".to_string(), 27 * MB)],
        );

        assert_eq!(
            perf.peak_bps,
            27 * MB,
            "1 秒窗口应记 27MB/s；若记成 54MB/s 说明又退回了 0.5s 窗口"
        );
        assert_eq!(
            perf.egress_peak.get("10.0.0.2").copied(),
            Some(27 * MB),
            "每出口峰值同口径"
        );

        // 下一窗口静默：峰值保持，不因停滞而回落
        perf.observe(
            t0 + Duration::from_millis(2000),
            2.0,
            27 * MB,
            &[("10.0.0.2".to_string(), 27 * MB)],
        );
        assert_eq!(perf.peak_bps, 27 * MB, "峰值是历史最大，不能回落");
    }

    #[test]
    fn m09_window_speed_is_instant_not_lifetime_average() {
        // M-09：窗口速率按字节差算——停滞时归零，而非生命周期均值缓慢衰减。
        assert_eq!(window_speed_bps(0, 1_000_000, 1.0), 1_000_000);
        // 停滞：字节未增 → 0（生命周期均值此时仍为正，正是被修的缺陷）。
        assert_eq!(window_speed_bps(1_000_000, 1_000_000, 1.0), 0);
        // 回退（文件被截断重试）不得产生负速率。
        assert_eq!(window_speed_bps(1_000_000, 500_000, 1.0), 0);
        assert_eq!(window_speed_bps(100, 200, 0.0), 0, "零时间窗不产生除零");
    }

    #[test]
    fn m08_classify_target_claims_url_and_terminal() {
        // M-08 / R-01：纯函数语义——同 URL 活跃任务复用，终态不占用，
        // 同名不同 URL 判冲突（不能让第二个请求复用错误任务）。
        use std::collections::HashMap;
        let mk = |state: TaskState, url: &str| {
            Arc::new(DownloadTask {
                id: "dl-x".into(),
                state: Arc::new(std::sync::Mutex::new(state)),
                downloaded: Arc::new(AtomicU64::new(0)),
                total: Arc::new(std::sync::Mutex::new(None)),
                path: Arc::new(std::sync::Mutex::new(None)),
                error: Arc::new(std::sync::Mutex::new(None)),
                cancel: Arc::new(AtomicBool::new(false)),
                started: std::time::Instant::now(),
                filename: "same.bin".into(),
                url: url.into(),
                egress: Arc::new(std::sync::Mutex::new(Vec::new())),
                progress: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
                chunks_total: Arc::new(std::sync::Mutex::new(0)),
                speed_sample: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0, 0))),
                perf: Arc::new(std::sync::Mutex::new(TaskPerf::default())),
            })
        };
        let mut map: HashMap<String, Arc<DownloadTask>> = HashMap::new();
        let pending = mk(TaskState::Pending, "http://example/x");
        map.insert("dir|same.bin".into(), Arc::clone(&pending));
        match classify_target(&map, "dir|same.bin", "http://example/x") {
            TargetClaim::Reuse(t) => assert!(Arc::ptr_eq(&t, &pending)),
            _ => panic!("同 URL 活跃任务应被复用"),
        }
        // 同名不同源：冲突，禁止复用（R-01）。
        assert!(matches!(
            classify_target(&map, "dir|same.bin", "http://other/y"),
            TargetClaim::Conflict
        ));
        assert!(matches!(
            classify_target(&map, "dir|other.bin", "http://example/x"),
            TargetClaim::Free
        ));
        // 终态任务不占用目标，同名新任务可以创建。
        map.insert("dir|same.bin".into(), mk(TaskState::Completed, "http://example/x"));
        assert!(matches!(
            classify_target(&map, "dir|same.bin", "http://example/x"),
            TargetClaim::Free
        ));
    }

    /// HN-NEW-04R2：两个 Core 实例（模拟重启）生成的启动代次与任务 ID 必须不同，
    /// 否则扩展的持久化监控表会以相同 taskId 互相覆盖。
    #[test]
    fn task_id_unique_across_manager_instances() {
        let a = DownloadManager::new();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = DownloadManager::new();
        assert!(!a.boot.is_empty() && !b.boot.is_empty(), "生产构造必须带启动代次");
        assert_ne!(a.boot, b.boot, "两次 Core 启动的代次必须不同");
        // 同序号在不同代次下产生不同 ID（重启后 dl-0 不会撞车）。
        assert_ne!(make_task_id(&a.boot, 0), make_task_id(&b.boot, 0));
        // 同代次下序号递增产生不同 ID。
        assert_ne!(make_task_id(&a.boot, 0), make_task_id(&a.boot, 1));
        // Default 构造保持旧格式，兼容既有测试断言。
        assert_eq!(make_task_id("", 7), "dl-7");
        assert_eq!(make_task_id(&a.boot, 0), format!("dl-{}-0", a.boot));
    }

    #[test]
    fn clear_completed_removes_only_terminal_tasks() {
        let mk = |id: &str, state: TaskState| {
            Arc::new(DownloadTask {
                id: id.into(),
                state: Arc::new(std::sync::Mutex::new(state)),
                downloaded: Arc::new(AtomicU64::new(0)),
                total: Arc::new(std::sync::Mutex::new(None)),
                path: Arc::new(std::sync::Mutex::new(None)),
                error: Arc::new(std::sync::Mutex::new(None)),
                cancel: Arc::new(AtomicBool::new(false)),
                started: std::time::Instant::now(),
                filename: format!("{id}.bin"),
                url: "http://example/x".into(),
                egress: Arc::new(std::sync::Mutex::new(Vec::new())),
                progress: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
                chunks_total: Arc::new(std::sync::Mutex::new(0)),
                speed_sample: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0, 0))),
                perf: Arc::new(std::sync::Mutex::new(TaskPerf::default())),
            })
        };
        let mgr = DownloadManager::new();
        let done = mk("done", TaskState::Completed);
        let failed = mk("failed", TaskState::Failed);
        let active = mk("active", TaskState::Running);
        {
            let mut tasks = mgr.tasks.lock().expect("tasks lock");
            tasks.push(Arc::clone(&done));
            tasks.push(Arc::clone(&failed));
            tasks.push(Arc::clone(&active));
        }
        mgr.by_request
            .lock()
            .expect("by_request lock")
            .insert("req-done".into(), Arc::clone(&done));
        mgr.by_request
            .lock()
            .expect("by_request lock")
            .insert("req-active".into(), Arc::clone(&active));

        assert_eq!(mgr.clear_completed(), 2, "应清除完成+失败两个终态任务");
        assert_eq!(mgr.list().len(), 1, "活跃任务必须保留");
        assert_eq!(mgr.list()[0].task_id, "active");
        assert!(
            !mgr.by_request.lock().expect("by_request lock").contains_key("req-done"),
            "终态任务的 request 索引必须同步清理"
        );
        assert!(
            mgr.by_request.lock().expect("by_request lock").contains_key("req-active"),
            "活跃任务的 request 索引必须保留"
        );
        assert_eq!(mgr.clear_completed(), 0, "重复清除应幂等");
    }

    #[test]
    fn r07_reset_speed_sample_uses_resumed_bytes_as_baseline() {
        // R-07：续传后基准应为恢复字节，首窗口不会把历史字节算作新增。
        let sample = Arc::new(std::sync::Mutex::new((Instant::now(), 0u64, 0u64)));
        reset_speed_sample(&sample, 42_000_000);
        let (_, last_bytes, cached) = *sample.lock().expect("speed sample lock");
        assert_eq!(last_bytes, 42_000_000);
        assert_eq!(cached, 0);
        assert_eq!(window_speed_bps(last_bytes, last_bytes, 1.0), 0);
    }

    #[test]
    fn candidate_name_appends_index_and_truncates_bytes() {
        assert_eq!(candidate_name("setup.exe", 1), "setup (1).exe");
        assert_eq!(candidate_name("noext", 2), "noext (2)");
        let long = "a".repeat(300) + ".exe";
        let candidate = candidate_name(&long, 3);
        assert!(candidate.len() <= 255, "len={}", candidate.len());
        assert!(candidate.ends_with(" (3).exe"));
    }

    #[test]
    fn publish_skips_existing_names() {
        let dir = std::env::temp_dir().join(format!("hypernet-publish-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let part = dir.join("payload.hypernet.part");
        std::fs::write(&part, b"12345").expect("write part");
        std::fs::write(dir.join("file.bin"), b"old").expect("occupy first");
        std::fs::write(dir.join("file (1).bin"), b"old").expect("occupy second");

        let published = publish(&part, &dir, "file.bin", 5).expect("publish");
        assert_eq!(published, dir.join("file (2).bin"));
        assert_eq!(std::fs::read(&published).expect("read"), b"12345");
        assert_eq!(std::fs::read(dir.join("file.bin")).expect("old"), b"old");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_rejects_size_mismatch() {
        let dir = std::env::temp_dir().join(format!("hypernet-publish-bad-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let part = dir.join("bad.hypernet.part");
        std::fs::write(&part, b"123").expect("write");
        assert!(publish(&part, &dir, "bad.bin", 5).is_err());
        assert!(part.exists(), "part must be kept on failure");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crawling_is_relative_to_same_egress_median() {
        let peers = [10_000_000.0, 12_000_000.0, 11_000_000.0];
        assert!(is_crawling(500_000.0, &peers));
        assert!(!is_crawling(9_000_000.0, &peers));
        assert!(!is_crawling(0.0, &peers));
        assert!(!is_crawling(500_000.0, &[]));
    }
}
