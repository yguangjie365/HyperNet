//! 轻量日志：文件追加 + 按大小轮转，同时输出到 stderr（控制台模式可见）。
//!
//! 不引入日志框架，避免为一个后台服务增加依赖树；格式固定为
//! `2026-12-09T08:05:12Z [INFO] message`，便于 grep 与后续诊断包收集。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

static LOGGER: Mutex<Option<Logger>> = Mutex::new(None);

struct Logger {
    path: PathBuf,
    /// HN-08：Option 以便运行期轮转时先关闭句柄（Windows 上打开中的文件
    /// 无法 rename），轮转后再重新打开。
    file: Option<File>,
    /// 已写入字节数；运行期超过 MAX_LOG_BYTES 即轮转，避免长期运行只增不减。
    written: u64,
}

/// 从 Unix 秒手工换算 UTC 时间戳（避免引入时间库）。
fn utc_stamp(secs: u64) -> String {
    let mut days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let mut year = 1970i32;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let dy = if leap { 366 } else { 365 };
        if days >= dy {
            days -= dy;
            year += 1;
        } else {
            break;
        }
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let mdays = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 0usize;
    while month < 12 && days >= mdays[month] {
        days -= mdays[month];
        month += 1;
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year,
        month + 1,
        days + 1,
        hour,
        min,
        sec
    )
}

fn now_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    utc_stamp(secs)
}

/// 日志目录：服务模式写 ProgramData（SYSTEM 可写），控制台模式写 LocalAppData。
pub fn log_dir(for_service: bool) -> PathBuf {
    if for_service {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\ProgramData"));
        base.join("HyperNet").join("logs")
    } else {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("HyperNet").join("logs")
    }
}

/// 给已有但缺少 BOM 的日志补上（一次性迁移）。
///
/// 早期版本的日志是无 BOM 的 UTF-8，Windows 工具会按 ANSI 解码成乱码；
/// 这里整体重写一次，之后新写入的行都跟在 BOM 后面。
fn ensure_bom(path: &PathBuf) -> std::io::Result<()> {
    let Ok(meta) = fs::metadata(path) else {
        return Ok(());
    };
    if meta.len() == 0 {
        return Ok(());
    }

    let mut head = [0u8; 3];
    {
        let mut f = File::open(path)?;
        if f.read_exact(&mut head).is_err() {
            return Ok(());
        }
    }
    if head == UTF8_BOM {
        return Ok(());
    }

    let content = fs::read(path)?;
    let mut out = Vec::with_capacity(content.len() + 3);
    out.extend_from_slice(&UTF8_BOM);
    out.extend_from_slice(&content);
    fs::write(path, out)
}

/// 安装 panic 钩子：服务模式没有控制台，默认 panic 输出无处可去。
///
/// 直接追加写 `panic.log`（独立文件、不经过 LOGGER 互斥锁），
/// 避免“panic 发生在持有日志锁时”导致二次死锁。
fn install_panic_hook(dir: PathBuf) {
    let path = dir.join("panic.log");
    std::panic::set_hook(Box::new(move |info| {
        let line = format!("{} [PANIC] {info}\n", now_stamp());
        let is_empty = fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(true);
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            if is_empty {
                let _ = f.write_all(&UTF8_BOM);
            }
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
        eprint!("{line}");
    }));
}

pub fn init(for_service: bool) -> std::io::Result<()> {
    let dir = log_dir(for_service);
    fs::create_dir_all(&dir)?;
    // 服务模式没有控制台，panic 默认写到无效 stderr 会彻底丢失；
    // 独立写 panic.log（不走 LOGGER 锁，避免 panic 时自锁）。
    install_panic_hook(dir.clone());
    let path = dir.join("core.log");

    // 超过上限就轮转一次（保留 core.log.1）
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = fs::rename(&path, dir.join("core.log.1"));
        }
    }

    // 迁移旧的无 BOM 文件（忽略失败：日志编码不该阻塞服务启动）
    let _ = ensure_bom(&path);

    let file = OpenOptions::new().create(true).append(true).open(&path)?;

    // 新建（或轮转后为空）的文件先写 UTF-8 BOM。
    // Windows 自带的 PS 5.1 与记事本依赖 BOM 才能正确识别编码，否则中文全是乱码。
    let is_empty = file.metadata().map(|m| m.len() == 0).unwrap_or(false);
    if is_empty {
        let mut handle = &file;
        let _ = handle.write_all(&UTF8_BOM);
    }

    let mut slot = LOGGER.lock().expect("logger poisoned");
    let written = file.metadata().map(|m| m.len()).unwrap_or(0);
    *slot = Some(Logger {
        path,
        file: Some(file),
        written,
    });
    Ok(())
}

pub fn current_path() -> Option<PathBuf> {
    LOGGER.lock().ok()?.as_ref().map(|l| l.path.clone())
}

/// 运行期轮转：关闭句柄 → 改名为 core.log.1（覆盖旧备份）→ 新建并写 BOM。
///
/// HN-08：旧实现只在 `init()` 检查大小，服务连续运行数周时日志会无限增长。
fn rotate(l: &mut Logger) {
    l.file = None; // 先关闭，Windows 才允许 rename 打开中的文件
    let backup = l.path.with_file_name("core.log.1");
    let _ = fs::rename(&l.path, &backup);
    l.file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&l.path)
        .ok()
        .map(|mut f| {
            let _ = f.write_all(&UTF8_BOM);
            f
        });
    l.written = UTF8_BOM.len() as u64;
}

fn write(level: &str, msg: &str) {
    let line = format!("{} [{}] {}\n", now_stamp(), level, msg);
    if let Ok(mut slot) = LOGGER.lock() {
        if let Some(l) = slot.as_mut() {
            if l.written >= MAX_LOG_BYTES {
                rotate(l);
            }
            if let Some(file) = l.file.as_mut() {
                let _ = file.write_all(line.as_bytes());
                let _ = file.flush();
            }
            l.written = l.written.saturating_add(line.len() as u64);
        }
    }
    eprint!("{line}");
}

pub fn info(msg: impl AsRef<str>) {
    write("INFO", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    write("WARN", msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    write("ERROR", msg.as_ref());
}
