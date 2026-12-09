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
        crate::log(format!("[{peer}] HTTP 结束: {e:#}"));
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

    // 选出口。连接失败时再调度一次（调度器每次 pick 会轮换）。
    let n = pool.adapters().len();
    let mut connected = None;
    let mut last_err = None;
    for _ in 0..n {
        let (idx, adapter) = pool.pick();
        match pool.tcp_connect(idx, target, Duration::from_secs(8)) {
            Ok((s, guard)) => {
                connected = Some((idx, adapter, s, guard));
                break;
            }
            Err(e) => {
                crate::log(format!("[{peer}] 出口 {} 连接 {target} 失败: {e:#}", adapter.name));
                last_err = Some(e);
            }
        }
    }
    let (idx, adapter, mut upstream, _guard) = match connected {
        Some(v) => v,
        None => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            bail!("所有出口均失败: {last_err:?}");
        }
    };

    let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
    let _ = client.flush();
    // 进入转发前清除握手超时（MN-10）：长连接转发不能带读超时
    let _ = client.set_read_timeout(None);
    // MN-2：BufReader 预读（约 8KB）可能把空行之后紧跟的隧道首字节
    // （early data / 流水线 CONNECT）读进内部缓冲——直接 relay 会让这些
    // 字节随 BufReader 一起被丢弃，TLS 握手随机失败。缓冲里剩余的字节
    // 属于隧道数据，先写给 upstream。
    let buffered = reader.buffer().to_vec();
    if !buffered.is_empty() {
        upstream.write_all(&buffered)?;
        crate::log(format!("[{peer}] 回放 HTTP 缓冲中的 {} 字节隧道数据", buffered.len()));
    }
    // 流式记账：每段字节进吞吐窗口（长连接语义正确性依赖流式，见 pump 注释）
    let bytes = egress::relay(client, &mut upstream, &|n| pool.record_bytes(idx, n))?;
    crate::log(format!(
        "[{peer}] HTTP CONNECT {host}:{port} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
        adapter.name, adapter.if_index, adapter.ipv4
    ));
    Ok(())
}
