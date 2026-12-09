//! hypernet-proxy-probe —— 独立命令行代理进程。
//!
//! 核心能力在 `hypernet-proxy` 库里（也供 hypernet-core 内嵌使用）；
//! 这个二进制只做参数解析与监听，用于独立验证与排查。

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::Arc;

use anyhow::{Context, Result};
use hypernet_proxy::EgressPool;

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

    println!("=== 出口分流代理（SOCKS5 + HTTP CONNECT）===");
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
                std::thread::spawn(move || hypernet_proxy::detect_and_handle(client, pool));
            }
            Err(e) => eprintln!("accept 失败: {e}"),
        }
    }
    Ok(())
}
