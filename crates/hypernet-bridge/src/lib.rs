//! Native Messaging host 协议层（P2 骨架）。
//!
//! 传输：stdin/stdout 上的 4 字节小端长度前缀 + UTF-8 JSON（Chrome MV3 规范）。
//! 职责：把扩展消息映射到 `hypernet-protocol` 的 `download.*` RPC，
//! 再把结果转换回扩展侧下行消息。不持有网络状态，不做下载。
//!
//! Core 连接通过 [`CoreClient`] trait 注入：本骨架仅提供 [`StubCoreClient`]，
//! 真实命名管道实现（两阶段认证 + 进程身份校验）在后续步骤接入。

use std::fmt;
use std::io::{self, Read, Write};

use hypernet_protocol::{native_messages, native_to_rpc};
use serde_json::Value;

pub mod core_client;

/// Chrome Native Messaging 单帧上限：1 MiB。
pub const MAX_NATIVE_MESSAGE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    Io(String),
    /// 长度为 0 或超过 1 MiB。
    InvalidLength(u32),
    TooLarge(usize),
    Utf8(String),
    InvalidJson(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(s) => write!(f, "io error: {s}"),
            Self::InvalidLength(n) => write!(f, "invalid frame length: {n}"),
            Self::TooLarge(n) => write!(f, "frame too large: {n}"),
            Self::Utf8(s) => write!(f, "invalid utf-8: {s}"),
            Self::InvalidJson(s) => write!(f, "invalid json: {s}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// 读取一帧。`Ok(None)` 表示 stdin 正常关闭，主循环应退出。
pub fn read_message<R: Read>(reader: &mut R) -> Result<Option<Value>, ProtocolError> {
    let mut prefix = [0u8; 4];
    match reader.read_exact(&mut prefix) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(ProtocolError::Io(e.to_string())),
    }

    let len = u32::from_le_bytes(prefix) as usize;
    if len == 0 || len > MAX_NATIVE_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength(len as u32));
    }

    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|e| ProtocolError::Io(e.to_string()))?;

    let text = std::str::from_utf8(&buf).map_err(|e| ProtocolError::Utf8(e.to_string()))?;
    let value = serde_json::from_str(text).map_err(|e| ProtocolError::InvalidJson(e.to_string()))?;
    Ok(Some(value))
}

/// 写入一帧：4 字节小端长度 + JSON 载荷，随后 flush。
pub fn write_message<W: Write>(writer: &mut W, value: &Value) -> Result<(), ProtocolError> {
    let bytes = serde_json::to_vec(value).map_err(|e| ProtocolError::InvalidJson(e.to_string()))?;
    if bytes.len() > MAX_NATIVE_MESSAGE_BYTES {
        return Err(ProtocolError::TooLarge(bytes.len()));
    }
    writer
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .map_err(|e| ProtocolError::Io(e.to_string()))?;
    writer
        .write_all(&bytes)
        .map_err(|e| ProtocolError::Io(e.to_string()))?;
    writer.flush().map_err(|e| ProtocolError::Io(e.to_string()))
}

/// Core 调用错误；与传输层错误分离，便于转换为扩展侧的 `rejected`/`failed`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    pub code: String,
    pub message: String,
}

/// Core RPC 客户端抽象。协议层只依赖此 trait，单测可注入 mock。
pub trait CoreClient {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, CoreError>;
}

/// 骨架阶段占位实现：不连 Core，返回明确的结构化拒绝，避免"假成功"。
pub struct StubCoreClient;

impl CoreClient for StubCoreClient {
    fn call(&mut self, method: &str, _params: Value) -> Result<Value, CoreError> {
        Err(CoreError {
            code: "not_connected".into(),
            message: format!("Core client is not wired for {method} yet (P2 skeleton)"),
        })
    }
}

fn rejection(msg_type: &str, code: &str, message: &str) -> Value {
    serde_json::json!({
        "type": msg_type,
        "reason": message,
        "code": code,
    })
}

fn failure_type(msg_type: &str) -> &'static str {
    match msg_type {
        native_messages::TAKE_OVER => native_messages::REJECTED,
        native_messages::PROBE_SIZE => native_messages::SIZE,
        _ => native_messages::FAILED,
    }
}

/// 把 Core RPC 结果转换为扩展侧下行消息（设计 §3.2 表格）。
///
/// 字段名转换遵循 additive 原则：Core 侧 `snake_case` → 扩展侧 `camelCase`。
/// 缺失字段显式写 null，让扩展能区分"没有该字段"与"字段值为 0"。
fn downstream(msg_type: &str, result: &Value) -> Value {
    let field = |name: &str| result.get(name).cloned().unwrap_or(Value::Null);
    match msg_type {
        native_messages::PROBE_SIZE => serde_json::json!({
            "type": native_messages::SIZE,
            "bytes": field("bytes"),
            "supportsRange": field("supports_range"),
            "finalUrl": field("final_url"),
            "handoffToken": field("handoff_token"),
        }),
        native_messages::TAKE_OVER => serde_json::json!({
            "type": native_messages::ACCEPTED,
            "taskId": field("task_id"),
        }),
        native_messages::QUERY_STATUS => {
            // M-03：按 Core 任务的真实 state 映射终态。原实现恒回 progress，
            // 扩展拿不到完成/失败，activeTask 永不清除，受理后失败不会回退浏览器。
            // Core 的 state 是 lowercase 字符串（pending/running/completed/
            // canceled/failed）。
            let state = result.get("state").and_then(|v| v.as_str()).unwrap_or("");
            match state {
                "completed" => serde_json::json!({
                    "type": native_messages::COMPLETED,
                    "taskId": field("task_id"),
                    "path": field("path"),
                }),
                "failed" => serde_json::json!({
                    "type": native_messages::FAILED,
                    "taskId": field("task_id"),
                    "reason": field("error"),
                }),
                // canceled 复用 failed + code，避免扩展误当"已完成"；
                // 扩展侧没有 canceled 消息类型，additive 演进留待后续。
                "canceled" => serde_json::json!({
                    "type": native_messages::FAILED,
                    "taskId": field("task_id"),
                    "code": "canceled",
                    "reason": "任务已取消",
                }),
                _ => serde_json::json!({
                    "type": native_messages::PROGRESS,
                    "taskId": field("task_id"),
                    "downloaded": field("downloaded"),
                    "total": field("total"),
                    "speed": field("speed_bps"),
                }),
            }
        }
        native_messages::CANCEL => serde_json::json!({
            "type": native_messages::FAILED,
            "taskId": field("task_id"),
            "code": "canceled",
            "reason": "任务已取消",
        }),
        _ => rejection(native_messages::REJECTED, "unsupported_type", msg_type),
    }
}

/// M-04：当前用户的下载目录。必须与 Core 侧 impersonation 后
/// `SHGetKnownFolderPath(FOLDERID_Downloads)` 的结果**同源**——用户把"下载"
/// 已知文件夹重定位到 D:\ 或 OneDrive 时，硬编码 `%USERPROFILE%\Downloads`
/// 会被 Core 的 `ensure_under` 全量拒绝，导致该类用户每次接管都失败。
/// Bridge 运行在浏览器用户身份下，直接问 Shell 即可（无提权、无 impersonation）。
fn downloads_dir() -> Option<String> {
    #[cfg(windows)]
    if let Some(p) = known_folder_downloads() {
        return Some(p);
    }
    // 非 Windows / API 失败时退回环境变量（保持踩坑 #2 的兜底纪律）。
    let candidates = [
        std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join("Downloads")),
        std::env::var_os("LOCALAPPDATA").and_then(|a| {
            std::path::PathBuf::from(a)
                .parent()
                .map(|p| p.join("Downloads"))
        }),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(s) = candidate.to_str() {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// v4.56 R-06：把扩展传入的（可能含相对目录的）文件名收敛为下载目录下的安全基名，
/// 与 Core 引擎 `sanitize_filename` 同语义；查询绝不越出下载目录。
fn check_basename(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    base.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/' => '_',
            _ => c,
        })
        .collect()
}

/// 只读查询接管文件是否已落盘，返回 (存在且非空, Unix 毫秒修改时间, 字节数)。
///
/// HN-05：同时返回文件大小，扩展可与任务预期字节比对，降低「同名旧文件
/// 落在时间窗内」被误判为当前任务已完成的概率。
fn file_status_for(filename: &str) -> (bool, Option<u64>, Option<u64>) {
    let base = check_basename(filename);
    if base.is_empty() || base == "." || base == ".." {
        return (false, None, None);
    }
    let Some(dir) = downloads_dir() else {
        return (false, None, None);
    };
    let path = std::path::PathBuf::from(dir).join(&base);
    let Ok(meta) = std::fs::metadata(&path) else {
        return (false, None, None);
    };
    if !meta.is_file() || meta.len() == 0 {
        return (false, None, None);
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    (true, modified, Some(meta.len()))
}

#[cfg(windows)]
fn known_folder_downloads() -> Option<String> {
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }
    const FOLDERID_DOWNLOADS: Guid = Guid {
        data1: 0x374D_E290,
        data2: 0x123F,
        data3: 0x4565,
        data4: [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B],
    };
    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(rfid: *const Guid, flags: u32, token: isize, path: *mut *mut u16)
            -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(p: *mut std::ffi::c_void);
    }
    let mut p: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_DOWNLOADS, 0, 0, &mut p) };
    if hr != 0 || p.is_null() {
        return None;
    }
    // 解析 UTF-16 直到 NUL。
    let mut units: Vec<u16> = Vec::new();
    let mut i = 0usize;
    unsafe {
        while *p.add(i) != 0 {
            units.push(*p.add(i));
            i += 1;
        }
    }
    unsafe {
        CoTaskMemFree(p as *mut std::ffi::c_void);
    }
    String::from_utf16(&units).ok().filter(|s| !s.trim().is_empty())
}

/// 将 URL 中的百分号编码还原为可读字符。
/// 不引入额外依赖；非法序列原样保留，UTF-8 无效字节按替换字符处理。
fn percent_decode(input: &str) -> String {
    fn hex_value(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }

    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 从 URL 路径末段推导文件名。
///
/// `chrome.downloads.onCreated` 阶段的 `filename` 可能为空（QiYouInstaller
/// 实测：`filename=` 但 URL 与 totalBytes 均有效），Core 会因此以
/// `security_policy_rejected` 拒绝。此处在 Bridge 侧补一个安全文件名，
/// 不信任扩展传入的路径，只取 URL 的最后一段并清洗 Windows 非法字符。
fn filename_from_url(url: &str) -> Option<String> {
    let no_fragment = url.split('#').next().unwrap_or(url);
    let no_query = no_fragment.split('?').next().unwrap_or(no_fragment);
    let tail = no_query.rsplit('/').next().unwrap_or("");
    if tail.is_empty() {
        return None;
    }
    let decoded = percent_decode(tail);
    let cleaned: String = decoded
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/' | '\0'..='\u{1f}' => '_',
            _ => c,
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return None;
    }
    // 限制长度，避免超长文件名导致 CreateFile 失败。
    Some(cleaned.chars().take(180).collect())
}

/// 扩展侧 camelCase → Core RPC 的 snake_case 字段归一。
///
/// 只做字段名转换，不改值；`type` 字段保留（Core 忽略未知字段）。
fn normalize_params(params: &mut Value) {
    let Some(obj) = params.as_object_mut() else {
        return;
    };
    let renames = [
        ("totalBytes", "total_bytes"),
        ("targetDir", "target_dir"),
        ("taskId", "task_id"),
        ("handoffToken", "handoff_token"),
        ("userAgent", "user_agent"),
        ("requestId", "request_id"),
    ];
    for (from, to) in renames {
        if let Some(v) = obj.remove(from) {
            obj.entry(to).or_insert(v);
        }
    }
}

/// 路由一条扩展消息。协议层错误也转换为结构化下行消息，
/// 保证浏览器端总能收到回复，不会因桥接侧异常而挂起。
pub fn route<C: CoreClient>(client: &mut C, incoming: &Value) -> Value {
    let Some(msg_type) = incoming
        .get(native_messages::TYPE_FIELD)
        .and_then(Value::as_str)
    else {
        return rejection(native_messages::REJECTED, "missing_type", "message type is required");
    };

    // v4.56 R-06：Core 重启会丢失内存任务表，扩展查询失败有可能是"任务已完成但
    // 表没了"。checkFile 是 Bridge 本地只读查询，不映射 Core RPC、不要求认证帧，
    // 让扩展在回退前先确认文件是否已落盘，避免对已完成文件再下一次浏览器副本。
    if msg_type == native_messages::CHECK_FILE {
        let filename = incoming.get("filename").and_then(Value::as_str).unwrap_or("");
        let (exists, modified_ms, size) = file_status_for(filename);
        return serde_json::json!({
            "type": native_messages::FILE_STATUS,
            "exists": exists,
            "modifiedMs": modified_ms,
            "size": size,
        });
    }

    let Some(method) = native_to_rpc(msg_type) else {
        return rejection(native_messages::REJECTED, "unknown_type", msg_type);
    };

    // Core 的 download.start 需要落盘目录与文件名；扩展在 onCreated 阶段
    // 可能两者都不带（QiYouInstaller 实测 filename 为空），由 Bridge 补齐。
    let params = if msg_type == native_messages::TAKE_OVER {
        let mut p = incoming.clone();
        let dir_missing = p
            .get("targetDir")
            .and_then(Value::as_str)
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if dir_missing {
            match downloads_dir() {
                Some(dir) => {
                    p["targetDir"] = Value::String(dir);
                }
                None => {
                    // USERPROFILE 等环境缺失（踩坑 #2 变体）：不能静默注入空目录，
                    // 否则 Core 拒绝时原因不明。直接给出明确拒绝。
                    return rejection(
                        native_messages::REJECTED,
                        "no_downloads_dir",
                        "无法确定用户下载目录（USERPROFILE/LOCALAPPDATA 缺失）",
                    );
                }
            }
        }
        let name_missing = p
            .get("filename")
            .and_then(Value::as_str)
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if name_missing {
            let url = p.get("url").and_then(Value::as_str).unwrap_or("");
            match filename_from_url(url) {
                Some(name) => {
                    p["filename"] = Value::String(name);
                }
                None => {
                    return rejection(
                        native_messages::REJECTED,
                        "no_filename",
                        "无法确定下载文件名（URL 中无可用的路径段）",
                    );
                }
            }
        }
        // Core 参数用 snake_case；扩展侧 camelCase 在此归一。
        normalize_params(&mut p);
        p
    } else {
        let mut p = incoming.clone();
        normalize_params(&mut p);
        p
    };

    match client.call(method, params) {
        Ok(result) => downstream(msg_type, &result),
        Err(e) => rejection(failure_type(msg_type), &e.code, &e.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[derive(Clone)]
    struct MockCoreClient {
        last_method: Option<String>,
        last_params: Option<Value>,
        reply: Result<Value, CoreError>,
    }

    impl MockCoreClient {
        fn ok(value: Value) -> Self {
            Self {
                last_method: None,
                last_params: None,
                reply: Ok(value),
            }
        }

        fn fail(code: &str) -> Self {
            Self {
                last_method: None,
                last_params: None,
                reply: Err(CoreError {
                    code: code.into(),
                    message: "mock failure".into(),
                }),
            }
        }
    }

    impl CoreClient for MockCoreClient {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, CoreError> {
            self.last_method = Some(method.into());
            self.last_params = Some(params);
            self.reply.clone()
        }
    }

    #[test]
    fn frame_uses_little_endian_length_prefix() {
        let mut out = Vec::new();
        write_message(&mut out, &serde_json::json!({"a": 1})).expect("write");
        let expected_len = out.len() - 4;
        assert_eq!(
            u32::from_le_bytes([out[0], out[1], out[2], out[3]]) as usize,
            expected_len
        );
        // 小端：长度 >= 256 时低字节在前。
        let mut big = Vec::new();
        let payload = "x".repeat(300);
        write_message(&mut big, &serde_json::Value::String(payload)).expect("write");
        let len = u32::from_le_bytes([big[0], big[1], big[2], big[3]]);
        assert!(len > 300);
        assert_eq!(big[0] as u32, len & 0xff);
    }

    #[test]
    fn frame_round_trip() {
        let original = serde_json::json!({"type": "probeSize", "url": "https://example.com/文件"});
        let mut buf = Vec::new();
        write_message(&mut buf, &original).expect("write");
        let mut cursor = Cursor::new(buf);
        let decoded = read_message(&mut cursor).expect("read").expect("not eof");
        assert_eq!(decoded, original);
        assert_eq!(read_message(&mut cursor).expect("read"), None);
    }

    #[test]
    fn frame_rejects_invalid_lengths_and_json() {
        // 长度 0。
        assert!(matches!(
            read_message(&mut Cursor::new([0u8, 0, 0, 0])),
            Err(ProtocolError::InvalidLength(0))
        ));
        // 超过 1 MiB。
        let too_big = (MAX_NATIVE_MESSAGE_BYTES as u32 + 1).to_le_bytes();
        assert!(matches!(
            read_message(&mut Cursor::new(too_big)),
            Err(ProtocolError::InvalidLength(_))
        ));
        // 合法长度但非法 JSON。
        let body = b"not json";
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(body);
        assert!(matches!(
            read_message(&mut Cursor::new(frame)),
            Err(ProtocolError::InvalidJson(_))
        ));
    }

    #[test]
    fn route_maps_probe_size_to_download_probe() {
        let mut client = MockCoreClient::ok(serde_json::json!({
            "final_url": "https://example.com/final",
            "bytes": 42,
            "supports_range": true,
        }));
        let incoming = serde_json::json!({"type": "probeSize", "url": "https://example.com"});
        let reply = route(&mut client, &incoming);

        assert_eq!(client.last_method.as_deref(), Some("download.probe"));
        assert_eq!(reply["type"], "size");
        assert_eq!(reply["bytes"], 42);
        assert_eq!(reply["supportsRange"], true);
        assert_eq!(reply["finalUrl"], "https://example.com/final");
    }

    /// takeOver 缺少 targetDir 时必须注入用户下载目录，且文件名能从 URL 推导。
    /// 这是浏览器 onCreated 阶段的常态（QiYou 实测两者都可能为空），
    /// 用桩客户端断言参数，避免用真实下载去验证（旧集成测试会污染下载目录）。
    #[test]
    fn take_over_injects_downloads_dir_when_missing() {
        let mut client = MockCoreClient::ok(serde_json::json!({ "task_id": "t-1" }));
        let reply = route(
            &mut client,
            &serde_json::json!({
                "type": "takeOver",
                "url": "https://example.com/pkg/file.zip",
                "totalBytes": 123,
            }),
        );
        assert_eq!(reply["type"], "accepted");
        let params = client.last_params.expect("params 必须转发给 Core");
        let dir = params["target_dir"].as_str().unwrap_or("");
        assert!(!dir.trim().is_empty(), "必须注入下载目录: {params}");
        assert_eq!(
            dir,
            downloads_dir().unwrap_or_default(),
            "注入的目录应与 Bridge 解析的用户下载目录一致"
        );
        assert_eq!(params["filename"], "file.zip", "文件名应从 URL 推导");
    }

    /// 空串 targetDir 等同缺失，也必须被注入（扩展可能传 ""）。
    #[test]
    fn take_over_treats_empty_target_dir_as_missing() {
        let mut client = MockCoreClient::ok(serde_json::json!({ "task_id": "t-2" }));
        let reply = route(
            &mut client,
            &serde_json::json!({
                "type": "takeOver",
                "url": "https://example.com/file.zip",
                "targetDir": "   ",
                "filename": "file.zip",
            }),
        );
        assert_eq!(reply["type"], "accepted");
        let params = client.last_params.expect("params");
        assert!(
            !params["target_dir"].as_str().unwrap_or("").trim().is_empty(),
            "空白 targetDir 必须被替换为真实下载目录"
        );
    }

    #[test]
    fn route_maps_take_over_and_status() {
        let mut client = MockCoreClient::ok(serde_json::json!({"task_id": "t-1"}));
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "takeOver", "url": "https://example.com"}),
        );
        assert_eq!(client.last_method.as_deref(), Some("download.start"));
        assert_eq!(reply["type"], "accepted");
        assert_eq!(reply["taskId"], "t-1");

        // P2-08：扩展 camelCase requestId 必须归一为 Core 的 request_id。
        let mut client = MockCoreClient::ok(serde_json::json!({"task_id": "t-1"}));
        let _ = route(
            &mut client,
            &serde_json::json!({
                "type": "takeOver",
                "url": "https://example.com",
                "requestId": "rq-abc",
                "handoffToken": "h-123",
                "totalBytes": 4096,
            }),
        );
        let sent = client.last_params.as_ref().expect("params");
        assert_eq!(sent["request_id"], "rq-abc");
        assert_eq!(sent["handoff_token"], "h-123");
        assert_eq!(sent["total_bytes"], 4096);

        let mut client = MockCoreClient::ok(serde_json::json!({
            "task_id": "t-1",
            "downloaded": 10,
            "total": 100,
            "speed_bps": 2048,
        }));
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "queryStatus", "taskId": "t-1"}),
        );
        assert_eq!(client.last_method.as_deref(), Some("download.status"));
        assert_eq!(reply["type"], "progress");
        assert_eq!(reply["speed"], 2048);
    }

    #[test]
    fn route_maps_cancel_to_failed_canceled() {
        // M-03：cancel 原映射为 completed（协议地雷——扩展会误当"文件已完成"）。
        // 现统一映射为 failed + code=canceled，与 queryStatus 的 canceled 分支一致。
        let mut client = MockCoreClient::ok(serde_json::json!({
            "task_id": "t-1",
            "path": "C:\\Downloads\\file.zip",
        }));
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "cancel", "taskId": "t-1"}),
        );
        assert_eq!(client.last_method.as_deref(), Some("download.cancel"));
        assert_eq!(reply["type"], "failed");
        assert_eq!(reply["code"], "canceled");
        assert_ne!(reply["type"], "completed", "取消不得冒充完成");
    }

    #[test]
    fn route_maps_query_status_terminal_states() {
        // M-03：queryStatus 必须按 Core state 映射终态，否则扩展的
        // completed/failed 分支永不可达，受理后失败不回退浏览器。
        let cases = [
            ("completed", "completed"),
            ("failed", "failed"),
            ("canceled", "failed"),
        ];
        for (state, expected_type) in cases {
            let mut client = MockCoreClient::ok(serde_json::json!({
                "task_id": "t-1",
                "state": state,
                "downloaded": 50,
                "total": 100,
                "speed_bps": 2048,
                "error": "disk full",
                "path": "C:\\Downloads\\file.zip",
            }));
            let reply = route(
                &mut client,
                &serde_json::json!({"type": "queryStatus", "taskId": "t-1"}),
            );
            assert_eq!(reply["type"], expected_type, "state={state}");
        }
        // running/pending 仍回 progress。
        let mut client = MockCoreClient::ok(serde_json::json!({
            "task_id": "t-1", "state": "running", "downloaded": 50, "total": 100, "speed_bps": 2048,
        }));
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "queryStatus", "taskId": "t-1"}),
        );
        assert_eq!(reply["type"], "progress");
    }

    #[test]
    fn route_turns_core_errors_into_typed_replies() {
        let mut client = MockCoreClient::fail("start_failed");
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "takeOver", "url": "https://example.com"}),
        );
        assert_eq!(reply["type"], "rejected");
        assert_eq!(reply["code"], "start_failed");

        let mut client = MockCoreClient::fail("task_not_found");
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "cancel", "taskId": "nope"}),
        );
        assert_eq!(reply["type"], "failed");
        assert_eq!(reply["code"], "task_not_found");
    }

    #[test]
    fn r06_check_basename_stays_inside_downloads_dir() {
        // R-06：扩展传入的相对路径不得越出下载目录，且非法字符与 Core 同语义。
        assert_eq!(check_basename("setup.exe"), "setup.exe");
        assert_eq!(check_basename("sub\\dir\\setup.exe"), "setup.exe");
        assert_eq!(check_basename("C:\\foo\\bar:baz?.exe"), "bar_baz_.exe");
        assert_eq!(check_basename(".."), "", "父目录没有文件基名，必须被拒绝");

        let mut client = MockCoreClient::ok(serde_json::json!({}));
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "checkFile", "filename": "definitely-not-exists-hypernet.bin"}),
        );
        assert_eq!(reply["type"], "fileStatus");
        assert_eq!(reply["exists"], false);
        assert!(client.last_method.is_none(), "checkFile 不得调用 Core RPC");
    }

    #[test]
    fn filename_from_url_decodes_and_sanitizes() {
        assert_eq!(
            filename_from_url("https://static.qiyou.cn/upload/20261126150845/client_channel/QiYouInstaller_7.4.1_337_channel10.exe?x=1#frag"),
            Some("QiYouInstaller_7.4.1_337_channel10.exe".to_string())
        );
        assert_eq!(
            filename_from_url("https://example.com/dir/My%20Setup%20(1).exe"),
            Some("My Setup (1).exe".to_string())
        );
        assert_eq!(filename_from_url("https://example.com/"), None);
    }

    #[test]
    fn route_fills_empty_filename_and_target_dir() {
        let mut client = MockCoreClient::ok(serde_json::json!({"task_id": "t-qiyou"}));
        let reply = route(
            &mut client,
            &serde_json::json!({
                "type": "takeOver",
                "url": "https://static.qiyou.cn/upload/20261126150845/client_channel/QiYouInstaller_7.4.1_337_channel10.exe",
                "filename": "",
                "referrer": "",
                "totalBytes": 110614056,
            }),
        );
        assert_eq!(reply["type"], "accepted");
        let params = client.last_params.expect("params captured");
        assert_eq!(
            params["filename"],
            "QiYouInstaller_7.4.1_337_channel10.exe"
        );
        assert!(
            params["target_dir"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        );
        assert_eq!(params["total_bytes"], 110614056);
    }

    #[test]
    fn route_rejects_missing_and_unknown_types() {
        let mut client = MockCoreClient::ok(serde_json::json!({}));
        let reply = route(&mut client, &serde_json::json!({"url": "x"}));
        assert_eq!(reply["code"], "missing_type");
        assert!(client.last_method.is_none());

        let reply = route(&mut client, &serde_json::json!({"type": "bogus"}));
        assert_eq!(reply["code"], "unknown_type");
        assert!(client.last_method.is_none());
    }

    #[test]
    fn stub_client_never_pretends_success() {
        let mut client = StubCoreClient;
        let reply = route(
            &mut client,
            &serde_json::json!({"type": "probeSize", "url": "https://example.com"}),
        );
        assert_eq!(reply["type"], "size");
        assert_eq!(reply["bytes"], Value::Null);
        assert_eq!(reply["code"], "not_connected");
    }
}
