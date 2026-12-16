//! HTTP 传输层：通过本机 `curl.exe` 发起 GET Range / HEAD 请求。
//!
//! 选型理由：curl 是 Windows 10/11 内置组件，原生支持 HTTPS(Schannel)、
//! 重定向、Range，避免为 P2 引入 reqwest + TLS 后端的新依赖（本机
//! reqwest 在 lock 中但无 TLS，且 crates.io 镜像不可用）。
//!
//! 探测策略（借鉴 Plexo `probe.ts`）：先发 `GET Range 0-1023`，以真实的
//! 206 响应验证分块能力；HEAD 200 但 GET 403 的站点（实测 NVIDIA CDN）
//! 因此能在接管前暴露。Range 探测失败才回退 HEAD。
//!
//! 所有请求直连，出口绑定由调用方通过 `--interface` 注入。

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::chunks::Chunk;

/// 是否需要在后续 curl 调用中追加 `--ssl-no-revoke`。
///
/// 默认不加：实测部分 CDN（JetBrains 中国 CDN / Cloudflare）看到该参数会
/// 直接返回 404；而它原本只是为「离线 CRL」兜底。这里改为**遇到证书吊销
/// 检查失败时自动置位**，后续调用（含重试）自动带上，兼顾兼容性与离线。
static SSL_NO_REVOKE: AtomicBool = AtomicBool::new(false);

fn ssl_no_revoke_enabled() -> bool {
    SSL_NO_REVOKE.load(Ordering::Acquire)
        || std::env::var("HYPERNET_SSL_NO_REVOKE")
            .map(|v| !v.trim().eq_ignore_ascii_case("0"))
            .unwrap_or(false)
}

fn note_curl_stderr(stderr: &str) {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("revocation")
        || lower.contains("revoked")
        || lower.contains("crl")
        || (lower.contains("schannel") && lower.contains("revok"))
    {
        SSL_NO_REVOKE.store(true, Ordering::Release);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    Spawn(String),
    /// curl 失败：携带退出码与 stderr 诊断文本（http_code=000 表示连接失败）。
    CurlFailed { code: i32, stderr: String },
    Io(String),
    Parse(String),
    /// P2-03：`If-Range` 校验器不匹配（服务端回 200 而非 206，
    /// 响应体是完整文件），必须作废续传字节并从头重下。
    ValidatorChanged,
    /// 审查⑤：服务端对 `Range` 请求回 200（忽略分块），curl 已把整个
    /// 文件写进当前块偏移。分块计划必须立即放弃并降级单流，否则相邻
    /// 块的盘上数据被静默覆盖。携带实际收到的状态码。
    RangeIgnored(u16),
    /// N-06：用户取消，curl 子进程已被终止。
    Cancelled,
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
            Self::ValidatorChanged => write!(f, "If-Range 校验器不匹配（服务端返回 200）"),
            Self::RangeIgnored(code) => write!(f, "服务端忽略 Range 请求（HTTP {code}）"),
            Self::Cancelled => write!(f, "下载已取消"),
        }
    }
}

impl std::error::Error for HttpError {}

/// 探测结果：最终 URL、Content-Length、Range 支持与校验器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadInfo {
    pub final_url: String,
    pub bytes: Option<u64>,
    pub supports_range: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// 是否由真实 `GET Range` 206 验证得出（false = HEAD 兜底）。
    pub via_range: bool,
}

/// 浏览器请求上下文：认证 Cookie、来源页、真实 UA 与额外请求头。
///
/// 传输层只按最终 URL 的主机名筛选 Cookie，避免把登录态发给重定向后的
/// 第三方域名（Plexo `requestHeaders()` 的 RFC 6265 简化版）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestContext {
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    /// 来自 `chrome.cookies.getAll({ url })`；domain 用于跨 host 过滤。
    pub cookies: Vec<Cookie>,
    /// 扩展透传的额外请求头；hop-by-hop 头由传输层过滤。
    pub headers: Vec<(String, String)>,
}

impl RequestContext {
    /// 仅带 Referer 的上下文，保持旧调用点可用。
    pub fn from_referrer(referrer: Option<&str>) -> Self {
        Self {
            referrer: referrer
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            ..Default::default()
        }
    }

    /// 按 RFC 6265 的作用域规则过滤 Cookie：主机（含 host-only 精确匹配）、
    /// Secure 与 Path 三项同时满足才保留。
    ///
    /// 早期实现只比对主机后缀，导致三类越界：host-only Cookie 被发给子域、
    /// Secure Cookie 被发给 HTTP、路径受限 Cookie 被发给任意路径（HN-01）。
    pub fn for_url(&self, url: &str) -> Self {
        let target = UrlParts::parse(url);
        let mut out = self.clone();
        out.cookies.retain(|cookie| cookie_applies(cookie, &target));
        out
    }

    /// 仅单测断言用；运行时 Cookie 走临时文件交给 curl 逐跳过滤。
    #[allow(dead_code)]
    fn cookie_header(&self) -> Option<String> {
        if self.cookies.is_empty() {
            return None;
        }
        let joined = self
            .cookies
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ");
        Some(joined)
    }
}
/// 单个浏览器 Cookie（完整作用域属性，用于逐跳发送判定）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    /// Path 作用域；空串等价 `/`。
    pub path: String,
    /// Secure 属性：只允许 HTTPS。
    pub secure: bool,
    /// 无 Domain 属性（host-only）：只发给精确主机，不含子域。
    pub host_only: bool,
}

/// URL 中与 Cookie 判定相关的三个部分。
struct UrlParts<'a> {
    scheme: &'a str,
    host: String,
    path: &'a str,
}

impl<'a> UrlParts<'a> {
    fn parse(url: &'a str) -> Self {
        let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
        let after_authority = rest.strip_prefix(authority).unwrap_or("");
        let path = after_authority.split(['?', '#']).next().unwrap_or("");
        Self {
            scheme,
            host: host.trim_end_matches('.').to_ascii_lowercase(),
            path: if path.is_empty() { "/" } else { path },
        }
    }
}

/// RFC 6265 §5.4 的简化发送判定：域名边界 + Secure + Path 前缀。
fn cookie_applies(cookie: &Cookie, target: &UrlParts<'_>) -> bool {
    let domain = cookie
        .domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host_ok = if domain.is_empty() {
        // 无域名信息无法安全判定跨主机边界，保守地不发送。
        // 扩展经 `chrome.cookies.getAll` 采集时 domain 必非空。
        false
    } else if cookie.host_only {
        // host-only：只允许精确主机，子域一律不发送。
        target.host == domain
    } else {
        target.host == domain || target.host.ends_with(&format!(".{domain}"))
    };
    if !host_ok {
        return false;
    }
    if cookie.secure && !target.scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let cpath = cookie.path.trim();
    if !cpath.is_empty() && cpath != "/" {
        let matched = target.path.starts_with(cpath)
            && (cpath.ends_with('/')
                || target.path.len() == cpath.len()
                || target.path.as_bytes().get(cpath.len()) == Some(&b'/'));
        if !matched {
            return false;
        }
    }
    true
}

/// 临时 Netscape cookie 文件的 RAII 句柄：curl 运行期间存在，Drop 时删除。
///
/// 用文件而不是 `-H "Cookie: ..."`，是为了让 curl 自己在 `-L` 的每一跳
/// 重定向上按 domain / path / secure 重新匹配——`-H` 是原样附加，无法
/// 阻止跨主机或 HTTPS→HTTP 降级时继续携带登录态（HN-01）。
struct CookieJarFile(Option<std::path::PathBuf>);

impl Drop for CookieJarFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 把已过滤的 Cookie 写成 Netscape 格式临时文件；无可用条目时返回空句柄。
fn write_cookie_file(cookies: &[Cookie]) -> CookieJarFile {
    if cookies.is_empty() {
        return CookieJarFile(None);
    }
    let mut body = String::from("# Netscape HTTP Cookie File\n");
    let mut written = 0usize;
    for c in cookies {
        // 控制字符会破坏制表符分隔格式；这类条目宁可不发。
        if c.name.is_empty()
            || c.name.contains(['\t', '\r', '\n'])
            || c.value.contains(['\t', '\r', '\n'])
        {
            continue;
        }
        let domain = c
            .domain
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.');
        if domain.is_empty() {
            continue;
        }
        let (domain_field, include_subdomains) = if c.host_only {
            (domain.to_string(), "FALSE")
        } else {
            (format!(".{domain}"), "TRUE")
        };
        let path = if c.path.trim().is_empty() {
            "/"
        } else {
            c.path.trim()
        };
        body.push_str(&format!(
            "{domain_field}\t{include_subdomains}\t{path}\t{}\t0\t{}\t{}\n",
            if c.secure { "TRUE" } else { "FALSE" },
            c.name,
            c.value
        ));
        written += 1;
    }
    if written == 0 {
        return CookieJarFile(None);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "hypernet-cookies-{}-{nanos}.txt",
        std::process::id()
    ));
    if std::fs::write(&path, body).is_err() {
        return CookieJarFile(None);
    }
    CookieJarFile(Some(path))
}

/// 从 URL 提取小写主机名；不引入 url crate，只取 authority 中的 host 部分。
/// 公开给下载引擎用于按主机动态并发窗口的键。
pub fn host_of(url: &str) -> Option<&str> {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let without_user = authority.rsplit('@').next().unwrap_or(authority);
    let host = without_user
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(without_user);
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// 这些头由 curl 自己管理或属于 hop-by-hop，扩展传入时一律忽略。
pub(crate) fn is_hop_by_header(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "host"
            | "connection"
            | "content-length"
            | "transfer-encoding"
            |         "range"
            | "cookie"
            | "proxy-authorization"
            | "expect"
            | "upgrade"
            // P2-02：内容编码由本模块固定为 identity，禁止外部头覆盖，
            // 否则 curl 可能自动解压导致 Range 分块字节数与磁盘偏移不一致。
            | "accept-encoding"
    )
}

/// 组装公共参数（直连/UA/Referer/Cookie/额外头）。
///
/// 返回的 [`CookieJarFile`] 必须在 curl 运行期间存活（调用方用 `let _jar`
/// 持有），curl 会在每一跳重定向上按文件内的 domain/path/secure 重新匹配。
fn base_args(cmd: &mut Command, ctx: &RequestContext) -> CookieJarFile {
    let ua = ctx
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(BROWSER_UA);
    cmd.args([
        "-s",
        "-S",
        "--noproxy",
        "*",
        "--connect-timeout",
        "10",
        "-A",
        ua,
        // P2-02：强制 identity。curl 默认不自动解压，但显式声明可防止
        // 服务端/中间层按浏览器头返回 gzip 后分块拼接损坏。
        "-H",
        "Accept-Encoding: identity",
    ]);
    if ssl_no_revoke_enabled() {
        cmd.arg("--ssl-no-revoke");
    }
    if let Some(r) = ctx.referrer.as_deref().filter(|s| !s.trim().is_empty()) {
        cmd.arg("-e").arg(r);
    }
    // HN-01：Cookie 写临时 Netscape 文件并交给 curl 的 cookie 引擎，
    // 让 `-L` 的每一跳都按 domain/path/secure 重新匹配；不再用
    // `-H "Cookie: ..."` 原样附加（那会把登录态带过重定向边界）。
    let jar = write_cookie_file(&ctx.cookies);
    if let Some(path) = &jar.0 {
        cmd.arg("-b").arg(path);
    }
    for (name, value) in &ctx.headers {
        if name.trim().is_empty() || is_hop_by_header(name) {
            continue;
        }
        cmd.args(["-H", &format!("{}: {}", name.trim(), value)]);
    }
    jar
}

/// 探测用临时文件名：进程 ID + 纳秒时间戳，避免并发任务互相覆盖。
fn temp_probe_paths() -> (std::path::PathBuf, std::path::PathBuf) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stem = format!("hypernet-probe-{}-{nanos}", std::process::id());
    let dir = std::env::temp_dir();
    (dir.join(format!("{stem}.hdr")), dir.join(format!("{stem}.body")))
}

/// curl `-w` 输出分隔符（ASCII Unit Separator，避免与响应头混淆）。
const SEP: &str = "\x1f";

/// 通用浏览器 UA：部分 CDN（实测 NVIDIA cn.download）拒绝 `curl/x` UA 的
/// GET（HEAD 反而放行），伪装主流浏览器 UA 是下载器的行业惯例。
/// 站点特定的 Referer 由调用方按 `referrer` 参数另行附加。
pub(crate) const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// HEAD 探测：`curl -I -L`，解析最后一跳响应头。
///
/// curl 的 `-I -L` 输出重定向链每一跳的响应头；取最后一块即最终响应。
/// `-w` 追加最终 URL 与 HTTP 码，便于解析。
pub fn probe_head(url: &str, exe: &str, referrer: Option<&str>) -> Result<HeadInfo, HttpError> {
    probe_head_ctx(url, exe, &RequestContext::from_referrer(referrer), None)
}

/// 带完整浏览器上下文的 HEAD 探测（重试一次）。
pub fn probe_head_ctx(
    url: &str,
    exe: &str,
    ctx: &RequestContext,
    cancel: Option<&AtomicBool>,
) -> Result<HeadInfo, HttpError> {
    // 国际站点直连存在瞬时抖动（实测 python.org 偶发连接超时），重试一次。
    let mut last_err = None;
    for attempt in 0..2 {
        match probe_head_once(url, exe, ctx, cancel) {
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

fn probe_head_once(
    url: &str,
    exe: &str,
    ctx: &RequestContext,
    cancel: Option<&AtomicBool>,
) -> Result<HeadInfo, HttpError> {
    let mut cmd = Command::new(exe);
    cmd.args(["-I", "-L"]);
    add_safe_redirect_args(&mut cmd);
    // 强制直连：忽略 HTTP_PROXY/HTTPS_PROXY 环境变量（交接踩坑 P0-3），
    // 下载接管是独立通道，不能走系统代理。
    let _jar = base_args(&mut cmd, ctx);
    cmd.args(["--max-time", "30"]);
    cmd.arg("-w")
        .arg(format!("{SEP}%{{url_effective}}{SEP}%{{http_code}}"))
        .arg(url);
    // N-06：探测同样可取消，避免取消后还要等 30s。
    let (_status_exit, stdout_bytes, stderr_bytes) = run_curl_capture(&mut cmd, cancel)?;

    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    let text = String::from_utf8_lossy(&stdout_bytes);
    let (code_num, final_url, headers) = parse_writeout(&text, &stderr)?;
    if !(200..400).contains(&code_num) {
        return Err(HttpError::CurlFailed {
            code: code_num as i32,
            stderr,
        });
    }

    let (bytes, supports_range, etag, last_modified) = parse_probe_headers(&headers, false);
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
        via_range: false,
    })
}

/// 解析 `curl -w` 追加在 stdout 末尾的元数据。
fn parse_writeout(text: &str, stderr: &str) -> Result<(u16, String, String), HttpError> {
    let mut parts = text.rsplitn(3, SEP);
    let http_code = parts.next().unwrap_or("").trim().to_string();
    let final_url = parts.next().unwrap_or("").trim().to_string();
    let headers = parts.next().unwrap_or("").to_string();
    let code = http_code.parse::<u16>().map_err(|e| {
        HttpError::Parse(format!("http_code 解析失败 '{http_code}': {e}; stderr={stderr}"))
    })?;
    Ok((code, final_url, headers))
}

/// 从响应头块解析大小、Range 支持与校验器。
///
/// `from_range=true` 时优先使用 `Content-Range: bytes a-b/total` 的 total，
/// 因为 206 响应的 `Content-Length` 只是所请求区间的长度。
fn parse_probe_headers(raw: &str, from_range: bool) -> (Option<u64>, bool, Option<String>, Option<String>) {
    let last_block = raw
        .split("\r\n\r\n")
        .filter(|b| !b.trim().is_empty())
        .last()
        .unwrap_or("");

    let mut bytes = None;
    let mut content_range_total = None;
    let mut supports_range = false;
    let mut etag = None;
    let mut last_modified = None;
    for line in last_block.lines() {
        // M-07：头名大小写不敏感，但**值必须取自原始行**。ETag 是不透明
        // 字节串，强比较逐字节相等（RFC 9110 §8.8.3.2）；把整行 lowercase
        // 会把大写 ETag 改写，导致 If-Range 对大小写敏感服务器（IIS 等）
        // 永远失配、跨会话续传全量重下。Last-Modified 同理取原值。
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "content-range" => {
                if let Some(total) = value.rsplit('/').next() {
                    if total != "*" {
                        content_range_total = total.trim().parse::<u64>().ok();
                    }
                }
            }
            "content-length" => bytes = value.parse::<u64>().ok(),
            "accept-ranges" => supports_range = value.eq_ignore_ascii_case("bytes"),
            "etag" => etag = Some(value.to_string()),
            "last-modified" => last_modified = Some(value.to_string()),
            _ => {}
        }
    }

    if from_range {
        if content_range_total.is_some() {
            bytes = content_range_total;
            supports_range = true;
        }
    } else if supports_range && bytes.is_none() {
        bytes = content_range_total;
    }
    (bytes, supports_range, etag, last_modified)
}

/// GET Range 探针：`curl -r 0-1023`，以真实 206 验证 Range 能力。
///
/// 相比 HEAD 的优势：HEAD 200 / GET 403 的 CDN 在接管前即可暴露；
/// 部分服务器只在 GET 上返回 `Accept-Ranges`。失败时由 [`probe`] 回退 HEAD。
pub fn probe_range(url: &str, exe: &str, ctx: &RequestContext) -> Result<HeadInfo, HttpError> {
    probe_range_with(url, exe, ctx, None, None).map(|(info, _)| info)
}

/// 带 `If-Range` 的 Range 探针。返回 `(HeadInfo, 最终 HTTP 状态码)`：
/// 校验器匹配服务端回 206，不匹配回 200（响应体为完整文件）。
fn probe_range_with(
    url: &str,
    exe: &str,
    ctx: &RequestContext,
    if_range: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<(HeadInfo, u16), HttpError> {
    let (header_path, body_path) = temp_probe_paths();
    let mut cmd = Command::new(exe);
    // 不加 --fail：403 的响应头仍要读出来供诊断。
    cmd.args(["-L", "-r", "0-1023"]);
    add_safe_redirect_args(&mut cmd);
    let _jar = base_args(&mut cmd, ctx);
    if let Some(validator) = if_range {
        cmd.args(["-H", &format!("If-Range: {validator}")]);
    }
    cmd.args(["--max-time", "30", "-D"])
        .arg(&header_path)
        .arg("-o")
        .arg(&body_path);
    cmd.arg("-w")
        .arg(format!("{SEP}%{{url_effective}}{SEP}%{{http_code}}"))
        .arg(url);

    let (_status_exit, stdout_bytes, stderr_bytes) = run_curl_capture(&mut cmd, cancel)?;
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    let text = String::from_utf8_lossy(&stdout_bytes);
    let (code, final_url, _) = parse_writeout(&text, &stderr)?;
    let raw_headers = std::fs::read_to_string(&header_path).unwrap_or_default();
    let _ = std::fs::remove_file(&header_path);
    let _ = std::fs::remove_file(&body_path);

    if !(200..300).contains(&code) {
        return Err(HttpError::CurlFailed {
            code: code as i32,
            stderr,
        });
    }
    let (bytes, supports_range, etag, last_modified) = parse_probe_headers(&raw_headers, true);
    Ok((
        HeadInfo {
            final_url: if final_url.is_empty() {
                url.to_string()
            } else {
                final_url
            },
            bytes,
            supports_range,
            etag,
            last_modified,
            via_range: true,
        },
        code,
    ))
}

/// P2-03：用强校验器向服务端验证续传一致性。
/// `Some(true)` = 206 校验器匹配；`Some(false)` = 200 资源已变更；
/// `None` = 探测不可用（保守地不续传）。
pub fn if_range_matches(
    url: &str,
    exe: &str,
    ctx: &RequestContext,
    validator: &str,
    cancel: Option<&AtomicBool>,
) -> Option<bool> {
    probe_range_with(url, exe, ctx, Some(validator), cancel)
        .ok()
        .map(|(_, code)| code == 206)
}

/// 出口可达性预检（坏出口剔除的前置步骤）。
///
/// 用短超时的 HEAD 请求绑定指定出口探测目标主机：
/// - `Some(false)`：**确定不可达**（curl 6=域名解析失败 / 7=连接失败 /
///   28=超时）。这类出口若参与分块，每块都要等 30s 超时才失败。
/// - `Some(true)`：拿到 HTTP 响应（含 4xx/5xx），链路本身通。
/// - `None`：无法判定（curl 被异常终止、输出无法解析）。调用方必须保留，
///   避免把「服务端不喜欢 HEAD」误判成链路故障。
///
/// 预检只求快：`--connect-timeout 2 --max-time 3`，最坏给任务增加 3s 启动
/// 延迟，远小于一个块的 30s 超时。
pub fn egress_probe(
    url: &str,
    exe: &str,
    interface_ip: &str,
    ctx: &RequestContext,
    cancel: Option<&AtomicBool>,
) -> Option<bool> {
    let mut cmd = Command::new(exe);
    // -I：HEAD，不下载正文；-L：跟随重定向（与真实下载一致）。
    cmd.args(["-I", "-L"]);
    add_safe_redirect_args(&mut cmd);
    let _jar = base_args(&mut cmd, ctx);
    cmd.args(["--interface", interface_ip]);
    cmd.args(["--connect-timeout", "2", "--max-time", "3"]);
    cmd.args(["-o"]).arg(if cfg!(windows) { "NUL" } else { "/dev/null" });
    cmd.arg("-w").arg("%{http_code}");
    cmd.arg(url);

    match run_curl_capture(&mut cmd, cancel) {
        Ok((status, stdout, stderr)) => {
            let exit = status.code().unwrap_or(-1);
            let err_text = String::from_utf8_lossy(&stderr).to_ascii_lowercase();
            if matches!(exit, 6 | 7) {
                return Some(false);
            }
            // 超时要区分「连不上」与「服务端慢」：后者 stderr 会带 bytes
            // received（已收到部分响应），链路是通的，不能判死。
            if exit == 28 {
                let connect_failed = err_text.contains("failed to connect")
                    || err_text.contains("connection timed out")
                    || err_text.contains("could not resolve");
                return if connect_failed { Some(false) } else { None };
            }
            let code = String::from_utf8_lossy(&stdout).trim().parse::<u16>().ok();
            match code {
                // 拿到任意 HTTP 状态码即证明链路可达（403/405 也不代表链路坏）。
                Some(c) if c >= 100 => Some(true),
                _ => None,
            }
        }
        Err(HttpError::Cancelled) => Some(false),
        Err(_) => None,
    }
}

/// 统一探测入口：先 GET Range，失败回退 HEAD（Plexo `probe.ts` 的可复用结论）。
pub fn probe(
    url: &str,
    exe: &str,
    ctx: &RequestContext,
    cancel: Option<&AtomicBool>,
) -> Result<HeadInfo, HttpError> {
    match probe_range_with(url, exe, ctx, None, cancel) {
        Ok((info, _)) if info.bytes.is_some() => Ok(info),
        Ok(_) | Err(_) => probe_head_ctx(url, exe, ctx, cancel),
    }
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
    download_chunk_ctx(
        url,
        chunk,
        out,
        exe,
        interface_ip,
        &RequestContext::from_referrer(referrer),
        None,
        None,
    )
}

/// 从 curl `-D` 抓取的响应头块中取最后一跳的 HTTP 状态码（跟随重定向链）。
fn last_http_status(raw: &str) -> Option<u16> {
    raw.lines()
        .rev()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("HTTP/")?;
            rest.split_whitespace().nth(1)?.parse::<u16>().ok()
        })
}

/// 带完整浏览器上下文的 Range 块下载。
///
/// `if_range`: P2-03 续传校验器（强 ETag）。服务端回 206 才写入正确块；
/// 回 200 意味着资源已变更、响应体是完整文件，返回 [`HttpError::ValidatorChanged`]
/// 由引擎作废全部续传字节后重下。
/// 运行 curl 并支持取消（N-06）。
///
/// 原实现用 `.output()` 阻塞等待，取消只能等 curl 自己结束（块 30s、
/// 单流 3600s）；UI 已显示取消、磁盘却仍被写。这里改为 spawn + 轮询
/// `try_wait`，取消时立即 kill。
fn run_curl(
    cmd: &mut Command,
    cancel: Option<&AtomicBool>,
) -> Result<(ExitStatus, Vec<u8>), HttpError> {
    let mut child = cmd
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| HttpError::Spawn(e.to_string()))?;
    // 后台读 stderr，避免管道写满让 curl 阻塞。
    let reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    loop {
        if let Some(c) = cancel {
            if c.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(HttpError::Cancelled);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let err = reader
                    .map(|r| r.join().unwrap_or_default())
                    .unwrap_or_default();
                note_curl_stderr(&String::from_utf8_lossy(&err));
                return Ok((status, err));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(HttpError::Io(e.to_string())),
        }
    }
}

/// 运行 curl 并捕获 stdout + stderr，支持取消（N-06，探测用）。
///
/// 与 [`run_curl`] 的区别：探测需要读取 `-w` 输出的最终 URL 与状态码，
/// 因此这里把 stdout 也接成管道并在后台读取，避免管道写满阻塞。
fn run_curl_capture(
    cmd: &mut Command,
    cancel: Option<&AtomicBool>,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), HttpError> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| HttpError::Spawn(e.to_string()))?;
    let out_reader = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let err_reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    loop {
        if let Some(c) = cancel {
            if c.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(HttpError::Cancelled);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = out_reader
                    .map(|r| r.join().unwrap_or_default())
                    .unwrap_or_default();
                let err = err_reader
                    .map(|r| r.join().unwrap_or_default())
                    .unwrap_or_default();
                note_curl_stderr(&String::from_utf8_lossy(&err));
                return Ok((status, out, err));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(HttpError::Io(e.to_string())),
        }
    }
}

pub fn download_chunk_ctx(
    url: &str,
    chunk: &Chunk,
    out: &std::fs::File,
    exe: &str,
    interface_ip: Option<&str>,
    ctx: &RequestContext,
    if_range: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<(), HttpError> {
    let range = format!("{}-{}", chunk.start, chunk.end);
    // 审查⑤：无条件捕获响应头。只看 curl 退出码无法区分「206 正确分片」
    // 与「服务端忽略 Range 回 200 整文件」——两者 curl 都成功退出，
    // 而后者会把整个文件写进当前块偏移，静默覆盖相邻块。
    let header_path = temp_probe_paths().0;
    let mut cmd = Command::new(exe);
    cmd.args(["--fail", "-L"]);
    add_safe_redirect_args(&mut cmd);
    let _jar = base_args(&mut cmd, ctx);
    if let Some(validator) = if_range {
        cmd.args(["-H", &format!("If-Range: {validator}")]);
    }
    // 单块 30s 超时：服务器对 Range 限速时可快速判定并降级单流，
    // 避免 300s 长等待拖死整个任务（voidtools 实测 14KB/s）。
    cmd.args(["--max-time", "30", "-r", &range]);
    cmd.args(["-D"]).arg(&header_path);
    if let Some(ip) = interface_ip {
        cmd.arg("--interface").arg(ip);
    }
    cmd.arg(url);
    // stdout 重定向到文件句柄；stderr 由 run_curl 收集（支持取消）。
    cmd.stdout(Stdio::from(
        out.try_clone().map_err(|e| HttpError::Io(e.to_string()))?,
    ));
    let curl_result = run_curl(&mut cmd, cancel);
    // 无论成败都先读走并清理响应头临时文件（旧实现仅在成功路径清理，
    // 取消/IO 失败会在 %TEMP% 留下残留）。
    let raw_headers = std::fs::read_to_string(&header_path).unwrap_or_default();
    let _ = std::fs::remove_file(&header_path);
    let (status_exit, stderr_bytes) = curl_result?;
    let status = last_http_status(&raw_headers);

    if status_exit.success() {
        // 200 表示 If-Range 不匹配：curl 已把完整文件写进当前块偏移，
        // 这些字节必须作废（引擎收到此错误后重置 .part 重下）。
        if if_range.is_some() && status == Some(200) {
            return Err(HttpError::ValidatorChanged);
        }
        // 审查⑤：成功退出却非 206 = 服务端忽略了 Range（无 If-Range，
        // 或 If-Range 匹配但服务器仍回 200），curl 已把整个文件写进本块
        // 偏移。拒收并让引擎放弃分块计划、降级单流。未捕获到状态码
        // （None，HTTP/0.9 等）时维持历史行为照常接受。
        if let Some(code) = status {
            if code != 206 {
                return Err(HttpError::RangeIgnored(code));
            }
        }
        Ok(())
    } else {
        Err(HttpError::CurlFailed {
            code: status_exit.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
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
    download_whole_ctx(
        url,
        out,
        exe,
        interface_ip,
        &RequestContext::from_referrer(referrer),
        None,
    )
}

/// 带完整浏览器上下文的单流下载。
pub fn download_whole_ctx(
    url: &str,
    out: &std::fs::File,
    exe: &str,
    interface_ip: Option<&str>,
    ctx: &RequestContext,
    cancel: Option<&AtomicBool>,
) -> Result<(), HttpError> {
    let attempt = |ip: Option<&str>| -> Result<(), HttpError> {
        let mut cmd = Command::new(exe);
        cmd.arg("--fail").arg("-L");
        add_safe_redirect_args(&mut cmd);
        let _jar = base_args(&mut cmd, ctx);
        cmd.arg("--max-time").arg("3600");
        if let Some(ip) = ip {
            cmd.arg("--interface").arg(ip);
        }
        cmd.arg(url);
        cmd.stdout(Stdio::from(
            out.try_clone().map_err(|e| HttpError::Io(e.to_string()))?,
        ));
        let (status_exit, stderr_bytes) = run_curl(&mut cmd, cancel)?;

        if status_exit.success() {
            Ok(())
        } else {
            Err(HttpError::CurlFailed {
                code: status_exit.code().unwrap_or(-1),
                stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
            })
        }
    };

    // M-02：不在本函数内做 curl45 直连重试。curl45 表示"绑定的源 IP
    // 不存在/接口不可用"，若在这里偷偷 attempt(None) 直连成功，调用方
    // engine 仍会把 used_bind 记为原出口，导致全部直连字节被错误归属到
    // 该出口（用户限定 WLAN、热点断开后经 LAN 完成却显示为 WLAN 加速）。
    // 直连兜底统一交给 engine 单流候选循环：它的 candidates 已含 None，
    // 且把 code45 判为 retryable，会用 None 重试并如实记录 used_bind=None。
    attempt(interface_ip)
}

/// v4.82（R4-04）：curl 自动跟随重定向（`-L`）时，只限制协议为 http/https、
/// 跳数 ≤5；逐跳 URL 策略检查在 curl 内无法插入，属于已知残余（N-07）。
/// fastpath（主路径）已改为逐跳 `check_url`。
fn add_safe_redirect_args(cmd: &mut Command) {
    cmd.args(["--proto-redir", "=http,https", "--max-redirs", "5"]);
}

/// 定位 curl：优先 **System32 绝对路径**，PATH 仅作最后回退（v4.82 R4-18）。
///
/// 旧实现先扫 PATH：控制台模式继承用户 PATH 时，用户可放同名 `curl.exe`
/// 劫持下载管道（同权限级，非提权，但属于不必要的攻击面）。
pub fn find_curl() -> Option<String> {
    let system32 = std::env::var("WINDIR").unwrap_or_else(|_| "C:////Windows".to_string());
    let candidate = Path::new(&system32).join("System32").join("curl.exe");
    if candidate.exists() {
        return Some(candidate.to_string_lossy().to_string());
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("curl.exe");
            if candidate.exists() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_encoding_header_is_never_forwarded() {
        // P2-02：扩展若传入 gzip，必须被过滤；identity 由 base_args 固定注入。
        assert!(is_hop_by_header("Accept-Encoding"));
        assert!(is_hop_by_header("accept-encoding"));
        assert!(is_hop_by_header("  ACCEPT-ENCODING  "));
        assert!(!is_hop_by_header("X-Request-Id"));
    }

    #[test]
    fn parse_probe_headers_prefers_content_range_total() {
        let raw = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1023/110614056\r\nContent-Length: 1024\r\nAccept-Ranges: bytes\r\nETag: \"abc\"\r\n\r\n";
        let (bytes, range, etag, _) = parse_probe_headers(raw, true);
        assert_eq!(bytes, Some(110614056));
        assert!(range);
        assert_eq!(etag.as_deref(), Some("\"abc\""));
    }

    #[test]
    fn parse_probe_headers_head_uses_content_length() {
        let raw = "HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n";
        let (bytes, range, _, _) = parse_probe_headers(raw, false);
        assert_eq!(bytes, Some(4096));
        assert!(!range);
    }

    #[test]
    fn parse_probe_headers_preserves_etag_case() {
        // M-07：头名大小写可混用，但 ETag/Last-Modified 的值必须逐字节原样
        // 保留，否则 If-Range 强比较对大小写敏感服务器失配导致全量重下。
        let raw = "HTTP/1.1 206 Partial Content\r\ncOnTeNt-RaNge: bytes 0-1023/9000\r\nETag: W/\"0X8DAbC123\"\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n\r\n";
        let (bytes, range, etag, last_modified) = parse_probe_headers(raw, true);
        assert_eq!(bytes, Some(9000));
        assert!(range);
        assert_eq!(etag.as_deref(), Some("W/\"0X8DAbC123\""), "ETag 值大小写必须原样保留");
        assert_eq!(
            last_modified.as_deref(),
            Some("Wed, 21 Oct 2015 07:28:00 GMT"),
            "Last-Modified 值必须原样保留"
        );
    }

    #[test]
    fn parse_writeout_reads_final_url_and_code() {
        let text = format!("body{SEP}https://final.example/f{SEP}206");
        let (code, url, _) = parse_writeout(&text, "").expect("parse");
        assert_eq!(code, 206);
        assert_eq!(url, "https://final.example/f");
    }

    #[test]
    fn request_context_filters_cross_host_cookies() {
        let ctx = RequestContext {
            cookies: vec![
                Cookie {
                    name: "a".into(),
                    value: "1".into(),
                    domain: "example.com".into(),
                    ..Default::default()
                },
                Cookie {
                    name: "b".into(),
                    value: "2".into(),
                    domain: "evil.com".into(),
                    ..Default::default()
                },
                // HN-01：无域名信息无法安全判定边界，不再无条件发送。
                Cookie {
                    name: "c".into(),
                    value: "3".into(),
                    domain: String::new(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let filtered = ctx.for_url("https://www.example.com/file.exe");
        assert_eq!(filtered.cookie_header().as_deref(), Some("a=1"));
    }

    #[test]
    fn host_only_cookie_never_leaks_to_subdomain() {
        // HN-01：hostOnly=true 的 Cookie 只发给精确主机。
        let host_only = Cookie {
            name: "sid".into(),
            value: "secret".into(),
            domain: "example.com".into(),
            host_only: true,
            ..Default::default()
        };
        let domain_cookie = Cookie {
            name: "lang".into(),
            value: "zh".into(),
            domain: "example.com".into(),
            host_only: false,
            ..Default::default()
        };
        let ctx = RequestContext {
            cookies: vec![host_only, domain_cookie],
            ..Default::default()
        };
        let sub = ctx.for_url("https://sub.example.com/a.exe");
        assert_eq!(sub.cookie_header().as_deref(), Some("lang=zh"));
        let apex = ctx.for_url("https://example.com/a.exe");
        assert_eq!(apex.cookie_header().as_deref(), Some("sid=secret; lang=zh"));
    }

    #[test]
    fn secure_cookie_never_sent_over_http() {
        let ctx = RequestContext {
            cookies: vec![Cookie {
                name: "token".into(),
                value: "t".into(),
                domain: "example.com".into(),
                secure: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(ctx.for_url("http://example.com/f").cookies.is_empty());
        assert_eq!(
            ctx.for_url("https://example.com/f").cookie_header().as_deref(),
            Some("token=t")
        );
    }

    #[test]
    fn path_scoped_cookie_respects_prefix_boundary() {
        let ctx = RequestContext {
            cookies: vec![Cookie {
                name: "acct".into(),
                value: "1".into(),
                domain: "example.com".into(),
                path: "/account".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(ctx.for_url("https://example.com/public/a").cookies.is_empty());
        assert!(ctx.for_url("https://example.com/accounting/a").cookies.is_empty());
        assert_eq!(
            ctx.for_url("https://example.com/account/a").cookie_header().as_deref(),
            Some("acct=1")
        );
    }

    #[test]
    fn domain_suffix_boundary_rejects_lookalike_host() {
        let ctx = RequestContext {
            cookies: vec![Cookie {
                name: "a".into(),
                value: "1".into(),
                domain: "example.com".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(ctx.for_url("https://evil-example.com/f").cookies.is_empty());
        assert!(ctx.for_url("https://notexample.com/f").cookies.is_empty());
    }

    #[test]
    fn cookie_file_uses_netscape_format_and_preserves_scope() {
        // HN-01：host-only 用 FALSE + 无前导点；domain cookie 用 TRUE + 前导点；
        // path/secure 必须写入文件，否则 curl 逐跳过滤会失去依据。
        let jar = write_cookie_file(&[
            Cookie {
                name: "a".into(),
                value: "1".into(),
                domain: "example.com".into(),
                host_only: true,
                ..Default::default()
            },
            Cookie {
                name: "b".into(),
                value: "2".into(),
                domain: "example.com".into(),
                path: "/x".into(),
                secure: true,
                ..Default::default()
            },
        ]);
        let path = jar.0.as_ref().expect("cookie jar should be written");
        let body = std::fs::read_to_string(path).expect("read cookie jar");
        assert!(body.starts_with("# Netscape HTTP Cookie File"));
        assert!(
            body.contains("example.com\tFALSE\t/\tFALSE\t0\ta\t1"),
            "host-only cookie 行格式不符: {body}"
        );
        assert!(
            body.contains(".example.com\tTRUE\t/x\tTRUE\t0\tb\t2"),
            "domain cookie 行格式不符: {body}"
        );
    }
}
