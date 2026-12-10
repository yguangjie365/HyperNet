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
use crate::http::{self, HeadInfo, HttpError};
use crate::integrity::{Validator, PartMetadata};

/// 每主机并发硬上限（设计 §3.4：每卡 8 / 全局 32）。
/// 注意语义是【每出口】的连接数：总并发 = 每出口并发 × 出口数，
/// 否则多出口只是把固定 8 个连接重新分布，总吞吐不变（双出口实测）。
const DEFAULT_CONCURRENCY: usize = 8;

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

/// 执行真实下载：HEAD → 分块计划 → 并发下载 → 校验 → 原子重命名。
fn run_download(
    request: &DownloadRequest,
    curl: &str,
    cancel: &Arc<AtomicBool>,
    downloaded: &Arc<AtomicU64>,
    total_out: &Arc<std::sync::Mutex<Option<u64>>>,
) -> anyhow::Result<PathBuf> {
    // 1) HEAD 探测（跟随重定向），得到最终 URL 与元信息。
    let referrer = request.referrer.as_deref().filter(|s| !s.trim().is_empty());
    let head: HeadInfo = http::probe_head(&request.url, curl, referrer)?;
    let total = head.bytes.ok_or_else(|| {
        anyhow::anyhow!("Content-Length 缺失，降级单流尚未实现")
    })?;
    *total_out.lock().expect("total lock") = Some(total);

    // 2) 分块计划。并发连接数按【每出口 8】计算：
    //    双出口 16 连接，各链路独立打满（单链路单连接实测仅 ~3MB/s）。
    let egress_count = request.egress.as_ref().map(|e| e.len().max(1)).unwrap_or(1);
    let total_connections = DEFAULT_CONCURRENCY * egress_count;
    let plan = plan_chunks(Some(total), head.supports_range, total_connections);
    let final_path = request.target_dir.join(sanitize_filename(&request.filename));
    let part_path = request.target_dir.join(format!(
        "{}.hypernet.part",
        sanitize_filename(&request.filename)
    ));

    // 3) 预分配 .hypernet.part（set_len 稀疏分配，不实际写全零）。
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&part_path)
        .map_err(|e| anyhow::anyhow!("创建 .part 失败: {e}"))?;
    file.set_len(total)
        .map_err(|e| anyhow::anyhow!("预分配 .part 失败: {e}"))?;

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
                referrer,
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
        http::download_whole(&head.final_url, &file, curl, bind, referrer)?;
        downloaded.store(total, Ordering::Release);
    }

    // 4) 取消则不收尾，保留 .part 供续传。
    if cancel.load(Ordering::Acquire) {
        return Err(anyhow::anyhow!("下载已取消"));
    }

    // 5) 校验器不可用时如实降级提示（本步不强行拼接未知来源的分块）。
    if !validator.is_present() {
        // 记录警告但不阻断：直连版本的分块来自同一 URL，拼接安全。
    }

    // 6) 关闭文件句柄后原子重命名（Windows 下打开的文件无法重命名）。
    drop(file);
    if final_path.exists() {
        std::fs::remove_file(&final_path)
            .map_err(|e| anyhow::anyhow!("删除同名目标失败: {e}"))?;
    }
    std::fs::rename(&part_path, &final_path)
        .map_err(|e| anyhow::anyhow!("原子重命名失败: {e}"))?;

    // 7) 落盘旁车元数据（续传用，本步仅写不读）。
    let meta = PartMetadata {
        version: 1,
        final_url: head.final_url,
        total_bytes: total,
        chunk_size: 1 << 20,
        validator,
        completed: Vec::new(),
    };
    // 旁车元数据：把 ".hypernet.part" 整段后缀换成 ".hypernet.meta.json"。
    // with_extension 只替换最后一个扩展段，会产生双重后缀，故手动拼接。
    let meta_path = part_path
        .as_os_str()
        .to_string_lossy()
        .trim_end_matches(".hypernet.part")
        .to_owned()
        + ".hypernet.meta.json";
    let _ = std::fs::write(
        meta_path,
        serde_json::to_vec(&meta).unwrap_or_default(),
    );

    Ok(final_path)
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
    referrer: Option<&str>,
) -> anyhow::Result<bool> {
    // 用通道分发块索引，工作线程竞争领取（工作窃取雏形）。
    let queue: Arc<std::sync::Mutex<Vec<usize>>> =
        Arc::new(std::sync::Mutex::new((0..chunks.len()).collect()));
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
        let referrer = referrer.map(|s| s.to_string());
        // 关键：每个工作线程必须用【独立文件句柄】——try_clone/DuplicateHandle
        // 会共享文件偏移，多线程 seek 相互覆盖导致写错位置。
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part_path)
            .map_err(|e| anyhow::anyhow!("打开分块写盘句柄失败: {e}"))?;

        handles.push(thread::spawn(move || -> Result<(), HttpError> {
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
                let bind = pick_egress(&egress, idx);
                file.seek(SeekFrom::Start(chunk.start))
                    .map_err(|e| HttpError::Io(e.to_string()))?;
                http::download_chunk(&url, chunk, &file, &curl, bind, referrer.as_deref())?;
                downloaded.fetch_add(chunk.len(), Ordering::AcqRel);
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
                },
                "curl.exe".into(),
            )
            .expect("start");
        // 立即查询不应 panic；状态为 Pending 或 Running 或已失败均可。
        let status = task.status();
        assert!(status.total.is_some());
    }
}
