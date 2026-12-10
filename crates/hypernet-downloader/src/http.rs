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
    /// curl 失败：携带退出码与 stderr 诊断文本（http_code=000 表示连接失败）。
    CurlFailed { code: i32, stderr: String },
    Io(String),
    Parse(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(s) => write!(f, "curl 启动失败: {s}"),
            Self::CurlFailed { code, stderr } => {
                if stderr.is_empty() {
                    write!(f, "curl 失败（code={code}）")
                } else {
                    write!(f, "curl 失败（code={code}）: {stderr}")
                }
            }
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

/// 通用浏览器 UA：部分 CDN（实测 NVIDIA cn.download）拒绝 `curl/x` UA 的
/// GET（HEAD 反而放行），伪装主流浏览器 UA 是下载器的行业惯例。
/// 站点特定的 Referer 由调用方按 `referrer` 参数另行附加。
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 组装公共参数（直连/UA/超时），`referrer` 非空时附加 `-e`。
fn base_args(cmd: &mut Command, referrer: Option<&str>) {
    cmd.args([
        "-s",
        "-S",
        "--noproxy",
        "*",
        "--ssl-no-revoke",
        "--connect-timeout",
        "10",
        "-A",
        BROWSER_UA,
    ]);
    if let Some(r) = referrer.filter(|s| !s.trim().is_empty()) {
        cmd.arg("-e").arg(r);
    }
}

/// HEAD 探测：`curl -I -L`，解析最后一跳响应头。
///
/// curl 的 `-I -L` 输出重定向链每一跳的响应头；取最后一块即最终响应。
/// `-w` 追加最终 URL 与 HTTP 码，便于解析。
pub fn probe_head(url: &str, exe: &str, referrer: Option<&str>) -> Result<HeadInfo, HttpError> {
    // 国际站点直连存在瞬时抖动（实测 python.org 偶发连接超时），重试一次。
    let mut last_err = None;
    for attempt in 0..2 {
        match probe_head_once(url, exe, referrer) {
            Ok(info) => return Ok(info),
            Err(e) => {
                last_err = Some(e);
                if attempt == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        }
    }
    Err(last_err.expect("at least one attempt"))
}

fn probe_head_once(url: &str, exe: &str, referrer: Option<&str>) -> Result<HeadInfo, HttpError> {
    let mut cmd = Command::new(exe);
    cmd.args(["-I", "-L"]);
    // 强制直连：忽略 HTTP_PROXY/HTTPS_PROXY 环境变量（交接踩坑 P0-3），
    // 下载接管是独立通道，不能走系统代理。
    base_args(&mut cmd, referrer);
    cmd.args(["--max-time", "30"]);
    cmd.arg("-w")
        .arg(format!("{SEP}%{{url_effective}}{SEP}%{{http_code}}"))
        .arg(url);
    let output = cmd.output().map_err(|e| HttpError::Spawn(e.to_string()))?;

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.rsplitn(3, SEP);
    let http_code = parts.next().unwrap_or("").trim().to_string();
    let final_url = parts.next().unwrap_or("").trim().to_string();
    let headers = parts.next().unwrap_or("").to_string();

    let code_num: u16 = http_code.parse().map_err(|e| {
        HttpError::Parse(format!("http_code 解析失败 '{http_code}': {e}; stderr={stderr}"))
    })?;
    if !(200..400).contains(&code_num) {
        // code=000 表示连接层失败（DNS/超时/拒绝），带上 stderr 便于诊断。
        return Err(HttpError::CurlFailed {
            code: code_num as i32,
            stderr,
        });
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
///
/// `interface_ip`: Some(ip) 时用 `--interface` 绑定源地址（出口绑定，
/// 实测语义见 CHANGELOG v4.16/§绑定验证）；None = 直连。
pub fn download_chunk(
    url: &str,
    chunk: &Chunk,
    out: &std::fs::File,
    exe: &str,
    interface_ip: Option<&str>,
    referrer: Option<&str>,
) -> Result<(), HttpError> {
    let range = format!("{}-{}", chunk.start, chunk.end);
    let mut cmd = Command::new(exe);
    cmd.args(["--fail", "-L"]);
    base_args(&mut cmd, referrer);
    // 单块 30s 超时：服务器对 Range 限速时可快速判定并降级单流，
    // 避免 300s 长等待拖死整个任务（voidtools 实测 14KB/s）。
    cmd.args(["--max-time", "30", "-r", &range]);
    if let Some(ip) = interface_ip {
        cmd.arg("--interface").arg(ip);
    }
    cmd.arg(url);
    // stdout 重定向到文件句柄；stderr 用 piped 收集诊断信息。
    // wait_with_output 只捕获 piped 的 stderr，不干扰已重定向的 stdout。
    let output = cmd
        .stdout(Stdio::from(
            out.try_clone().map_err(|e| HttpError::Io(e.to_string()))?,
        ))
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| HttpError::Spawn(e.to_string()))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(HttpError::CurlFailed {
            code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        })
    }
}

/// 单流下载（不支持 Range / 无 Content-Length 时的降级路径）。
/// 单流下载（不支持 Range / 无 Content-Length 时的降级路径）。
///
/// 两级回退：绑定出口失败（curl 45，本地绑定错误）→ 直连重试一次。
pub fn download_whole(
    url: &str,
    out: &std::fs::File,
    exe: &str,
    interface_ip: Option<&str>,
    referrer: Option<&str>,
) -> Result<(), HttpError> {
    let attempt = |ip: Option<&str>| -> Result<(), HttpError> {
        let mut cmd = Command::new(exe);
        cmd.arg("--fail").arg("-L");
        base_args(&mut cmd, referrer);
        cmd.arg("--max-time").arg("3600");
        if let Some(ip) = ip {
            cmd.arg("--interface").arg(ip);
        }
        cmd.arg(url);
        let output = cmd
            .stdout(Stdio::from(
                out.try_clone().map_err(|e| HttpError::Io(e.to_string()))?,
            ))
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| HttpError::Spawn(e.to_string()))?;

        if output.status.success() {
            Ok(())
        } else {
            Err(HttpError::CurlFailed {
                code: output.status.code().unwrap_or(-1),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    };

    match attempt(interface_ip) {
        Ok(()) => Ok(()),
        Err(HttpError::CurlFailed { code: 45, stderr }) => {
            // 本地绑定失败（源 IP 不存在/接口不可用）→ 直连重试。
            attempt(None).map_err(|e| match e {
                HttpError::CurlFailed { code, stderr: s2 } => HttpError::CurlFailed {
                    code,
                    stderr: format!(
                        "绑定 {} 失败: {stderr}; 直连重试: {s2}",
                        interface_ip.unwrap_or("?")
                    ),
                },
                other => other,
            })
        }
        Err(other) => Err(other),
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
