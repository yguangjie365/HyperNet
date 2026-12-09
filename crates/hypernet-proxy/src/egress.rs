//! 出口池：在若干物理网卡之间轮询，并给出「已绑定出口」的 TCP/UDP socket。
//!
//! 绑定的两层含义（P0-0 实测结论）：
//! 1. `bind(source_ip)` —— 源地址钉在网卡上
//! 2. `setsockopt(IP_UNICAST_IF)` —— **网络字节序**，覆盖内核默认路由决策
//!
//! 只有两层都做，在有 TUN `/1` 路由的情况下流量才会真的从物理网卡出去
//! （否则会被路由表导向 TUN，形成环路）。

use std::io::ErrorKind;
use std::net::{SocketAddrV4, TcpStream};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use hypernet_nics::{enumerate_adapters, set_unicast_if, Adapter, ByteOrder};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::scheduler::{BusyGuard, Scheduler};

pub struct EgressPool {
    adapters: Vec<Adapter>,
    scheduler: Scheduler,
}

impl EgressPool {
    pub fn new(if_indices: &[u32]) -> Result<Self> {
        if if_indices.is_empty() {
            bail!("出口池不能为空");
        }
        let mut adapters = Vec::with_capacity(if_indices.len());
        for &i in if_indices {
            let a = enumerate_adapters()?
                .into_iter()
                .find(|a| a.if_index == i)
                .with_context(|| format!("未找到 IfIndex={i} 的网卡"))?;
            if !a.is_candidate() {
                bail!("网卡 {} 不是候选（需 Up + IPv4）", a.name);
            }
            adapters.push(a);
        }
        let n = adapters.len();
        Ok(Self {
            adapters,
            scheduler: Scheduler::new(n),
        })
    }

    pub fn adapters(&self) -> &[Adapter] {
        &self.adapters
    }

    /// 调度下一个出口，返回 (索引, 网卡)。
    ///
    /// SWRR 加权轮转 + 忙碌出口排除（见 scheduler.rs）。
    /// 索引用于选定对应的上行 UDP socket（UDP 路径每个出口一个 socket）。
    pub fn pick(&self) -> (usize, &Adapter) {
        let idx = self.scheduler.pick();
        (idx, &self.adapters[idx])
    }

    /// 调度器访问（权重运行时调整、busy 快照透出给 UI）。
    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// 建立一条绑定指定出口的 TCP 连接。
    ///
    /// 成功返回 `(连接, BusyGuard)`：guard 在连接生命周期内维持该出口的
    /// busy 计数，转发结束离开作用域自动归还（RAII，不依赖调用方清理）。
    ///
    /// 健康归因（P1）：**超时**失败计入出口健康（连续超时 → 冷却退避）；
    /// refused/reset 等错误不计——那多半是目标服务器的问题，不是链路问题。
    pub fn tcp_connect(
        &self,
        idx: usize,
        target: SocketAddrV4,
        timeout: Duration,
    ) -> Result<(TcpStream, BusyGuard<'_>)> {
        let adapter = &self.adapters[idx];
        let src = adapter.ipv4.context("网卡无 IPv4")?;
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        sock.bind(&SockAddr::from(SocketAddrV4::new(src, 0)))
            .with_context(|| format!("bind 到 {src}:0 失败"))?;
        set_unicast_if(&sock, adapter.if_index, ByteOrder::Network)?;
        if let Err(e) = sock.connect_timeout(&SockAddr::from(target), timeout) {
            if e.kind() == ErrorKind::TimedOut {
                self.scheduler.report_failure(idx);
            }
            return Err(e).with_context(|| format!("连接 {target} 失败"));
        }
        self.scheduler.report_success(idx);
        let guard = self.scheduler.guard(idx);
        Ok((sock.into(), guard))
    }

    /// 创建一个绑定指定出口的 UDP socket。
    ///
    /// 源地址绑到网卡 IP 后，目标服务器的响应会回到 `(网卡IP, 随机端口)`，
    /// 因此这个 socket 天然只收本出口的响应，不会与其它出口串包。
    pub fn udp_socket(&self, adapter: &Adapter) -> Result<Socket> {
        let src = adapter.ipv4.context("网卡无 IPv4")?;
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        sock.bind(&SockAddr::from(SocketAddrV4::new(src, 0)))
            .with_context(|| format!("UDP bind 到 {src}:0 失败"))?;
        set_unicast_if(&sock, adapter.if_index, ByteOrder::Network)?;
        sock.set_read_timeout(Some(Duration::from_millis(600)))?;
        Ok(sock)
    }
}

/// 解析 `host` 为 IPv4：优先字面量，失败则走系统解析（**仅 TCP 用**）。
///
/// UDP 路径不要用它——DNS 查询本身就是 UDP，如果在这里递归解析域名会绕回自己。
pub fn resolve_ipv4(host: &str, port: u16) -> Result<std::net::Ipv4Addr> {
    if let Ok(v) = host.parse() {
        return Ok(v);
    }
    std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
        .ok()
        .and_then(|mut it| {
            it.find_map(|a| match a.ip() {
                std::net::IpAddr::V4(v) => Some(v),
                _ => None,
            })
        })
        .with_context(|| format!("域名解析失败: {host}"))
}

/// 取 socket 的本地端口（用于回 SOCKS5 的 BND 字段）。
pub fn local_port(sock: &Socket) -> Result<u16> {
    Ok(sock
        .local_addr()?
        .as_socket()
        .context("本地地址不是 socket")?
        .port())
}

/// 单向拷贝：从 src 读到 dst，返回转发字节数。
fn pump(src: &mut TcpStream, dst: &mut TcpStream) -> std::io::Result<u64> {
    use std::io::{Read, Write};
    let mut buf = [0u8; 32 * 1024];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        total += n as u64;
    }
    Ok(total)
}

/// 双向转发直到任一方向结束。两个方向各持一对独立 clone，避免借用冲突。
pub fn relay(client: &mut TcpStream, upstream: &mut TcpStream) -> Result<u64> {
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
