//! Native Messaging host 入口。
//!
//! Chrome/Edge 按需拉起本进程，通过 stdin/stdout 交换带长度前缀的 JSON 帧。
//! 每一步收发都写入 `%LOCALAPPDATA%\HyperNet\bridge.log`，供手动加载验证时
//! 直接观察消息是否到达（stderr 会被浏览器吞掉，不足以验证）。

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use hypernet_bridge::core_client::PipeCoreClient;
use hypernet_bridge::{read_message, route, write_message};

fn log_path() -> Option<PathBuf> {
    // 提权会话 USERPROFILE 可能为空（交接踩坑记录 #2），故保留 USERPROFILE 兜底。
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|p| PathBuf::from(p).join("AppData").join("Local"))
        })?;
    let dir = base.join("HyperNet");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("bridge.log"))
}

/// Bridge 日志上限；超过即轮转一次（保留 bridge.log.1）。
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

fn log(line: &str) {
    let Some(path) = log_path() else { return };
    // HN-08：长期运行必须有界，避免 bridge.log 无限增长写满磁盘。
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() >= MAX_LOG_BYTES {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{ts} {line}");
    }
}

/// HN-08：日志只保留 scheme://host/path，丢弃查询串与片段。
///
/// 下载 URL 常带一次性令牌、签名或临时凭据，完整落盘会让本地日志成为
/// 凭据泄漏面。诊断只需要定位到资源路径。
fn redact_url(raw: &str) -> String {
    if raw == "<missing>" {
        return raw.to_string();
    }
    let cut = raw.find(['?', '#']).unwrap_or(raw.len());
    raw[..cut].to_string()
}

fn field<'a>(value: &'a serde_json::Value, name: &str) -> &'a str {
    value
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<missing>")
}

fn main() {
    log("bridge started");

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    let mut client = PipeCoreClient;

    loop {
        match read_message(&mut input) {
            Ok(None) => break,
            Ok(Some(incoming)) => {
                // 诊断关键字段：takeOver 的 targetDir 是否随消息到达/为空。
                // URL 已脱敏：不记录查询串（可能含一次性令牌）。
                log(&format!(
                    "recv type={} url={} filename={} targetDir={}",
                    field(&incoming, "type"),
                    redact_url(field(&incoming, "url")),
                    field(&incoming, "filename"),
                    field(&incoming, "targetDir"),
                ));
                let reply = route(&mut client, &incoming);
                if let Err(e) = write_message(&mut output, &reply) {
                    log(&format!("write error: {e}"));
                    break;
                }
                let reason = reply
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                log(&format!("sent type={} reason={reason}", field(&reply, "type")));
            }
            Err(e) => {
                log(&format!("read error: {e}"));
                break;
            }
        }
    }

    log("bridge stopped");
}
