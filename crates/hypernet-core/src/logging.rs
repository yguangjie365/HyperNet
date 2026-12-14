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
///
/// v4.81（V-06）：rename 失败（备份被日志查看器/杀毒软件占用、权限异常）
/// 旧实现是 `let _ =` 忽略 + `written` 归零。结果是**上限失效但计数器清零**：
/// 每再写满 5 MiB 就重试一次 rename，文件持续增长且没有告警。现在：
/// 1. rename 失败显式告警（走 stderr，不进 LOGGER 以免自锁）；
/// 2. 退化为原地截断，确保「有界」这一安全属性不依赖 rename 成功；
/// 3. `written` 一律取真实文件长度，而不是假定为 BOM 长度，避免计数漂移。
fn rotate(l: &mut Logger) {
    fn open_fresh(path: &std::path::Path) -> Option<File> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .ok()?;
        let _ = f.write_all(&UTF8_BOM);
        Some(f)
    }

    l.file = None; // 先关闭，Windows 才允许 rename 打开中的文件
    let backup = l.path.with_file_name("core.log.1");
    if let Err(e) = fs::rename(&l.path, &backup) {
        // `core.log.1` 可能正被日志查看器/杀毒软件打开：改用带时间戳的唯一名，
        // 既保留历史又绕开占用；两条路都失败才截断。
        let alt = l.path.with_file_name(format!(
            "core.log.{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ));
        if let Err(e2) = fs::rename(&l.path, &alt) {
            eprintln!(
                "日志轮转失败（core.log.1: {e}；备用名: {e2}），退化为原地截断以保证日志上限"
            );
        }
    }
    l.file = open_fresh(&l.path);
    l.written = l
        .file
        .as_ref()
        .and_then(|f| f.metadata().ok())
        .map(|m| m.len())
        .unwrap_or(0);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "hypernet-log-{tag}-{}-{uniq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    // v4.81（V-06）：轮转后计数器必须等于真实文件长度（BOM），
    // 且旧内容完整落到 core.log.1，不因 rename 成功与否丢失边界。
    #[test]
    fn rotate_moves_content_and_resyncs_written() {
        let dir = temp_dir("rotate");
        let path = dir.join("core.log");
        let payload = vec![b'x'; 64 * 1024];
        fs::write(&path, &payload).expect("写入初始日志");
        let file = OpenOptions::new().append(true).open(&path).expect("打开日志");
        let mut logger = Logger {
            path: path.clone(),
            file: Some(file),
            written: MAX_LOG_BYTES + 1,
        };

        rotate(&mut logger);

        let backup = dir.join("core.log.1");
        assert_eq!(
            fs::metadata(&backup).expect("备份应存在").len(),
            payload.len() as u64,
            "旧内容应完整保留在 core.log.1"
        );
        let fresh = fs::metadata(&path).expect("新文件应存在").len();
        assert_eq!(fresh, UTF8_BOM.len() as u64, "新文件只应含 BOM");
        assert_eq!(logger.written, UTF8_BOM.len() as u64, "计数器应取真实长度");
        assert!(logger.file.is_some(), "轮转后必须重新打开句柄");
    }

    // v4.81（V-06）：core.log.1 不可覆盖（模拟被日志查看器/杀毒占用）时，
    // 轮转仍要成功——退到带时间戳的备用名，日志上限不被破坏、历史不丢。
    #[test]
    fn rotate_falls_back_to_timestamped_backup_when_primary_busy() {
        let dir = temp_dir("rotate-busy");
        let path = dir.join("core.log");
        fs::write(&path, b"old").expect("写入初始日志");
        // 用同名**目录**占住 core.log.1：rename 到已存在的目录必然失败，
        // 这是比"文件被打开"更确定的可复现占用（Windows 共享模式允许 rename）。
        let busy_path = dir.join("core.log.1");
        fs::create_dir_all(&busy_path).expect("创建占用目录");

        let file = OpenOptions::new().append(true).open(&path).expect("打开日志");
        let mut logger = Logger {
            path: path.clone(),
            file: Some(file),
            written: MAX_LOG_BYTES + 1,
        };
        rotate(&mut logger);

        let alt: Vec<String> = fs::read_dir(&dir)
            .expect("列目录")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("core.log.") && n != "core.log.1")
            .collect();
        assert_eq!(alt.len(), 1, "主备份不可用时必须退到唯一的时间戳名: {alt:?}");
        assert_eq!(
            fs::read(dir.join(&alt[0])).expect("读备用备份").len(),
            3,
            "历史内容应完整落到备用备份"
        );
        assert_eq!(
            fs::metadata(&path).expect("新文件应存在").len(),
            UTF8_BOM.len() as u64,
            "无论走哪条路径，新日志文件都必须重新开始"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
