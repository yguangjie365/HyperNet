//! 下载任务安全边界（设计 §9.4）：URL 策略与目标路径策略。
//!
//! 纯函数实现，便于单测；Core 在 `download.probe/start` 入口调用。
//! 不依赖 `url` crate（本机 crates.io 镜像不可用），手写最小解析覆盖
//! scheme / host / port 三个决策维度。

use std::net::Ipv4Addr;
use std::path::{Component, Path, PathBuf};

/// URL 策略判定结果：Ok = 允许，Err = 拒绝原因（用于日志与用户提示）。
pub fn check_url(url: &str) -> Result<(), String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "URL 缺少 scheme 或格式非法".to_string())?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(format!("仅允许 HTTP/HTTPS，实际为 {scheme}"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("URL 缺少 host".into());
    }
    let without_user = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = match without_user.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => (h, p.parse::<u16>().ok()),
        _ => (without_user, None),
    };

    // 异常端口：非标准 HTTP/HTTPS 端口可能被用于访问内网服务。
    let scheme_is_http = scheme.eq_ignore_ascii_case("http");
    let standard = if scheme_is_http { port.is_none() || port == Some(80) } else { port.is_none() || port == Some(443) };
    if !standard {
        return Err(format!("拒绝非标准端口: {}:{}", host, port.unwrap_or(0)));
    }

    if is_blocked_host(host) {
        return Err(format!("拒绝本地/私有/保留地址: {host}"));
    }
    Ok(())
}

/// 主机名黑名单：localhost、环回、链路本地、私有、保留、文档地址。
/// IPv6 字面量用方括号包裹；`::1` 与 IPv4-mapped 均拦截。
pub fn is_blocked_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    if h.starts_with("::") || h.contains(':') {
        return true; // 本版不支持 IPv6 字面量下载，保守拒绝。
    }
    if let Ok(ip) = h.parse::<Ipv4Addr>() {
        return ip.is_unspecified()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_private()
            || ip.is_multicast()
            || ip.is_broadcast()
            || ip.is_documentation()
            || is_reserved_v4(ip);
    }
    // 数字型 host 尝试十进制整数写法（2130706433 = 127.0.0.1）。
    if let Ok(n) = h.parse::<u32>() {
        let ip = Ipv4Addr::from(n);
        return ip.is_loopback() || ip.is_private() || ip.is_link_local() || is_reserved_v4(ip);
    }
    false
}

/// 稳定版保留地址判定：240.0.0.0/4 与 255.255.255.255。
fn is_reserved_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] >= 240 || ip.is_broadcast()
}

/// 目标路径策略：拒绝绝对路径、盘符、UNC、父目录穿越、ADS 与保留名。
/// 返回规范化后的相对路径（用 `/` 分隔），由调用方 join 到授权目录。
pub fn sanitize_relative_path(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Err("文件名为空".into());
    }
    if raw.contains(':') {
        return Err("文件名不得包含盘符或 NTFS 备用数据流".into());
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with("//") || normalized.starts_with("\\\\") {
        return Err("拒绝 UNC 路径".into());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err("拒绝父目录穿越".into()),
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err("文件名无效".into());
    }
    let leaf = *parts.last().expect("non-empty");
    if is_windows_reserved_name(leaf) {
        return Err(format!("Windows 保留名不允许: {leaf}"));
    }
    Ok(parts.join("/"))
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let stem = stem.trim_end_matches(' ');
    matches!(
        stem,
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// 最终落盘路径必须在授权目录内（防替换目录/重解析点由调用方额外校验）。
/// 仅做词法检查：规范化后的相对路径 join 后再 canonicalize 比较。
pub fn ensure_within(base: &Path, target: &Path) -> Result<(), String> {
    let base_abs = if base.is_absolute() {
        base.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("读取当前目录失败: {e}"))?
            .join(base)
    };
    let target_abs = if target.is_absolute() {
        target.to_path_buf()
    } else {
        base_abs.join(target)
    };
    let base_lex = lexical_normalize(&base_abs);
    let target_lex = lexical_normalize(&target_abs);
    if !target_lex.starts_with(&base_lex) {
        return Err(format!("目标路径越界: {} 不在 {} 内", target_lex.display(), base_lex.display()));
    }
    Ok(())
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 目标目录必须位于调用者的下载根目录之下（N-01）。
///
/// Core 以 LocalSystem 运行，`download.start` 的 `target_dir` 来自 Bridge
/// 参数；若不校验，标准用户可借受信 Bridge 让服务写入 `C:\Windows\System32`
/// 等任意目录，构成本地提权/持久化。这里要求 canonicalize 后真正落在
/// 调用者（浏览器用户）的下载目录内，重解析点也会被 canonicalize 展开。
pub fn ensure_under(target_dir: &Path, root: &Path) -> Result<(), String> {
    let t = target_dir
        .canonicalize()
        .map_err(|e| format!("目标目录不可访问: {} ({e})", target_dir.display()))?;
    let r = root
        .canonicalize()
        .map_err(|e| format!("下载根目录不可访问: {} ({e})", root.display()))?;
    // Windows 路径大小写不敏感，且必须按目录边界比较：
    // `C:\Downloads2` 不应被 `C:\Downloads` 前缀误判为子目录。
    let ts = t.to_string_lossy().to_ascii_lowercase();
    let rs = r.to_string_lossy().to_ascii_lowercase();
    let inside = ts == rs
        || (ts.starts_with(&rs)
            && ts
                .as_bytes()
                .get(rs.len())
                .map(|b| *b == b'\\' || *b == b'/')
                .unwrap_or(false));
    if !inside {
        return Err(format!(
            "目标目录 {} 不在调用者下载目录 {} 之下",
            t.display(),
            r.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_allows_public_http_https() {
        assert!(check_url("https://example.com/a.exe").is_ok());
        assert!(check_url("http://example.com:80/a.exe").is_ok());
        assert!(check_url("https://example.com:443/a.exe").is_ok());
    }

    #[test]
    fn url_rejects_non_http_scheme() {
        assert!(check_url("file:///C:/secret.txt").is_err());
        assert!(check_url("ftp://example.com/a.exe").is_err());
        assert!(check_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn url_rejects_local_and_private_addresses() {
        for u in [
            "http://127.0.0.1/a",
            "http://localhost/a",
            "http://192.168.1.1/a",
            "http://10.0.0.1/a",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/a",
            "http://2130706433/a",
        ] {
            assert!(check_url(u).is_err(), "应拒绝 {u}");
        }
    }

    #[test]
    fn url_rejects_nonstandard_port() {
        assert!(check_url("https://example.com:8443/a").is_err());
        assert!(check_url("http://example.com:8080/a").is_err());
    }

    #[test]
    fn path_allows_plain_and_nested_relative_names() {
        assert_eq!(sanitize_relative_path("setup.exe").unwrap(), "setup.exe");
        assert_eq!(sanitize_relative_path("sub\\setup.exe").unwrap(), "sub/setup.exe");
    }

    #[test]
    fn path_rejects_traversal_and_special_names() {
        for p in [
            "../secret.txt",
            "sub/../../secret",
            "C:\\Windows\\System32\\x.dll",
            "\\\\server\\share\\x",
            "file.txt:stream",
            "CON",
            "NUL.txt",
        ] {
            assert!(sanitize_relative_path(p).is_err(), "应拒绝 {p}");
        }
    }

    #[test]
    fn ensure_within_rejects_escape() {
        let base = Path::new("C:/Users/test/Downloads");
        assert!(ensure_within(base, Path::new("C:/Users/test/Downloads/a.exe")).is_ok());
        assert!(ensure_within(base, Path::new("C:/Users/test/Documents/a.exe")).is_err());
    }

    #[test]
    fn ensure_under_accepts_descendant_and_rejects_outside() {
        let root = std::env::temp_dir();
        let sub = root.join("hypernet-ensure-under-test");
        std::fs::create_dir_all(&sub).expect("create temp subdir");
        // 子目录与根目录本身都应被接受。
        assert!(ensure_under(&sub, &root).is_ok(), "子目录应允许");
        assert!(ensure_under(&root, &root).is_ok(), "根目录本身应允许");
        // 系统目录必须被拒绝（真实存在，canonicalize 可成功）。
        assert!(
            ensure_under(Path::new("C:/Windows/System32"), &root).is_err(),
            "系统目录应拒绝"
        );
        // 前缀相同但不是子目录（test2 vs test）必须拒绝。
        let sibling = root.join("hypernet-ensure-under-test2");
        std::fs::create_dir_all(&sibling).expect("create sibling");
        assert!(
            ensure_under(&sibling, &sub).is_err(),
            "仅前缀相同的兄弟目录应拒绝"
        );
        let _ = std::fs::remove_dir(&sibling);
        let _ = std::fs::remove_dir(&sub);
    }

    #[test]
    fn ensure_under_rejects_junction_escape() {
        // 重解析点（junction）逃逸：在授权目录内建一个指向 C:\Windows 的
        // junction，canonicalize 应展开它并拒绝。环境不允许创建 junction 时跳过。
        let root = std::env::temp_dir().join(format!("hypernet-junction-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create root");
        let link = root.join("escape");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                "C:\\Windows",
            ])
            .status();
        let created = matches!(&status, Ok(s) if s.success());
        if !created {
            eprintln!("跳过 junction 测试：当前环境不允许创建 junction");
            let _ = std::fs::remove_dir_all(&root);
            return; // 环境不允许创建 junction，跳过
        }
        eprintln!(
            "junction 已创建，canonicalize={:?}",
            link.canonicalize().ok()
        );
        let r = ensure_under(&link, &root);
        assert!(r.is_err(), "junction 逃逸到 C:\\Windows 必须被拒绝");
        // remove_dir 只删 junction 链接本身，不会删除 C:\Windows。
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&root);
    }
}
