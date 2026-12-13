//! 共享状态与生命周期标志。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 两阶段交接令牌的存活时间（与 Plexo 一致：15 秒）。
pub const HANDOFF_TTL: Duration = Duration::from_secs(15);

/// probe 成功后登记的一次性交接意图；start 时按令牌+URL 校验并消费。
#[derive(Debug, Clone)]
pub struct Handoff {
    pub url: String,
    pub created: Instant,
}

pub struct CoreState {
    pub started_at: Instant,
    /// 数据面（tun2socks + TUN 网络配置）生命周期管理器。
    pub tunnel: crate::tunnel::TunnelManager,
    /// P2 下载接管任务管理器（Range 分块直连版本）。
    pub downloads: hypernet_downloader::engine::DownloadManager,
    /// 两阶段交接：`download.probe` 登记，`download.start` 一次性消费。
    pub handoffs: Mutex<HashMap<String, Handoff>>,
    /// "service"（由 SCM 启动）或 "console"（前台调试）
    pub mode: &'static str,
    pub sessions: AtomicUsize,
    pub requests: AtomicU64,
    /// 置位后，accept 循环退出、会话线程读完当前请求即关闭
    pub shutdown: AtomicBool,
    /// 应用加速速率采样基线：(采样时刻, PID → 累计字节)。
    /// 每次 `app.stats` 调用计算与上次的差值得到瞬时速率。
    pub app_sample: Mutex<(Instant, HashMap<u32, u64>)>,
}

impl CoreState {
    pub fn new(mode: &'static str) -> Self {
        ensure_kill_on_close_job();
        // 代理库的日志接入 Core 日志（服务模式 stderr 不可见）
        hypernet_proxy::set_logger(std::sync::Arc::new(|m: &str| crate::logging::info(m)));
        // 下载引擎同理：完成日志带块数/耗时/平均与峰值，用于验证分块调参效果。
        hypernet_downloader::set_logger(std::sync::Arc::new(|m: &str| crate::logging::info(m)));
        Self {
            started_at: Instant::now(),
            tunnel: crate::tunnel::TunnelManager::new(),
            downloads: hypernet_downloader::engine::DownloadManager::new(),
            handoffs: Mutex::new(HashMap::new()),
            mode,
            sessions: AtomicUsize::new(0),
            requests: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            app_sample: Mutex::new((Instant::now(), HashMap::new())),
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn begin_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        // 顺带停掉 P1 出口健康探测线程（后台循环，不随会话结束）
        self.tunnel.stop_prober();
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    /// 生成并登记一次性交接令牌；顺带清理过期项。
    pub fn issue_handoff(&self, url: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token = format!("h-{nanos}-{}", self.requests.fetch_add(1, Ordering::AcqRel));
        // N-24：锁中毒时用 `into_inner()` 恢复，避免"发放了令牌却没登记"——
        // 那会让后续 consume 必然失败，表现为随机的 handoff_expired。
        let mut map = self.handoffs.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, h| h.created.elapsed() < HANDOFF_TTL);
        map.insert(
            token.clone(),
            Handoff {
                url: url.to_string(),
                created: Instant::now(),
            },
        );
        token
    }

    /// 校验并消费令牌；URL 不一致或过期一律拒绝。
    pub fn consume_handoff(&self, token: &str, url: &str) -> bool {
        // N-24：锁中毒不直接拒绝（那会永久失效），恢复内层数据继续判定。
        let mut map = self.handoffs.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, h| h.created.elapsed() < HANDOFF_TTL);
        map.remove(token).is_some_and(|h| h.url == url)
    }
}

/// KILL_ON_JOB_CLOSE 兜底（审查 CR-2 方案 2）。
///
/// Core 进程加入带此标志的作业对象后，其子进程（tun2socks）默认继承作业；
/// Core 无论正常退出、崩溃还是被 SCM/任务管理器强杀，内核都会终止作业内
/// 全部成员进程——防止孤儿 tun2socks 持有 Wintun 适配器 + `/1` 路由导致整机断网。
///
/// 这是**进程级最后防线**，不替代 `TunnelManager::stop()`（那负责按正确顺序
/// 回滚路由与网络配置）；`std::process::Child` 的 Drop 不杀进程，watcher 线程
/// 在 Core 自身死亡时也会消失，此作业对象是唯一覆盖"Core 被强杀"场景的机制。
fn ensure_kill_on_close_job() {
    use std::sync::OnceLock;
    static JOB: OnceLock<Result<(), String>> = OnceLock::new();
    JOB.get_or_init(|| {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job == 0 {
                let e = "CreateJobObjectW 失败".to_string();
                crate::logging::warn(format!("KILL_ON_JOB_CLOSE 兜底不可用: {e}"));
                return Err(e);
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let e = "SetInformationJobObject 失败".to_string();
                crate::logging::warn(format!("KILL_ON_JOB_CLOSE 兜底不可用: {e}"));
                return Err(e);
            }
            // GetCurrentProcess 返回伪句柄（-1），AssignProcessToJobObject 官方支持
            let ok = AssignProcessToJobObject(job, GetCurrentProcess());
            if ok == 0 {
                // 服务可能已在 SCM 的作业对象内且不允许嵌套——记录后继续，
                // 主防线仍是收尾路径的 tunnel.stop()
                let e = "AssignProcessToJobObject 失败（服务可能已在作业对象内）".to_string();
                crate::logging::warn(format!("KILL_ON_JOB_CLOSE 兜底不可用: {e}"));
                return Err(e);
            }
            crate::logging::info("已启用 KILL_ON_JOB_CLOSE 作业对象兜底");
            Ok(())
        }
    });
}
