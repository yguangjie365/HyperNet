//! Native Messaging host 入口。
//!
//! Chrome/Edge 按需拉起本进程，通过 stdin/stdout 交换带长度前缀的 JSON 帧。
//! 每一步收发都写入 `%LOCALAPPDATA%\HyPerNet\bridge.log`，供手动加载验证时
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
    let dir = base.join("HyPerNet");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("bridge.log"))
}

fn log(line: &str) {
    let Some(path) = log_path() else { return };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{ts} {line}");
    }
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
                log(&format!(
                    "recv type={} url={} filename={} targetDir={}",
                    field(&incoming, "type"),
                    field(&incoming, "url"),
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
