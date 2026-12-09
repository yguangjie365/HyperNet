//! hypernet-proxy-probe —— 出口分流代理 PoC（SOCKS5 + HTTP CONNECT 自动识别）。
//!
//! 验证三件事：
//!   1. 代理入口能承接应用流量（E1 系统代理的数据面原理）；
//!   2. 每条连接/会话能否钉在给定物理网卡上（复用 hypernet-nics 的 set_unicast_if）；
//!   3. **UDP 能否同样分流**——这是 DNS 与 QUIC 能否工作的前提。
//!
//! 同一端口按首字节自动识别协议：
//!   - `0x05` → SOCKS5（CONNECT + UDP ASSOCIATE）
//!   - 其它   → HTTP CONNECT（浏览器系统代理、curl -x 用）
//!
//! 这不是产品级代理（无认证/无缓存/无连接池），仅用于技术验证。
//! 轮询调度是最简策略，不代表最终调度算法。

mod egress;
mod socks5;

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use egress::EgressPool;

/// 解析 CONNECT 请求行，返回 host:port。支持 CONNECT host:port HTTP/1.x。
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

fn handle_http(mut client: TcpStream, pool: Arc<EgressPool>) {
    let peer = client
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".into());

    let mut reader = match client.try_clone() {
        Ok(c) => BufReader::new(c),
        Err(_) => return,
    };
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return;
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
            eprintln!("[{peer}] CONNECT 解析失败: {e}");
            return;
        }
    };

    let ip = match egress::resolve_ipv4(&host, port) {
        Ok(v) => v,
        Err(e) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            eprintln!("[{peer}] {e:#}");
            return;
        }
    };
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
            eprintln!("[{peer}] 所有出口均失败: {last_err:?}");
            return;
        }
    };

    let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
    let _ = client.flush();
    match egress::relay(&mut client, &mut upstream) {
        Ok(bytes) => eprintln!(
            "[{peer}] HTTP CONNECT {host}:{port} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
            adapter.name, adapter.if_index, adapter.ipv4
        ),
        Err(e) => eprintln!("[{peer}] 转发中断: {e}"),
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("用法: hypernet-proxy-probe <port> <ifIndex1,ifIndex2,...> <byte-order>");
        eprintln!("示例: hypernet-proxy-probe 8080 11,14 network");
        eprintln!("协议: 同端口自动识别 SOCKS5(0x05) 与 HTTP CONNECT");
        std::process::exit(2);
    }
    let port: u16 = args[1].parse().context("端口无效")?;
    let if_indices: Vec<u32> = args[2]
        .split(',')
        .map(|s| s.trim().parse::<u32>())
        .collect::<Result<_, _>>()
        .context("IfIndex 列表无效")?;
    // 字节序参数仅作声明校验，实际固定 network（P0-0 实测结论）。
    let bo = args[3].to_ascii_lowercase();
    if bo != "network" {
        eprintln!("⚠️ 实测确认仅 network 字节序有效；忽略 '{bo}'，强制 network");
    }

    let pool = Arc::new(EgressPool::new(&if_indices)?);

    println!("=== 出口分流代理 PoC（SOCKS5 + HTTP CONNECT）===");
    for a in pool.adapters() {
        println!("  出口池: {} (IfIdx={}, src={:?})", a.name, a.if_index, a.ipv4);
    }
    println!("  监听: 127.0.0.1:{port}");
    println!("  协议: 首字节 0x05 -> SOCKS5（含 UDP ASSOCIATE）；否则 HTTP CONNECT");
    println!("  调度: 轮询（每连接/每 UDP 会话轮换出口）\n");

    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .with_context(|| format!("监听 127.0.0.1:{port} 失败"))?;

    for stream in listener.incoming() {
        match stream {
            Ok(client) => {
                let pool = pool.clone();
                std::thread::spawn(move || {
                    // 按首字节识别协议：SOCKS5 固定 0x05，HTTP 是 'G'/'C' 等 ASCII。
                    let mut first = [0u8; 1];
                    match client.peek(&mut first) {
                        Ok(1) if first[0] == 0x05 => socks5::handle(client, pool),
                        Ok(0) => {}
                        _ => handle_http(client, pool),
                    }
                });
            }
            Err(e) => eprintln!("accept 失败: {e}"),
        }
    }
    Ok(())
}
