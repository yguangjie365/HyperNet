//! HTTP 传输层：通过本机 `curl.exe` 发起 HEAD / Range 请求。
//!
//! 选型理由：curl 是 Windows 10/11 内置组件，原生支持 HTTPS(Schannel)、
//! 重定向、Range，避免为 P2 引入 reqwest + TLS 后端的新依赖（本机
//! reqwest 在 lock 中但无 TLS，且 crates.io 镜像不可用）。
//!
//! 所有请求直连（本步不接 Core 的 EgressBinder 出口绑定）。

use std::path::Path;
use std::process::{Command, Stdio};

use crate::chunks::Chunk;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    Spawn(String),
    /// curl 进程退出码非零（含 HTTP 4xx/5xx，配合 --fail）。
    CurlFailed(i32),
    Io(String),
    Parse(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(s) => write!(f, "curl 启动失败: {s}"),
            Self::CurlFailed(code) => write!(f, "curl 退出码 {code}"),
            Self::Io(s) => write!(f, "IO 错误: {s}"),
            Self::Parse(s) => write!(f, "解析失败: {s}"),
        }
    }
}

impl std::error::Error for HttpError {}

/// HEAD 探测结果：最终 URL、Content-Length、Range 支持与校验器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadInfo {
    pub final_url: String,
    pub bytes: Option<u64>,
    pub supports_range: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// curl `-w` 输出分隔符（ASCII Unit Separator，避免与响应头混淆）。
const SEP: &str = "\x1f";

/// HEAD 探测：`curl -I -L`，解析最后一跳响应头。
///
/// curl 的 `-I -L` 输出重定向链每一跳的响应头；取最后一块即最终响应。
/// `-w` 追加最终 URL 与 HTTP 码，便于解析。
pub fn probe_head(url: &str, exe: &str) -> Result<HeadInfo, HttpError> {
    let output = Command::new(exe)
        .args([
            "-I",
            "-L",
            "-s",
            "-S",
            // 强制直连：忽略 HTTP_PROXY/HTTPS_PROXY 环境变量（交接踩坑 P0-3），
            // 下载接管是独立通道，不能走系统代理。Schannel 吊销检查在本机
            // 离线 CRL 场景会失败（CRYPT_E_REVOCATION_OFFLINE），需跳过。
            "--noproxy",
            "*",
            "--ssl-no-revoke",
            "--connect-timeout",
            "10",
            "--max-time",
            "30",
            "-w",
            &format!("{SEP}%{{url_effective}}{SEP}%{{http_code}}"),
            url,
        ])
        .output()
        .map_err(|e| HttpError::Spawn(e.to_string()))?;

    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.rsplitn(3, SEP);
    let http_code = parts.next().unwrap_or("").trim().to_string();
    let final_url = parts.next().unwrap_or("").trim().to_string();
    let headers = parts.next().unwrap_or("").to_string();

    let code_num: u16 = http_code.parse().map_err(|e| {
        HttpError::Parse(format!("http_code 解析失败 '{http_code}': {e}"))
    })?;
    if !(200..400).contains(&code_num) {
        return Err(HttpError::CurlFailed(code_num as i32));
    }

    // 按空行分块，取最后一块（最终响应的头）。
    // Split 不是 DoubleEndedIterator，改用 rfind 定位最后一块的起点。
    let last_block = headers
        .split("\r\n\r\n")
        .filter(|b| !b.trim().is_empty())
        .last()
        .unwrap_or("");

    let mut bytes = None;
    let mut supports_range = false;
    let mut etag = None;
    let mut last_modified = None;
    for line in last_block.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            bytes = v.trim().parse::<u64>().ok();
        } else if let Some(v) = lower.strip_prefix("accept-ranges:") {
            supports_range = v.trim().eq_ignore_ascii_case("bytes");
        } else if let Some(v) = lower.strip_prefix("etag:") {
            etag = Some(v.trim().to_string());
        } else if let Some(v) = lower.strip_prefix("last-modified:") {
            last_modified = Some(v.trim().to_string());
        }
    }

    Ok(HeadInfo {
        final_url: if final_url.is_empty() {
            url.to_string()
        } else {
            final_url
        },
        bytes,
        supports_range,
        etag,
        last_modified,
    })
}

/// 下载单个 Range 块。curl 的 stdout 直接写到传入的文件句柄
/// （调用方已按偏移定位文件指针），避免整块读入内存。
pub fn download_chunk(
    url: &str,
    chunk: &Chunk,
    out: &std::fs::File,
    exe: &str,
) -> Result<(), HttpError> {
    let range = format!("{}-{}", chunk.start, chunk.end);
    let status = Command::new(exe)
        .args([
            "-s",
            "-S",
            "--fail",
            "-L",
            "--noproxy",
            "*",
            "--ssl-no-revoke",
            "--connect-timeout",
            "10",
            // 单块 30s 超时：服务器对 Range 限速时可快速判定并降级单流，
            // 避免 300s 长等待拖死整个任务（voidtools 实测 14KB/s）。
            "--max-time",
            "30",
            "-r",
            &range,
            url,
        ])
        .stdout(Stdio::from(
            out.try_clone().map_err(|e| HttpError::Io(e.to_string()))?,
        ))
        .stderr(Stdio::null())
        .status()
        .map_err(|e| HttpError::Spawn(e.to_string()))?;

    if status.success() {
        Ok(())
    } else {
        Err(HttpError::CurlFailed(status.code().unwrap_or(-1)))
    }
}

/// 单流下载（不支持 Range / 无 Content-Length 时的降级路径）。
pub fn download_whole(url: &str, out: &std::fs::File, exe: &str) -> Result<(), HttpError> {
    let status = Command::new(exe)
        .args([
            "-s",
            "-S",
            "--fail",
            "-L",
            "--noproxy",
            "*",
            "--ssl-no-revoke",
            "--connect-timeout",
            "10",
            "--max-time",
            "3600",
            url,
        ])
        .stdout(Stdio::from(
            out.try_clone().map_err(|e| HttpError::Io(e.to_string()))?,
        ))
        .stderr(Stdio::null())
        .status()
        .map_err(|e| HttpError::Spawn(e.to_string()))?;

    if status.success() {
        Ok(())
    } else {
        Err(HttpError::CurlFailed(status.code().unwrap_or(-1)))
    }
}

/// 定位 curl：优先 PATH，其次 System32。
pub fn find_curl() -> Option<String> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("curl.exe");
            if candidate.exists() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }
    let system32 = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    let candidate = Path::new(&system32).join("System32").join("curl.exe");
    if candidate.exists() {
        return Some(candidate.to_string_lossy().to_string());
    }
    None
}
