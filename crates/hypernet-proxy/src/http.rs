//! HTTP CONNECT 服务端（浏览器系统代理、`curl -x` 等）。

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddrV4, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::egress::{self, EgressPool};

/// 解析 CONNECT 请求行，返回 host:port。
fn parse_connect(line: &str) -> Result<(String, u16)> {
    let mut parts = line.trim_end().split_whitespace();
    let method = parts.next().unwrap_or("");
    if !method.eq_ignore_ascii_case("CONNECT") {
        bail!("仅支持 CONNECT，收到: {method}");
    }
    let authority = parts.next().context("CONNECT 缺少 host:port")?;
    let (host, port) = authority.rsplit_once(':').context("authority 缺少端口")?;
    let port: u16 = port.parse().context("端口无效")?;
    Ok((host.to_string(), port))
}

/// 处理一条 HTTP 代理连接。
pub fn handle(mut client: TcpStream, pool: Arc<EgressPool>) {
    let peer = client
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".into());

    if let Err(e) = run(&mut client, &pool, &peer) {
        eprintln!("[{peer}] HTTP 结束: {e:#}");
    }
}

fn run(client: &mut TcpStream, pool: &Arc<EgressPool>, peer: &str) -> Result<()> {
    let raw = client.try_clone().context("clone 连接失败")?;
    let mut reader = BufReader::new(raw);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return Ok(());
    }
    // 读完请求头剩余行（直到空行）。
    loop {
        let mut l = String::new();
        match reader.read_line(&mut l) {
            Ok(0) => break,
            Ok(_) => {
                if l.trim().is_empty() {
                    break;
                }
            }
            Err(_) => break,
        }
    }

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

    // 选出口。连接失败换下一个出口重试——多网卡场景下某条链路暂时不可达
    // 不应让整个请求失败。
    let n = pool.adapters().len();
    let (start, _) = pool.pick();
    let mut connected = None;
    let mut last_err = None;
    for attempt in 0..n {
        let adapter = &pool.adapters()[(start + attempt) % n];
        match pool.tcp_connect(adapter, target, Duration::from_secs(8)) {
            Ok(s) => {
                connected = Some((adapter, s));
                break;
            }
            Err(e) => {
                eprintln!("[{peer}] 出口 {} 连接 {target} 失败: {e:#}", adapter.name);
                last_err = Some(e);
            }
        }
    }
    let (adapter, mut upstream) = match connected {
        Some(v) => v,
        None => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            bail!("所有出口均失败: {last_err:?}");
        }
    };

    let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
    let _ = client.flush();
    let bytes = egress::relay(client, &mut upstream)?;
    eprintln!(
        "[{peer}] HTTP CONNECT {host}:{port} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
        adapter.name, adapter.if_index, adapter.ipv4
    );
    Ok(())
}
