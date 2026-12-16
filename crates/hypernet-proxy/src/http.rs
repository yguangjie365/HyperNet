//! HTTP 代理服务端：CONNECT（HTTPS）与正向代理（普通 HTTP）。
//!
//! 系统代理（E1）会同时把 HTTP/HTTPS 指到本端口：
//! - `CONNECT host:port` → 建隧道后双向转发（HTTPS）
//! - `GET http://host/path` 等绝对 URL → 改写成 origin-form 后转发（HTTP）
//!
//! 普通 HTTP 转发强制 `Connection: close`，即一条代理连接只承载一个请求；
//! 这样无需实现多请求的 proxy keep-alive 重写，客户端会为下一个请求新建连接。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddrV4, TcpStream};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use hypernet_nics::Adapter;

use crate::egress::{self, EgressPool};
use crate::scheduler::BusyGuard;

/// 请求头上限，防止恶意客户端用超长头部耗尽内存。
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// 请求行上限：合法请求行（方法 + 绝对 URL + 版本）远小于此。
const MAX_REQUEST_LINE_BYTES: usize = 16 * 1024;

/// 解析 CONNECT 请求行，返回 host:port。
fn parse_connect(line: &str) -> Result<(String, u16)> {
    let mut parts = line.trim_end().split_whitespace();
    let method = parts.next().unwrap_or("");
    if !method.eq_ignore_ascii_case("CONNECT") {
        bail!("不是 CONNECT 请求: {method}");
    }
    let authority = parts.next().context("CONNECT 缺少 host:port")?;
    let (host, port) = authority.rsplit_once(':').context("authority 缺少端口")?;
    let port: u16 = port.parse().context("端口无效")?;
    if host.is_empty() {
        bail!("CONNECT 缺少主机名");
    }
    Ok((host.to_string(), port))
}

#[derive(Debug)]
struct ForwardRequest {
    method: String,
    host: String,
    port: u16,
    /// 发给上游的 origin-form 路径（含查询串）。
    origin: String,
    version: String,
    /// 原始 authority（host[:port]），用于补齐 Host 头。
    authority: String,
}

/// 解析正向代理请求行：`METHOD http://host[:port]/path HTTP/1.x`。
fn parse_forward(line: &str) -> Result<ForwardRequest> {
    let mut parts = line.trim_end().split_whitespace();
    let method = parts.next().unwrap_or("");
    let uri = parts.next().context("请求行缺少 URL")?;
    let version = parts.next().unwrap_or("HTTP/1.1");
    if method.is_empty() || method.eq_ignore_ascii_case("CONNECT") {
        bail!("不支持的方法: {method}");
    }
    let lower = uri.to_ascii_lowercase();
    if !lower.starts_with("http://") {
        bail!("仅支持 http:// 绝对 URL（HTTPS 请用 CONNECT）: {uri}");
    }
    let rest = &uri["http://".len()..];
    let (authority, origin) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        bail!("缺少主机名: {uri}");
    }
    if authority.contains('@') || authority.starts_with('[') {
        bail!("暂不支持带认证信息或 IPv6 的 URL: {authority}");
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let port: u16 = p.parse().context("URL 端口无效")?;
            (h.to_string(), port)
        }
        None => (authority.to_string(), 80),
    };
    if host.is_empty() {
        bail!("缺少主机名: {uri}");
    }
    Ok(ForwardRequest {
        method: method.to_string(),
        host,
        port,
        origin: origin.to_string(),
        version: version.to_string(),
        authority: authority.to_string(),
    })
}

/// 选出口并连接目标。连接失败时轮换下一次 pick。
fn connect_egress<'a>(
    pool: &'a EgressPool,
    peer: &str,
    target: SocketAddrV4,
) -> Result<(usize, Adapter, TcpStream, BusyGuard<'a>)> {
    let n = pool.adapters().len();
    let mut last_err = None;
    // N-18：记录已失败出口并在重试时排除，避免高权重坏出口被反复命中。
    let mut tried: Vec<usize> = Vec::with_capacity(n);
    for _ in 0..n {
        let (idx, adapter) = pool.pick_excluding(&tried);
        match pool.tcp_connect(idx, target, egress::CONNECT_TIMEOUT) {
            Ok((s, guard)) => {
                // T-24：健康归因统一由 `tcp_connect` 完成，只有链路级错误
                // 计入冷却；refused/reset 属目标侧问题，不在这里补报误伤。
                return Ok((idx, adapter.clone(), s, guard));
            }
            Err(e) => {
                crate::log(format!(
                    "[{peer}] 出口 {} 连接 {target} 失败: {e:#}",
                    adapter.name
                ));
                tried.push(idx);
                last_err = Some(e);
            }
        }
    }
    bail!("所有出口均失败: {last_err:?}")
}

/// 处理一条 HTTP 代理连接。
pub fn handle(mut client: TcpStream, pool: Arc<EgressPool>) {
    let peer = client
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".into());

    if let Err(e) = run(&mut client, &pool, &peer) {
        crate::log(format!("[{peer}] HTTP 结束: {e:#}"));
    }
}

/// 读取带字节上限的一行（审查③）：`read_line` 无上限，恶意客户端发送
/// 不含换行符的字节流会把整条连接当一行吞进内存。
/// - `Ok(Some(line))`：完整行（含换行，长度 ≤ cap）。
/// - `Ok(None)`：EOF 或读取失败——按对端静默关闭处理。
/// - `Err(())`：超过 cap 字节仍未遇到换行，调用方应回 431 并断开。
fn read_capped_line<R: BufRead>(reader: &mut R, cap: usize) -> Result<Option<String>, ()> {
    let mut line = String::new();
    // +1 用于区分「恰好 cap 字节的合法行」与「被截断的超长行」。
    let mut capped = reader.by_ref().take(cap as u64 + 1);
    if capped.read_line(&mut line).is_err() {
        return Ok(None);
    }
    if line.is_empty() {
        return Ok(None);
    }
    if line.len() > cap {
        return Err(());
    }
    Ok(Some(line))
}

fn run(client: &mut TcpStream, pool: &Arc<EgressPool>, peer: &str) -> Result<()> {
    // 应用加速记账：由客户端地址反查 PID（与 SOCKS5 路径一致）。
    let client_pid = client.peer_addr().ok().and_then(crate::clientid::pid_of_peer);
    let raw = client.try_clone().context("clone 连接失败")?;
    let mut reader = BufReader::new(raw);
    let line = match read_capped_line(&mut reader, MAX_REQUEST_LINE_BYTES) {
        Ok(Some(l)) => l,
        Ok(None) => return Ok(()),
        Err(()) => {
            let _ = client.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\n\r\n");
            bail!("请求行超过 {MAX_REQUEST_LINE_BYTES} 字节");
        }
    };

    // 读完请求头剩余行（直到空行），保留原始行以便正向代理转发。
    let mut headers: Vec<String> = Vec::new();
    let mut header_bytes = line.len();
    loop {
        let mut l = String::new();
        match reader.read_line(&mut l) {
            Ok(0) => break,
            Ok(_) => {
                if l.trim().is_empty() {
                    break;
                }
                header_bytes += l.len();
                if header_bytes > MAX_HEADER_BYTES {
                    let _ = client.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\n\r\n");
                    bail!("请求头超过 {MAX_HEADER_BYTES} 字节");
                }
                headers.push(l);
            }
            Err(_) => break,
        }
    }

    let method = line.split_whitespace().next().unwrap_or("");
    if method.eq_ignore_ascii_case("CONNECT") {
        // ---- HTTPS 隧道 ----
        let (host, port) = match parse_connect(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
                bail!("{e}");
            }
        };
        let ip = egress::resolve_ipv4(&host, port).map_err(|e| {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            e
        })?;
        let target = SocketAddrV4::new(ip, port);
        let (idx, adapter, mut upstream, _guard) = match connect_egress(pool, peer, target) {
            Ok(v) => v,
            Err(e) => {
                let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                bail!("{e:#}");
            }
        };

        let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
        let _ = client.flush();
        // 进入转发前清除握手超时（MN-10）：长连接转发不能带读超时
        let _ = client.set_read_timeout(None);
        // MN-2：BufReader 预读可能把空行之后的隧道首字节读进内部缓冲，
        // 直接 relay 会丢包；先把剩余字节写给 upstream。
        let buffered = reader.buffer().to_vec();
        if !buffered.is_empty() {
            upstream.write_all(&buffered)?;
            crate::log(format!(
                "[{peer}] 回放 HTTP 缓冲中的 {} 字节隧道数据",
                buffered.len()
            ));
        }
        let bytes = egress::relay(client, &mut upstream, &|n| {
        pool.record_bytes(idx, n);
        if let Some(pid) = client_pid {
            pool.record_app_bytes(pid, n);
        }
    })?;
        crate::log(format!(
            "[{peer}] HTTP CONNECT {host}:{port} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
            adapter.name, adapter.if_index, adapter.ipv4
        ));
        return Ok(());
    }

    // ---- 普通 HTTP 正向代理 ----
    let req = match parse_forward(&line) {
        Ok(v) => v,
        Err(e) => {
            let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            bail!("{e}");
        }
    };
    let ip = egress::resolve_ipv4(&req.host, req.port).map_err(|e| {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
        e
    })?;
    let target = SocketAddrV4::new(ip, req.port);
    let (idx, adapter, mut upstream, _guard) = match connect_egress(pool, peer, target) {
        Ok(v) => v,
        Err(e) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            bail!("{e:#}");
        }
    };

    // 改写请求行 + 过滤 hop-by-hop 头，强制 Connection: close。
    let mut out = Vec::with_capacity(header_bytes + 64);
    out.extend_from_slice(
        format!("{} {} {}\r\n", req.method, req.origin, req.version).as_bytes(),
    );
    let hop = hop_by_hop_names(&headers);
    let mut has_host = false;
    for h in &headers {
        let name = h.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        if hop.iter().any(|n| n == &name) {
            continue;
        }
        if name == "host" {
            has_host = true;
        }
        out.extend_from_slice(h.as_bytes());
    }
    if !has_host {
        out.extend_from_slice(format!("Host: {}\r\n", req.authority).as_bytes());
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    upstream.write_all(&out)?;

    // 清握手超时，并回放 BufReader 预读的请求体
    let _ = client.set_read_timeout(None);
    let buffered = reader.buffer().to_vec();
    if !buffered.is_empty() {
        upstream.write_all(&buffered)?;
    }

    let bytes = egress::relay(client, &mut upstream, &|n| {
        pool.record_bytes(idx, n);
        if let Some(pid) = client_pid {
            pool.record_app_bytes(pid, n);
        }
    })?;
    crate::log(format!(
        "[{peer}] HTTP {} {}://{}{} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
        req.method,
        "http",
        req.authority,
        req.origin,
        adapter.name,
        adapter.if_index,
        adapter.ipv4
    ));
    Ok(())
}

/// v4.82（R4-05）：逐跳头完整清单。除固定集合外，还要剔除 `Connection`
/// 字段里逐项列出的头（RFC 7230 §6.1）。旧实现只删三四个，`Keep-Alive`/
/// `TE`/`Trailer`/`Upgrade` 会原样转发给上游，与强制 `Connection: close`
/// 语义冲突。
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "proxy-authorization",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
];

/// 计算应剔除的头名集合（固定清单 + `Connection` 中列出的自定义头）。
fn hop_by_hop_names(headers: &[String]) -> Vec<String> {
    let mut names: Vec<String> = HOP_BY_HOP.iter().map(|s| s.to_string()).collect();
    for h in headers {
        let Some((n, v)) = h.split_once(':') else {
            continue;
        };
        if n.trim().eq_ignore_ascii_case("connection") {
            for t in v.split(',') {
                let t = t.trim().to_ascii_lowercase();
                if !t.is_empty() && !names.contains(&t) {
                    names.push(t);
                }
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_forward_with_path_and_query() {
        let r = parse_forward("GET http://example.com/a?b=1 HTTP/1.1").unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.host, "example.com");
        assert_eq!(r.port, 80);
        assert_eq!(r.origin, "/a?b=1");
        assert_eq!(r.authority, "example.com");
    }

    #[test]
    fn parse_forward_with_port_and_no_path() {
        let r = parse_forward("POST http://1.2.3.4:8080 HTTP/1.0").unwrap();
        assert_eq!(r.host, "1.2.3.4");
        assert_eq!(r.port, 8080);
        assert_eq!(r.origin, "/");
        assert_eq!(r.authority, "1.2.3.4:8080");
    }

    #[test]
    fn parse_forward_rejects_origin_form_and_https() {
        assert!(parse_forward("GET /relative HTTP/1.1").is_err());
        assert!(parse_forward("GET https://example.com/ HTTP/1.1").is_err());
        assert!(parse_forward("CONNECT example.com:443 HTTP/1.1").is_err());
    }

    #[test]
    fn read_capped_line_accepts_normal_request_line() {
        let mut c = std::io::Cursor::new(b"CONNECT example.com:443 HTTP/1.1\r\n".to_vec());
        let l = read_capped_line(&mut c, MAX_REQUEST_LINE_BYTES)
            .unwrap()
            .expect("合法行不应被拒");
        assert!(l.starts_with("CONNECT"));
    }

    #[test]
    fn read_capped_line_rejects_unterminated_flood() {
        // 不含换行的超长请求行：不得把全部字节读进内存（审查③）。
        let flood = vec![b'A'; MAX_REQUEST_LINE_BYTES + 4096];
        let mut c = std::io::Cursor::new(flood);
        assert!(read_capped_line(&mut c, MAX_REQUEST_LINE_BYTES).is_err());
    }

    #[test]
    fn read_capped_line_eof_is_silent_close() {
        let mut c = std::io::Cursor::new(Vec::new());
        assert!(read_capped_line(&mut c, MAX_REQUEST_LINE_BYTES)
            .unwrap()
            .is_none());
    }
    #[test]
    fn hop_by_hop_strips_fixed_set_and_connection_tokens() {
        let headers: Vec<String> = vec![
            "Host: example.com".into(),
            "Connection: keep-alive, X-Custom-Hop".into(),
            "Keep-Alive: timeout=5".into(),
            "TE: trailers".into(),
            "Trailer: X-Foo".into(),
            "Upgrade: websocket".into(),
            "Proxy-Authorization: Basic x".into(),
            "X-Custom-Hop: secret".into(),
            "X-Keep: 1".into(),
        ]
        .into_iter()
        .collect();
        let names = hop_by_hop_names(&headers);
        for expect in [
            "connection",
            "keep-alive",
            "te",
            "trailer",
            "upgrade",
            "proxy-authorization",
            "x-custom-hop",
        ] {
            assert!(names.iter().any(|n| n == expect), "应剔除 {expect}: {names:?}");
        }
        assert!(!names.iter().any(|n| n == "host" || n == "x-keep"));
    }
}
