//! hypernet-proxy-probe —— P0-0 技术验证：系统代理入口（E1）+ 按连接出口分流 PoC。
//!
//! 最小 HTTP CONNECT 代理：接受客户端 CONNECT host:port，用「轮询指定的物理网卡」
//! 建立绑定出口的上游连接，然后双向转发。验证两件事：
//!   1. 代理入口能否承接应用流量（E1 系统代理的数据面原理）；
//!   2. 每条连接能否钉在给定物理网卡上（复用 hypernet-nics 的 set_unicast_if）。
//!
//! 这不是产品级代理（无认证/无缓存/无连接池），仅用于技术验证与 Steam 实测的代理端。
//! 轮询调度是最简策略，验证"按连接分流"可行性，不代表最终调度算法。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use hypernet_nics::{enumerate_adapters, set_unicast_if, Adapter, ByteOrder};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

fn find_adapter(if_index: u32) -> Result<Adapter> {
    enumerate_adapters()?
        .into_iter()
        .find(|a| a.if_index == if_index)
        .with_context(|| format!("未找到 IfIndex={if_index} 的网卡"))
}

/// 用指定网卡的源 IP + IP_UNICAST_IF 建立到 target 的上游连接。
fn bound_connect(adapter: &Adapter, target: SocketAddrV4) -> Result<TcpStream> {
    let src = adapter.ipv4.context("网卡无 IPv4")?;
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    sock.bind(&SockAddr::from(SocketAddr::V4(SocketAddrV4::new(src, 0))))
        .with_context(|| format!("bind 到 {src}:0 失败"))?;
    // 实测确认必须用网络字节序（见 P0-0 出口绑定验证报告）。
    set_unicast_if(&sock, adapter.if_index, ByteOrder::Network)?;
    sock.connect_timeout(&SockAddr::from(SocketAddr::V4(target)), std::time::Duration::from_secs(8))
        .context("上游连接失败")?;
    Ok(sock.into())
}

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

/// 单向拷贝：从 src 读到 dst，返回转发字节数。
fn pump(src: &mut TcpStream, dst: &mut TcpStream) -> std::io::Result<u64> {
    let mut buf = [0u8; 32 * 1024];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 { break; }
        dst.write_all(&buf[..n])?;
        total += n as u64;
    }
    Ok(total)
}

/// 双向转发直到任一方向结束。两个方向各持一对独立 clone，避免借用冲突。
fn relay(client: &mut TcpStream, upstream: &mut TcpStream) -> Result<u64> {
    use std::net::Shutdown;
    let mut c_read = client.try_clone()?;
    let mut c_write = client.try_clone()?;
    let mut u_read = upstream.try_clone()?;
    let mut u_write = upstream.try_clone()?;
    let (up, down) = std::thread::scope(|s| {
        let t1 = s.spawn(|| pump(&mut c_read, &mut u_write).unwrap_or(0));
        let t2 = s.spawn(|| pump(&mut u_read, &mut c_write).unwrap_or(0));
        (t1.join().unwrap(), t2.join().unwrap())
    });
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    Ok(up + down)
}

fn handle_client(mut client: TcpStream, adapters: Arc<Vec<Adapter>>, counter: Arc<AtomicUsize>) {
    let peer = match client.peer_addr() {
        Ok(p) => p,
        Err(_) => return,
    };
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return;
    }
    // 读完请求头剩余行（直到空行）。
    loop {
        let mut l = String::new();
        match reader.read_line(&mut l) {
            Ok(0) => break,
            Ok(_) => { if l.trim().is_empty() { break; } }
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

    // 轮询选择出口网卡。
    let idx = counter.fetch_add(1, Ordering::SeqCst) % adapters.len();
    let adapter = &adapters[idx];

    // 解析目标（IPv4 字面量；域名用系统解析后取第一个 IPv4）。
    let ip: Ipv4Addr = match host.parse() {
        Ok(v) => v,
        Err(_) => match std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port))
            .ok()
            .and_then(|mut it| it.find_map(|a| match a.ip() { std::net::IpAddr::V4(v) => Some(v), _ => None }))
        {
            Some(v) => v,
            None => {
                let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                eprintln!("[{peer}] 域名解析失败: {host}");
                return;
            }
        },
    };
    let target = SocketAddrV4::new(ip, port);

    match bound_connect(adapter, target) {
        Ok(mut upstream) => {
            let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
            let _ = client.flush();
            match relay(&mut client, &mut upstream) {
                Ok(bytes) => println!(
                    "[{peer}] CONNECT {host}:{port} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
                    adapter.name, adapter.if_index, adapter.ipv4
                ),
                Err(e) => eprintln!("[{peer}] 转发中断: {e}"),
            }
        }
        Err(e) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            eprintln!("[{peer}] 上游连接失败: {e}");
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("用法: hypernet-proxy-probe <port> <ifIndex1,ifIndex2,...> <byte-order>");
        eprintln!("示例: hypernet-proxy-probe 8080 11,14 network");
        std::process::exit(2);
    }
    let port: u16 = args[1].parse().context("端口无效")?;
    let if_indices: Vec<u32> = args[2]
        .split(',')
        .map(|s| s.trim().parse::<u32>())
        .collect::<Result<_, _>>()
        .context("IfIndex 列表无效")?;
    let adapters: Vec<Adapter> = if_indices
        .iter()
        .map(|&i| find_adapter(i))
        .collect::<Result<Vec<_>>>()?;
    for a in &adapters {
        if !a.is_candidate() {
            bail!("网卡 {} 不是候选（需 Up + IPv4）", a.name);
        }
    }
    // 字节序参数仅作声明校验，实际固定 network（实测结论）。
    let bo = args[3].to_ascii_lowercase();
    if bo != "network" {
        eprintln!("⚠️ 实测确认仅 network 字节序有效；忽略 '{bo}'，强制 network");
    }

    println!("=== 系统代理入口 PoC（E1 + 按连接出口分流）===");
    for a in &adapters {
        println!("  出口池: {} (IfIdx={}, src={:?})", a.name, a.if_index, a.ipv4);
    }
    println!("  监听: 127.0.0.1:{port}（HTTP CONNECT 代理）");
    println!("  调度: 轮询（每连接轮换出口）\n");

    let listener = TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)))
        .with_context(|| format!("监听 127.0.0.1:{port} 失败"))?;
    let adapters = Arc::new(adapters);
    let counter = Arc::new(AtomicUsize::new(0));

    for stream in listener.incoming() {
        match stream {
            Ok(client) => {
                let adapters = adapters.clone();
                let counter = counter.clone();
                std::thread::spawn(move || handle_client(client, adapters, counter));
            }
            Err(e) => eprintln!("accept 失败: {e}"),
        }
    }
    Ok(())
}
