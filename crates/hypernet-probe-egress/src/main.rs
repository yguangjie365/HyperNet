//! hypernet-probe-egress —— P0-0 技术验证第一步：独立出口绑定探针。
//!
//! 不依赖 TUN / WFP / 服务 / 协议栈，只验证一个根本前提：
//!   socket.bind(source_ip) + IP_UNICAST_IF 能否把连接钉在指定物理网卡上。
//!
//! 子命令：
//!   list    列出网卡与 IfIndex
//!   serve   启动回显服务，返回"远端观察到的源地址"（L3 验证用）
//!   test    单网卡绑定测试（自动对比主机序/网络序两种字节序）
//!   dual    双网卡并发压测（8 连接 × 双链路）

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddrV4, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use hypernet_nics::{bind_and_connect, enumerate_adapters, Adapter, BindResult, ByteOrder};

#[derive(Parser, Debug)]
#[command(name = "hypernet-probe-egress", version, about = "出口绑定验证探针（P0-0）")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 列出系统网卡、IfIndex、IPv4 与候选资格
    List {
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 启动回显服务：向每个连接回复其观察到的对端源地址
    Serve {
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// 对指定网卡执行单次绑定+连接测试，自动对比两种字节序
    Test {
        /// 目标网卡 IfIndex
        #[arg(long)]
        if_index: u32,
        /// 目标地址 host:port（IPv4）
        #[arg(long)]
        target: String,
        /// 只测试指定字节序：host 或 network（默认两种都测）
        #[arg(long, value_parser = parse_byte_order)]
        byte_order: Option<ByteOrder>,
    },
    /// 双网卡并发压测：验证两条链路可同时承载连接
    Dual {
        /// 网卡 A 的 IfIndex
        #[arg(long)]
        if_a: u32,
        /// 网卡 B 的 IfIndex
        #[arg(long)]
        if_b: u32,
        /// 链路 A 目标地址 host:port（IPv4）
        #[arg(long)]
        target: String,
        /// 链路 B 目标地址（缺省回退到 --target）。两网卡不同网段时，各自用本网段回显地址才能连通
        #[arg(long)]
        target_b: Option<String>,
        /// 每条链路并发连接数
        #[arg(long, default_value_t = 8)]
        per_link: usize,
        /// 字节序：host 或 network
        #[arg(long, value_parser = parse_byte_order, default_value = "network")]
        byte_order: ByteOrder,
        /// 读取回显源地址做 L3 强证据（目标须为 probe serve）
        #[arg(long)]
        l3: bool,
    },
}

fn parse_byte_order(s: &str) -> Result<ByteOrder> {
    match s.to_ascii_lowercase().as_str() {
        "host" => Ok(ByteOrder::Host),
        "network" => Ok(ByteOrder::Network),
        _ => bail!("字节序只能是 host 或 network，收到: {s}"),
    }
}

fn parse_target(s: &str) -> Result<SocketAddrV4> {
    let addr: std::net::SocketAddr = s.parse().with_context(|| format!("无法解析目标地址: {s}"))?;
    match addr {
        std::net::SocketAddr::V4(v4) => Ok(v4),
        std::net::SocketAddr::V6(_) => bail!("探针 P0 阶段仅支持 IPv4 目标"),
    }
}

fn find_adapter(if_index: u32) -> Result<Adapter> {
    let adapters = enumerate_adapters()?;
    adapters
        .into_iter()
        .find(|a| a.if_index == if_index)
        .with_context(|| format!("未找到 IfIndex={if_index} 的网卡，请先运行 list"))
}

/// 从回显服务读取一行：远端观察到的源地址。
/// 直接通过 socket2::Socket 的 Read 实现读取，避免重复包装 fd 造成的所有权问题。
fn read_remote_source(socket: &socket2::Socket) -> Result<String> {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).context("读取回显响应失败")?;
    Ok(line.trim().to_string())
}

fn print_result_table(results: &[BindResult]) {
    println!(
        "{:<22} {:<6} {:<16} {:<9} {:<9} {:<8} {:<8} {:<8} {:<8}",
        "网卡", "IfIdx", "绑定源IP", "字节序", "setsockopt", "connect", "L1本地", "L2路由", "L3远端"
    );
    println!("{}", "-".repeat(108));
    for r in results {
        let (l1, l2, l3) = match &r.verification {
            Some(v) => (
                if v.l1_bound_local { "OK" } else { "FAIL" },
                if v.l2_matches_expected {
                    "OK"
                } else {
                    match v.l2_route_if_index {
                        Some(i) => return_arrow(i),
                        None => "ERR",
                    }
                },
                if v.l3_matches_expected { "OK" } else { "-" },
            ),
            None => ("-", "-", "-"),
        };
        println!(
            "{:<22} {:<6} {:<16} {:<9} {:<9} {:<8} {:<8} {:<8} {:<8}",
            truncate(&r.adapter_name, 22),
            r.adapter_if_index,
            r.bound_source_ip,
            format!("{:?}", r.byte_order),
            if r.setsockopt_ok { "OK" } else { "FAIL" },
            if r.connect_ok { "OK" } else { "FAIL" },
            l1,
            l2,
            l3
        );
        if let Some(v) = &r.verification {
            if let Some(remote) = &v.l3_remote_source {
                println!("    L3 远端观察到源地址: {remote}（期望 {}）", r.bound_source_ip);
            }
        }
        if let Some(err) = r.last_error {
            println!("    WSA 错误码: {err}");
        }
    }
}

fn return_arrow(_if_index: u32) -> &'static str {
    "DIFF"
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max - 3).collect::<String>())
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::List { json } => {
            let adapters = enumerate_adapters()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&adapters)?);
            } else {
                println!(
                    "{:<6} {:<28} {:<18} {:<8} {:<8} {:<8}",
                    "IfIdx", "名称", "IPv4", "状态", "类型", "候选"
                );
                println!("{}", "-".repeat(82));
                for a in &adapters {
                    println!(
                        "{:<6} {:<28} {:<18} {:<8} {:<8} {:<8}",
                        a.if_index,
                        truncate(&a.name, 28),
                        a.ipv4.map(|ip| ip.to_string()).unwrap_or_else(|| "-".into()),
                        if a.is_up() { "Up" } else { "Down" },
                        if a.looks_virtual { "虚拟" } else { "物理" },
                        if a.is_candidate() { "是" } else { "否" }
                    );
                }
                println!("\n提示：候选 = Up + 有 IPv4 + 非回环。虚拟网卡仅提示，不作自动排除。");
            }
        }
        Commands::Serve { port } => {
            let listener = TcpListener::bind(("0.0.0.0", port))?;
            let actual = listener.local_addr()?;
            println!("回显服务已启动：{actual}");
            println!("对每个连接返回其观察到的源地址（L3 验证用）。Ctrl+C 退出。");
            let count = Arc::new(AtomicUsize::new(0));
            for stream in listener.incoming() {
                match stream {
                    Ok(mut stream) => {
                        let peer = stream.peer_addr()?;
                        let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                        println!("[{n}] 连接来自 {peer}");
                        let response = format!("{}\n", peer.ip());
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) => eprintln!("accept 失败: {e}"),
                }
            }
        }
        Commands::Test {
            if_index,
            target,
            byte_order,
        } => {
            let adapter = find_adapter(if_index)?;
            if !adapter.is_candidate() {
                bail!("网卡 {} 不是候选（Down / 无 IPv4 / 回环）", adapter.name);
            }
            let target = parse_target(&target)?;
            println!("目标网卡: {} (IfIndex={}, IP={:?})", adapter.name, adapter.if_index, adapter.ipv4);
            println!("目标: {target}\n");

            // 自动对比两种字节序：这是探针的核心价值。
            let orders: Vec<ByteOrder> = match byte_order {
                Some(o) => vec![o],
                None => vec![ByteOrder::Host, ByteOrder::Network],
            };
            let mut results = Vec::new();
            for order in orders {
                // 每次连接都读取回显源地址（L3）。
                let result = bind_and_connect(
                    &adapter,
                    target,
                    order,
                    Some(|socket: &socket2::Socket| read_remote_source(socket)),
                )?;
                results.push(result);
            }
            print_result_table(&results);

            println!("\n判定说明：");
            println!("  - setsockopt=OK  仅表示系统调用成功，不代表流量真的走指定网卡。");
            println!("  - L1=OK          getsockname 本地地址等于绑定 IP（必要条件）。");
            println!("  - L2=OK/DIFF     GetBestInterfaceEx 的路由预期；DIFF 不代表绑定失败，");
            println!("                   因为该函数不感知 socket 绑定，仅作参考。");
            println!("  - L3=OK          远端回显源地址等于绑定 IP —— 这是出口绑定的强证据。");
            println!("  - 字节序结论：若 Network 序 L3=OK 而 Host 序不然，则采用网络序；反之亦然。");
            println!("                两者皆 L3=OK 时，优先采用 MSDN/Chromium 的网络序以保持一致。");
        }
        Commands::Dual {
            if_a,
            if_b,
            target,
            target_b,
            per_link,
            byte_order,
            l3,
        } => {
            let a = find_adapter(if_a)?;
            let b = find_adapter(if_b)?;
            if !a.is_candidate() || !b.is_candidate() {
                bail!("两张网卡必须都是候选（Up + IPv4）");
            }
            if a.if_index == b.if_index {
                bail!("两张网卡 IfIndex 相同，无法做双链路验证");
            }
            let target_a = parse_target(&target)?;
            let target_b = match &target_b {
                Some(s) => parse_target(s)?,
                None => target_a,
            };
            println!("链路 A: {} (IfIndex={}, IP={:?}) -> {target_a}", a.name, a.if_index, a.ipv4);
            println!("链路 B: {} (IfIndex={}, IP={:?}) -> {target_b}", b.name, b.if_index, b.ipv4);
            println!("每条链路 {per_link} 连接，字节序 {byte_order:?}，L3 回显={l3}\n");

            // 真正并发：两条链路各占一个 OS 线程同时压测，而非串行。
            let start = Instant::now();
            let (res_a, res_b) = std::thread::scope(|s| {
                let h_a = s.spawn(|| {
                    (0..per_link)
                        .map(|_| {
                            bind_and_connect(
                                &a,
                                target_a,
                                byte_order,
                                if l3 { Some(read_remote_source as fn(&socket2::Socket) -> Result<String>) } else { None },
                            )
                        })
                        .collect::<Result<Vec<_>>>()
                });
                let h_b = s.spawn(|| {
                    (0..per_link)
                        .map(|_| {
                            bind_and_connect(
                                &b,
                                target_b,
                                byte_order,
                                if l3 { Some(read_remote_source as fn(&socket2::Socket) -> Result<String>) } else { None },
                            )
                        })
                        .collect::<Result<Vec<_>>>()
                });
                (
                    h_a.join().unwrap().unwrap_or_else(|e| panic!("链路 A 压测失败: {e}")),
                    h_b.join().unwrap().unwrap_or_else(|e| panic!("链路 B 压测失败: {e}")),
                )
            });
            let elapsed = start.elapsed();

            for (label, results) in [("A", &res_a), ("B", &res_b)] {
                for (i, r) in results.iter().enumerate() {
                    let mut line = format!(
                        "  {label} #{}: setsockopt={} connect={} src={}",
                        i + 1,
                        if r.setsockopt_ok { "OK" } else { "FAIL" },
                        if r.connect_ok { "OK" } else { "FAIL" },
                        r.bound_source_ip
                    );
                    if let Some(v) = &r.verification {
                        if let Some(src) = &v.l3_remote_source {
                            line.push_str(&format!(" L3={}", if v.l3_matches_expected { "OK" } else { "DIFF" }));
                            line.push_str(&format!(" (远端见 {src})"));
                        }
                    }
                    if let Some(err) = r.last_error {
                        line.push_str(&format!(" WSA={err}"));
                    }
                    println!("{line}");
                }
            }
            let ok_a = res_a.iter().filter(|r| r.connect_ok).count();
            let ok_b = res_b.iter().filter(|r| r.connect_ok).count();
            let l3_a = res_a.iter().filter(|r| r.verification.as_ref().map(|v| v.l3_matches_expected).unwrap_or(false)).count();
            let l3_b = res_b.iter().filter(|r| r.verification.as_ref().map(|v| v.l3_matches_expected).unwrap_or(false)).count();
            println!("\n汇总：链路 A {ok_a}/{per_link}，链路 B {ok_b}/{per_link}，耗时 {elapsed:?}");
            if l3 {
                println!("L3 强证据：链路 A {l3_a}/{per_link}，链路 B {l3_b}/{per_link}");
            }
            if ok_a > 0 && ok_b > 0 && (!l3 || (l3_a > 0 && l3_b > 0)) {
                println!("结论：两张物理网卡可同时承载绑定连接 —— 出口绑定成立。");
            } else {
                println!("结论：至少一张链路验证失败 —— 需排查字节序、防火墙或路由。");
            }
        }
    }
    Ok(())
}
