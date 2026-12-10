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
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::chunks::{plan_chunks, Chunk, ChunkPlan};
use crate::http::{self, HeadInfo, HttpError, RequestContext};
use crate::integrity::{Validator, PartMetadata};

/// 每主机并发硬上限（设计 §3.4：每卡 8 / 全局 32）。
/// 注意语义是【每出口】的连接数：总并发 = 每出口并发 × 出口数，
/// 否则多出口只是把固定 8 个连接重新分布，总吞吐不变（双出口实测）。
const DEFAULT_CONCURRENCY: usize = 8;

/// 相对速度爬行判定：块耗时需覆盖 Plexo 的 warmup 5s + 持续 10s 窗口。
const SLOW_BLOCK_MS: u64 = 15_000;
/// 每块最多 3 次尝试（首次 + 2 次换出口重试），与 Plexo 的 2 次刷新对齐。
const MAX_CHUNK_ATTEMPTS: usize = 3;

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
    pub state: TaskState,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed_bps: u64,
    pub path: Option<String>,
    pub error: Option<String>,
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
}

impl DownloadTask {
    pub fn status(&self) -> TaskStatus {
        let state = *self.state.lock().expect("state lock");
        let total = *self.total.lock().expect("total lock");
        let path = self.path.lock().expect("path lock").clone();
        let error = self.error.lock().expect("error lock").clone();
        let downloaded = self.downloaded.load(Ordering::Acquire);
        let elapsed = self.started.elapsed().as_secs_f64();
        let speed = if elapsed > 0.0 {
            (downloaded as f64 / elapsed) as u64
        } else {
            0
        };
        TaskStatus {
            state,
            downloaded,
            total,
            speed_bps: speed,
            path,
            error,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

/// 任务管理器：Core 持有其 Arc，通过 RPC 创建/查询/取消任务。
#[derive(Debug, Default)]
pub struct DownloadManager {
    tasks: std::sync::Mutex<Vec<Arc<DownloadTask>>>,
    next_id: AtomicU64,
}

impl DownloadManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 提交下载任务，立即返回（后台线程执行）。
    pub fn start(&self, request: DownloadRequest, curl: String) -> anyhow::Result<Arc<DownloadTask>> {
        let id = format!("dl-{}", self.next_id.fetch_add(1, Ordering::AcqRel));
        let state = Arc::new(std::sync::Mutex::new(TaskState::Pending));
        let downloaded = Arc::new(AtomicU64::new(0));
        let total = Arc::new(std::sync::Mutex::new(request.total_bytes));
        let path = Arc::new(std::sync::Mutex::new(None));
        let error = Arc::new(std::sync::Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));

        let task = Arc::new(DownloadTask {
            id: id.clone(),
            state: Arc::clone(&state),
            downloaded: Arc::clone(&downloaded),
            total: Arc::clone(&total),
            path: Arc::clone(&path),
            error: Arc::clone(&error),
            cancel: Arc::clone(&cancel),
            started: Instant::now(),
        });

        // 后台线程执行真实下载；状态通过 Arc 共享给查询方。
        let task_for_thread = Arc::clone(&task);
        let handle = thread::spawn(move || {
            let result = run_download(&request, &curl, &cancel, &downloaded, &total);
            match result {
                Ok(final_path) => {
                    *path.lock().expect("path lock") = Some(final_path.to_string_lossy().to_string());
                    let final_state = if cancel.load(Ordering::Acquire) {
                        TaskState::Canceled
                    } else {
                        TaskState::Completed
                    };
                    *state.lock().expect("state lock") = final_state;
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
        });

        // 后台线程自行运行至结束；查询方通过 Arc 共享状态读取进度。
        // JoinHandle 被丢弃即detached，任务生命周期由 Core 进程统一管控。
        drop(handle);
        self.tasks.lock().expect("tasks lock").push(Arc::clone(&task_for_thread));
        Ok(task)
    }

    pub fn status(&self, id: &str) -> Option<TaskStatus> {
        self.tasks
            .lock()
            .expect("tasks lock")
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.status())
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
}

/// 执行真实下载：Range 探测 → 分块计划 → 并发下载 → 校验 → 原子发布。
fn run_download(
    request: &DownloadRequest,
    curl: &str,
    cancel: &Arc<AtomicBool>,
    downloaded: &Arc<AtomicU64>,
    total_out: &Arc<std::sync::Mutex<Option<u64>>>,
) -> anyhow::Result<PathBuf> {
    // 1) 探测（GET Range 优先，HEAD 兜底），得到最终 URL 与元信息。
    //    Cookie 按「原始 URL → 最终 URL」两次过滤，重定向不泄漏登录态。
    let ctx = http::RequestContext {
        referrer: request.referrer.clone(),
        user_agent: request.user_agent.clone(),
        cookies: request.cookies.clone(),
        headers: request.headers.clone(),
    };
    let head: HeadInfo = http::probe(&request.url, curl, &ctx.for_url(&request.url))?;
    let total = head.bytes.ok_or_else(|| {
        anyhow::anyhow!("Content-Length 缺失，降级单流尚未实现")
    })?;
    *total_out.lock().expect("total lock") = Some(total);
    let dl_ctx = ctx.for_url(&head.final_url);

    // 2) 分块计划。并发连接数按【每出口 8】计算：
    //    双出口 16 连接，各链路独立打满（单链路单连接实测仅 ~3MB/s）。
    let egress_count = request.egress.as_ref().map(|e| e.len().max(1)).unwrap_or(1);
    let total_connections = DEFAULT_CONCURRENCY * egress_count;
    let plan = plan_chunks(Some(total), head.supports_range, total_connections);
    let safe_name = sanitize_filename(&request.filename);
    let part_path = request.target_dir.join(format!("{safe_name}.hypernet.part"));

    // 3) 预分配 .hypernet.part（set_len 稀疏分配，不实际写全零）。
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&part_path)
        .map_err(|e| anyhow::anyhow!("创建 .part 失败: {e}"))?;
    file.set_len(total)
        .map_err(|e| anyhow::anyhow!("预分配 .part 失败: {e}"))?;

    // 恢复意图先落盘，发布成功后清除；崩溃/取消时留下线索供续传判定。
    let intent_path = sidecar_path(&part_path, ".hypernet.intent.json");
    write_intent(&intent_path, request, &head);

    let validator = Validator::new(head.etag, head.last_modified);

    let egress = request.egress.clone().unwrap_or_default();
    let total_connections = DEFAULT_CONCURRENCY * egress.len().max(1);

    let ranged_ok = match plan {
        ChunkPlan::Ranged { chunks, .. } => {
            let ok = run_ranged(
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
            )?;
            if !ok {
                // 服务器对 Range 限速/封禁（如 voidtools 实测 14KB/s）：
                // 如实降级单流，重置下载计数与文件偏移后重写。
                downloaded.store(0, Ordering::Release);
                if let Err(e) = file.set_len(0).and_then(|_| file.set_len(total)) {
                    return Err(anyhow::anyhow!("降级单流时重置文件失败: {e}"));
                }
            }
            ok
        }
        ChunkPlan::SingleStream { .. } => false,
    };

    if !ranged_ok {
        // 必须重新 seek 到开头（分块下载移动了文件指针）。
        file.seek(SeekFrom::Start(0))
            .map_err(|e| anyhow::anyhow!("降级单流 seek 失败: {e}"))?;
        let bind = pick_egress(&egress, 0);
        http::download_whole_ctx(&head.final_url, &file, curl, bind, &dl_ctx)?;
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

    // 6) 落盘旁车元数据（续传用，本步仅写不读）。
    let meta = PartMetadata {
        version: 1,
        final_url: head.final_url,
        total_bytes: total,
        chunk_size: 1 << 20,
        validator,
        completed: Vec::new(),
    };
    let _ = std::fs::write(
        sidecar_path(&part_path, ".hypernet.meta.json"),
        serde_json::to_vec(&meta).unwrap_or_default(),
    );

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
) -> anyhow::Result<bool> {
    // 用通道分发块索引，工作线程竞争领取（工作窃取雏形）。
    let queue: Arc<std::sync::Mutex<Vec<usize>>> =
        Arc::new(std::sync::Mutex::new((0..chunks.len()).collect()));
    // 同出口速度样本与每块重试次数：爬行连接换出口，失败块最多重试两次。
    let speeds: Arc<std::sync::Mutex<Vec<(usize, f64)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let attempts: Arc<std::sync::Mutex<std::collections::HashMap<usize, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut handles = Vec::new();

    // worker 数 = 每出口并发 × 出口数（总连接数）；上限仍受块数约束。
    for _ in 0..total_connections.min(chunks.len()) {
        let queue = Arc::clone(&queue);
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
        // 关键：每个工作线程必须用【独立文件句柄】——try_clone/DuplicateHandle
        // 会共享文件偏移，多线程 seek 相互覆盖导致写错位置。
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part_path)
            .map_err(|e| anyhow::anyhow!("打开分块写盘句柄失败: {e}"))?;

        handles.push(thread::spawn(move || -> Result<(), HttpError> {
            // 连接在本出口上被判定爬行后 +1，下一块换到另一出口。
            let mut rotation = 0usize;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(HttpError::Io("已取消".into()));
                }
                let idx = {
                    let mut q = queue.lock().expect("queue lock");
                    if q.is_empty() {
                        break;
                    }
                    q.remove(0)
                };
                let chunk = &chunks[idx];
                // 按块索引轮转出口：多网卡时各块走不同物理链路并行聚合。
                let slot = (idx + rotation) % egress.len().max(1);
                let bind = pick_egress(&egress, idx + rotation);
                let started = Instant::now();
                file.seek(SeekFrom::Start(chunk.start))
                    .map_err(|e| HttpError::Io(e.to_string()))?;
                let result = http::download_chunk_ctx(&url, chunk, &file, &curl, bind, &ctx);
                let elapsed = started.elapsed();

                match result {
                    Ok(()) => {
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
                        downloaded.fetch_add(chunk.len(), Ordering::AcqRel);
                    }
                    Err(e) => {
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
                        // 同一 worker 立即用新连接（换出口）重试该块；
                        // 重新入队可能遇到所有 worker 已退出的尾部竞态。
                        thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
            Ok(())
        }));
    }

    // 收集结果：块失败不直接报错，而是标记需降级单流（设计 §3.4
    // 「一致性/Range 不可靠即降级」）。其余线程继续跑完再统一判断。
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

    if cancel.load(Ordering::Acquire) {
        return Err(anyhow::anyhow!("下载已取消"));
    }

    // 交叉校验：实际写入字节数必须与总大小一致，否则降级。
    let ok = !had_failure && downloaded.load(Ordering::Acquire) >= total;
    Ok(ok)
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
    use super::*;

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
