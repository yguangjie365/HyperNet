//! SOCKS5（RFC 1928）服务端：CONNECT + UDP ASSOCIATE。
//!
//! 为什么必须支持 UDP：TUN 接管默认路由后，**DNS（UDP/53）和 QUIC（UDP/443）**
//! 也会被吞进 TUN。HTTP CONNECT 代理只能承载 TCP，会让用户"能连 IP 但打不开网站"。
//! SOCKS5 的 UDP ASSOCIATE 能在同一条隧道里转发 UDP，一次解决 DNS 与 QUIC。
//!
//! 每个 UDP 会话的出口按**五元组亲和**选择（v4.66）：同一 `(远IP, 远端口)`
//! 在生命周期内固定一个出口，避免逐包跨 WAN 导致服务器看到多个公网 IP / NAT
//! 映射（QUIC 路径验证、游戏会话稳定性）。每个出口一个独立 socket——
//! socket 绑定该网卡的源 IP，因此响应只会回到对应 socket，不会串包。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use socket2::{SockAddr, Socket};

use crate::egress::{self, EgressPool};

const VER: u8 = 0x05;
const METHOD_NO_AUTH: u8 = 0x00;
const METHOD_NONE: u8 = 0xFF;

const CMD_CONNECT: u8 = 0x01;
const CMD_UDP_ASSOCIATE: u8 = 0x03;

const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_IPV6: u8 = 0x04;

const REP_SUCCESS: u8 = 0x00;
const REP_GENERAL_FAILURE: u8 = 0x01;
const REP_CMD_NOT_SUPPORTED: u8 = 0x07;
const REP_ATYP_NOT_SUPPORTED: u8 = 0x08;

/// 处理一条 SOCKS5 连接（已确认首字节为 0x05）。
pub fn handle(mut client: TcpStream, pool: Arc<EgressPool>) {
    let peer = client
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".into());

    if let Err(e) = run(&mut client, &pool, &peer) {
        crate::log(format!("[{peer}] SOCKS5 结束: {e:#}"));
    }
}

fn run(client: &mut TcpStream, pool: &Arc<EgressPool>, peer: &str) -> Result<()> {
    negotiate(client)?;

    // ---- 请求头：VER CMD RSV ATYP ----
    let mut head = [0u8; 4];
    client.read_exact(&mut head).context("读取请求头失败")?;
    if head[0] != VER {
        bail!("请求版本号不是 5: {}", head[0]);
    }
    let cmd = head[1];
    let atyp = head[3];

    let (host, port) = match read_dest(client, atyp) {
        Ok(v) => v,
        Err(e) => {
            reply(client, REP_ATYP_NOT_SUPPORTED)?;
            bail!("{e}");
        }
    };

    match cmd {
        CMD_CONNECT => do_connect(client, pool, peer, &host, port),
        CMD_UDP_ASSOCIATE => do_udp_associate(client, pool, peer),
        other => {
            reply(client, REP_CMD_NOT_SUPPORTED)?;
            bail!("不支持的 CMD: 0x{other:02x}");
        }
    }
}

/// 握手：只接受"无认证"。
fn negotiate(client: &mut TcpStream) -> Result<()> {
    let mut head = [0u8; 2];
    client.read_exact(&mut head).context("读取握手失败")?;
    if head[0] != VER {
        bail!("握手版本号不是 5: {}", head[0]);
    }
    let n = head[1] as usize;
    let mut methods = vec![0u8; n];
    client.read_exact(&mut methods).context("读取认证方法失败")?;

    if methods.contains(&METHOD_NO_AUTH) {
        client.write_all(&[VER, METHOD_NO_AUTH])?;
        Ok(())
    } else {
        client.write_all(&[VER, METHOD_NONE])?;
        bail!("客户端不支持无认证（methods={methods:?}）");
    }
}

/// 读目标地址。返回 (host, port)，host 可能是域名（TCP 才允许）。
fn read_dest(client: &mut TcpStream, atyp: u8) -> Result<(String, u16)> {
    let host = match atyp {
        ATYP_IPV4 => {
            let mut b = [0u8; 4];
            client.read_exact(&mut b)?;
            Ipv4Addr::from(b).to_string()
        }
        ATYP_DOMAIN => {
            let mut l = [0u8; 1];
            client.read_exact(&mut l)?;
            let mut b = vec![0u8; l[0] as usize];
            client.read_exact(&mut b)?;
            String::from_utf8(b).context("域名不是合法 UTF-8")?
        }
        ATYP_IPV6 => bail!("暂不支持 IPv6 目标"),
        other => bail!("未知 ATYP: 0x{other:02x}"),
    };
    let mut p = [0u8; 2];
    client.read_exact(&mut p)?;
    Ok((host, u16::from_be_bytes(p)))
}

/// 回一个应答。`bnd` 是回给客户端的绑定地址（CONNECT 时无实际意义）。
fn reply(client: &mut TcpStream, rep: u8) -> Result<()> {
    reply_with_bnd(client, rep, Ipv4Addr::UNSPECIFIED, 0)
}

fn reply_with_bnd(
    client: &mut TcpStream,
    rep: u8,
    ip: Ipv4Addr,
    port: u16,
) -> Result<()> {
    let mut out = Vec::with_capacity(10);
    out.extend_from_slice(&[VER, rep, 0x00, ATYP_IPV4]);
    out.extend_from_slice(&ip.octets());
    out.extend_from_slice(&port.to_be_bytes());
    client.write_all(&out)?;
    client.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// CONNECT
// ---------------------------------------------------------------------------

fn do_connect(
    client: &mut TcpStream,
    pool: &Arc<EgressPool>,
    peer: &str,
    host: &str,
    port: u16,
) -> Result<()> {
    // 应用加速记账：由客户端地址反查 PID。查不到（非 Windows/连接表竞态）
    // 只记出口总量，不影响转发。
    let client_pid = client.peer_addr().ok().and_then(crate::clientid::pid_of_peer);
    let ip = match egress::resolve_ipv4(host, port) {
        Ok(v) => v,
        Err(e) => {
            reply(client, REP_GENERAL_FAILURE)?;
            bail!("{e}");
        }
    };
    let target = SocketAddrV4::new(ip, port);

    // 选出口。连接失败时再调度一次——多网卡场景下一条链路暂时不可达
    // （如 WLAN 网关抽风）不应让整个请求失败；调度器每次 pick 会轮换。
    // N-18：记录已失败出口并在重试时排除，避免高权重坏出口被反复命中。
    let n = pool.adapters().len();
    let mut last_err = None;
    let mut connected = None;
    let mut tried: Vec<usize> = Vec::with_capacity(n);
    for _ in 0..n {
        let (idx, adapter) = pool.pick_excluding(&tried);
        match pool.tcp_connect(idx, target, egress::CONNECT_TIMEOUT) {
            Ok((s, guard)) => {
                // T-24：健康归因统一由 `tcp_connect` 完成——只有超时/网络不可达
                // 等链路级错误才计入冷却，refused/reset 属目标侧问题不计数。
                // 这里不再对所有失败出口补报，否则会把 refused/reset 误伤为坏链路。
                connected = Some((idx, adapter, s, guard));
                break;
            }
            Err(e) => {
                crate::log(format!("[{peer}] 出口 {} 连接 {target} 失败: {e:#}", adapter.name));
                tried.push(idx);
                last_err = Some(e);
            }
        }
    }
    let (idx, adapter, mut upstream, _guard) = match connected {
        Some(v) => v,
        None => {
            reply(client, REP_GENERAL_FAILURE)?;
            bail!("所有出口均失败: {last_err:?}");
        }
    };

    let local = upstream.local_addr().context("读取本地地址失败")?;
    match local {
        SocketAddr::V4(v4) => reply_with_bnd(client, REP_SUCCESS, *v4.ip(), v4.port())?,
        _ => reply(client, REP_SUCCESS)?,
    }

    // 进入转发前清除握手超时（MN-10）：长连接转发不能带读超时
    let _ = client.set_read_timeout(None);
    // 流式记账：每段字节进吞吐窗口（长连接语义正确性依赖流式，见 pump 注释）
    let bytes = egress::relay(client, &mut upstream, &|n| {
        pool.record_bytes(idx, n);
        if let Some(pid) = client_pid {
            pool.record_app_bytes(pid, n);
        }
    })?;
    crate::log(format!(
        "[{peer}] SOCKS5 CONNECT {host}:{port} -> 出口 {} (IfIdx={}, src={:?}) 转发 {bytes} 字节",
        adapter.name, adapter.if_index, adapter.ipv4
    ));
    Ok(())
}

// ---------------------------------------------------------------------------
// UDP ASSOCIATE
// ---------------------------------------------------------------------------

/// UDP 会话亲和表（v4.66）。
///
/// 键为远端 `(IP, 端口)`——本 SOCKS5 会话已由 `client_udp` 锁定唯一客户端，
/// 因此远端二元组即构成事实上的五元组 `(client_ip, client_port, remote_ip,
/// remote_port, UDP)`。一个流在其生命周期内固定使用一个出口。
///
/// - `idle_timeout` 后未再出现的流被回收，下次包到达重新选路；
/// - `max_flows` 上限防止长时间运行后表无限增长。
struct UdpFlowTable {
    flows: HashMap<(IpAddr, u16), (usize, Instant)>,
    idle_timeout: Duration,
    max_flows: usize,
}

impl UdpFlowTable {
    fn new(idle_timeout: Duration, max_flows: usize) -> Self {
        Self {
            flows: HashMap::new(),
            idle_timeout,
            max_flows,
        }
    }

    /// 取该流已绑定的出口；无记录或已过期返回 None。
    ///
    /// 命中时刷新最后活动时间（HN-NEW-02）：TTL 语义是"空闲超时"，持续活跃
    /// 的流必须一直固定在原出口，不能因建立时长超过 TTL 被重新分配。
    fn get(&mut self, key: (IpAddr, u16), now: Instant) -> Option<usize> {
        let idle_timeout = self.idle_timeout;
        match self.flows.get_mut(&key) {
            Some((idx, seen)) => {
                if now.duration_since(*seen) <= idle_timeout {
                    *seen = now;
                    Some(*idx)
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// 为新流绑定出口，并做空闲/容量回收。
    fn bind(&mut self, key: (IpAddr, u16), idx: usize, now: Instant) {
        self.reap(now);
        if !self.flows.contains_key(&key) && self.flows.len() >= self.max_flows {
            // 容量已满：丢掉最旧的条目，为新流腾位置。
            if let Some(oldest) = self
                .flows
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(k, _)| *k)
            {
                self.flows.remove(&oldest);
            }
        }
        self.flows.insert(key, (idx, now));
    }

    fn reap(&mut self, now: Instant) {
        self.flows
            .retain(|_, (_, seen)| now.duration_since(*seen) <= self.idle_timeout);
    }
}

fn do_udp_associate(client: &mut TcpStream, pool: &Arc<EgressPool>, peer: &str) -> Result<()> {
    // N-25：控制连接对端 IP，用于校验 UDP 来源，防止本机其他进程先发包抢占会话。
    let peer_ip = peer
        .rsplit_once(':')
        .and_then(|(ip, _)| ip.parse::<std::net::IpAddr>().ok());
    // T-25：UDP 入口绑定到控制连接对端 IP。N-25 要求 UDP 包源 IP 必须等于
    // peer_ip；若入口固定绑回环，客户端经非回环地址连代理时源 IP 恒为
    // 127.0.0.1，与 peer_ip 不等会导致全量丢包。代理监听 0.0.0.0，对端 IP
    // 即客户端实际连接的本地地址，入口绑到它即可正确收发。
    let bind_ip = match peer_ip {
        Some(std::net::IpAddr::V4(v4)) => v4,
        _ => Ipv4Addr::LOCALHOST,
    };
    let front = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))
        .context("创建 UDP 入口 socket 失败")?;
    front
        .bind(&SockAddr::from(SocketAddrV4::new(bind_ip, 0)))
        .with_context(|| format!("UDP 入口 bind {bind_ip} 失败"))?;
    front.set_read_timeout(Some(Duration::from_millis(500)))?;
    // CR-1：控制连接必须有读超时。UDP 会话期间客户端通常不再发数据，
    // 空闲检测用的 client_is_closed→peek 若在阻塞 socket 上执行会永久挂起，
    // 主循环回不到 recv_from —— UDP 转发在首次空闲 500ms 后整体停摆
    //（DNS/QUIC 全挂）。空闲检测优先临时切非阻塞（复审 R3），
    // 这里的超时是 set_nonblocking 失败时的兜底。
    client.set_read_timeout(Some(Duration::from_millis(500)))?;
    let front_port = egress::local_port(&front)?;

    reply_with_bnd(client, REP_SUCCESS, bind_ip, front_port)?;
    crate::log(format!(
        "[{peer}] SOCKS5 UDP ASSOCIATE -> 入口 {bind_ip}:{front_port}（{} 个出口）",
        pool.adapters().len()
    ));

    // 每个出口一个 UDP socket：源 IP 不同，响应天然分流回来。
    let mut uplinks: Vec<Socket> = Vec::with_capacity(pool.adapters().len());
    for a in pool.adapters() {
        let s = pool.udp_socket(a)?;
        crate::log(format!("    出口 {} (IfIdx={}) UDP src={:?}", a.name, a.if_index, a.ipv4));
        uplinks.push(s);
    }

    let stop = Arc::new(AtomicBool::new(false));
    let client_udp: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));

    // 每个出口一个收包线程：把响应封成 SOCKS5 UDP 报文回给客户端。
    let readers: Vec<_> = uplinks
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let s = s.try_clone().expect("clone udp socket");
            let client_udp = client_udp.clone();
            let front = front.try_clone().expect("clone front socket");
            let stop = stop.clone();
            let pool = pool.clone();
            std::thread::spawn(move || {
                // socket2 的 recv_from 要求 MaybeUninit 缓冲
                let mut buf: Vec<MaybeUninit<u8>> = vec![MaybeUninit::uninit(); 65535];
                while !stop.load(Ordering::Relaxed) {
                    match s.recv_from(&mut buf) {
                        Ok((n, from)) => {
                            // 下行响应也进吞吐窗口（QUIC 下行常大于上行）
                            pool.record_down(idx, n as u64);
                            let dst = match *client_udp.lock().unwrap() {
                                Some(a) => a,
                                None => continue,
                            };
                            let from_v4 = match from.as_socket() {
                                Some(SocketAddr::V4(v4)) => v4,
                                _ => continue,
                            };
                            // SAFETY: 前 n 字节已被 recv_from 写入
                            let data =
                                unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
                            let mut out = Vec::with_capacity(n + 10);
                            out.extend_from_slice(&[0, 0, 0, ATYP_IPV4]); // RSV FRAG ATYP
                            out.extend_from_slice(&from_v4.ip().octets());
                            out.extend_from_slice(&from_v4.port().to_be_bytes());
                            out.extend_from_slice(data);
                            let _ = front.send_to(&out, &SockAddr::from(dst));
                        }
                        Err(_) => continue, // 超时：回到循环顶部检查 stop
                    }
                }
            })
        })
        .collect();

    // 主循环：客户端 -> 出口。UDP 会话亲和表：同一远端固定一个出口，
    // 空闲 60s 回收，最多 4096 条流（防长时间运行内存无限增长）。
    let mut flows = UdpFlowTable::new(Duration::from_secs(60), 4096);
    let mut sent: Vec<usize> = vec![0; pool.adapters().len()];
    let mut buf: Vec<MaybeUninit<u8>> = vec![MaybeUninit::uninit(); 65535];
    loop {
        match front.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Some(a) = from.as_socket() {
                    // N-25：UDP 源 IP 必须与控制连接一致，防止本机其他进程
                    // 先发包抢占会话。端口取首个包（客户端可能未在 ASSOCIATE
                    // 请求中声明端口）。
                    if let Some(want) = peer_ip {
                        if a.ip() != want {
                            continue;
                        }
                    }
                    let mut cur = client_udp.lock().unwrap();
                    if cur.is_none() {
                        *cur = Some(a);
                    } else if *cur != Some(a) {
                        continue;
                    }
                }
                // SAFETY: 前 n 字节已被 recv_from 写入
                let data = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
                match parse_udp_packet(data) {
                    Ok((ip, port, payload)) => {
                        // v4.66：同一 UDP 流固定出口，不再逐包 pool.pick()。
                        let key = (IpAddr::V4(ip), port);
                        let now = Instant::now();
                        let idx = match flows.get(key, now) {
                            Some(i) if i < uplinks.len() => i,
                            _ => {
                                let (picked, _) = pool.pick();
                                flows.bind(key, picked, now);
                                picked
                            }
                        };
                        let adapter = &pool.adapters()[idx];
                        // 上行也进吞吐窗口（QUIC/DNS 流量此前完全漏计）
                        pool.record_up(idx, payload.len() as u64);
                        let dst = SocketAddr::V4(SocketAddrV4::new(ip, port));
                        match uplinks[idx].send_to(payload, &SockAddr::from(dst)) {
                            Ok(_) => sent[idx] += 1,
                            Err(e) => {
                                crate::log(format!("[{peer}] UDP 发送 {dst} 经 {} 失败: {e}", adapter.name))
                            }
                        }
                    }
                    Err(e) => crate::log(format!("[{peer}] UDP 报文无效: {e}")),
                }
            }
            Err(_) => {
                // 超时：检查控制连接是否还活着。SOCKS5 规定 TCP 连接结束时
                // 关联的 UDP 会话也要结束。
                if client_is_closed(client) {
                    break;
                }
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    for r in readers {
        let _ = r.join();
    }
    let dist: Vec<String> = pool
        .adapters()
        .iter()
        .zip(sent.iter())
        .map(|(a, n)| format!("{}={n}", a.name))
        .collect();
    crate::log(format!(
        "[{peer}] UDP ASSOCIATE 结束，共转发 {} 包（{}）",
        sent.iter().sum::<usize>(),
        dist.join(" ")
    ));
    Ok(())
}

/// 控制连接是否已被对端关闭。
///
/// 用**非阻塞 peek** 判断（复审 R3）：控制连接设置读超时后，阻塞 peek 会
/// 在最坏情况下占住主循环 500ms，期间到达的 UDP 包只能排队——空闲后的
/// 首个 DNS/QUIC 包被额外延迟。临时切非阻塞后 peek 立即返回：
/// EOF/错误 = 关闭，WouldBlock/TimedOut = 仍存活。
fn client_is_closed(client: &TcpStream) -> bool {
    let nonblocking = client.set_nonblocking(true).is_ok();
    let mut probe = [0u8; 1];
    let closed = match client.peek(&mut probe) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            false
        }
        Err(_) => true, // 连接出错视为关闭，结束会话
    };
    if nonblocking {
        let _ = client.set_nonblocking(false);
    }
    closed
}

/// 解析 SOCKS5 UDP 报文：`RSV(2) FRAG(1) ATYP(1) DST.ADDR DST.PORT DATA`。
///
/// 域名形式在这里**故意拒绝**：UDP 路径若去解析域名，DNS 查询本身又是 UDP，
/// 会绕回自己形成递归。
fn parse_udp_packet(buf: &[u8]) -> Result<(Ipv4Addr, u16, &[u8])> {
    if buf.len() < 4 {
        bail!("报文过短 ({} 字节)", buf.len());
    }
    if buf[2] != 0 {
        bail!("不支持分片 (FRAG={})", buf[2]);
    }
    let atyp = buf[3];
    let mut off = 4usize;
    let ip = match atyp {
        ATYP_IPV4 => {
            if buf.len() < off + 4 {
                bail!("IPv4 地址不完整");
            }
            let ip = Ipv4Addr::new(buf[off], buf[off + 1], buf[off + 2], buf[off + 3]);
            off += 4;
            ip
        }
        ATYP_DOMAIN => bail!("UDP 路径不支持域名目标（会与 DNS 递归）"),
        ATYP_IPV6 => bail!("暂不支持 IPv6"),
        other => bail!("未知 ATYP: 0x{other:02x}"),
    };
    if buf.len() < off + 2 {
        bail!("端口不完整");
    }
    let port = u16::from_be_bytes([buf[off], buf[off + 1]]);
    off += 2;
    Ok((ip, port, &buf[off..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_flow_affinity_sticks_to_same_egress() {
        // v4.66：同一 (IP, port) 在超时前必须始终返回同一出口。
        let mut flows = UdpFlowTable::new(Duration::from_secs(60), 16);
        let key = (IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)), 27015);
        let now = Instant::now();
        assert_eq!(flows.get(key, now), None);
        flows.bind(key, 1, now);
        assert_eq!(flows.get(key, now + Duration::from_secs(30)), Some(1));
        assert_eq!(flows.get(key, now + Duration::from_secs(50)), Some(1));
    }

    #[test]
    fn udp_flow_expires_after_idle_timeout() {
        let mut flows = UdpFlowTable::new(Duration::from_secs(10), 16);
        let key = (IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443);
        let now = Instant::now();
        flows.bind(key, 0, now);
        assert_eq!(flows.get(key, now + Duration::from_secs(11)), None);
    }

    /// HN-NEW-02：持续活跃超过 TTL 的流必须固定在原出口。
    /// 每 10 秒一次活动、总时长 120 秒（远超 60 秒 TTL），出口不得变化。
    #[test]
    fn udp_flow_stays_bound_while_active_beyond_ttl() {
        let mut flows = UdpFlowTable::new(Duration::from_secs(60), 16);
        let key = (IpAddr::V4(Ipv4Addr::new(203, 0, 113, 20)), 27016);
        let start = Instant::now();
        flows.bind(key, 1, start);
        for step in 1..=12 {
            let now = start + Duration::from_secs(step * 10);
            assert_eq!(
                flows.get(key, now),
                Some(1),
                "第 {step} 次活动（{step}0 秒）时出口不应变化"
            );
        }
    }

    /// 空闲超过 TTL 后允许重新选择出口（与上一条互补）。
    #[test]
    fn udp_flow_rebinds_after_idle_gap() {
        let mut flows = UdpFlowTable::new(Duration::from_secs(60), 16);
        let key = (IpAddr::V4(Ipv4Addr::new(203, 0, 113, 21)), 27017);
        let start = Instant::now();
        flows.bind(key, 1, start);
        assert_eq!(flows.get(key, start + Duration::from_secs(30)), Some(1));
        // 30 秒后最后一次活动，再空闲 61 秒 → 过期。
        assert_eq!(flows.get(key, start + Duration::from_secs(30 + 61)), None);
    }

    #[test]
    fn udp_flow_table_bounded() {
        // 容量满时淘汰最旧条目，表长不超过上限。
        let mut flows = UdpFlowTable::new(Duration::from_secs(60), 2);
        let base = Instant::now();
        flows.bind((IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 1), 0, base);
        flows.bind((IpAddr::V4(Ipv4Addr::new(1, 1, 1, 2)), 2), 1, base + Duration::from_millis(1));
        flows.bind((IpAddr::V4(Ipv4Addr::new(1, 1, 1, 3)), 3), 0, base + Duration::from_millis(2));
        assert_eq!(flows.flows.len(), 2);
        assert_eq!(flows.get((IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 1), base + Duration::from_millis(3)), None);
        assert_eq!(flows.get((IpAddr::V4(Ipv4Addr::new(1, 1, 1, 3)), 3), base + Duration::from_millis(3)), Some(0));
    }

    #[test]
    fn parse_udp_ipv4() {
        // RSV(2)=0 FRAG=0 ATYP=1 1.1.1.1:53 "hello"
        let mut p = vec![0, 0, 0, ATYP_IPV4, 1, 1, 1, 1, 0, 53];
        p.extend_from_slice(b"hello");
        let (ip, port, data) = parse_udp_packet(&p).unwrap();
        assert_eq!(ip, Ipv4Addr::new(1, 1, 1, 1));
        assert_eq!(port, 53);
        assert_eq!(data, b"hello");
    }

    #[test]
    fn reject_fragmented() {
        let p = vec![0, 0, 1, ATYP_IPV4, 1, 1, 1, 1, 0, 53];
        assert!(parse_udp_packet(&p).is_err());
    }

    #[test]
    fn reject_domain_target() {
        // ATYP=3 会让 UDP 路径递归到 DNS，必须显式拒绝
        let mut p = vec![0, 0, 0, ATYP_DOMAIN, 3];
        p.extend_from_slice(b"aaa");
        p.extend_from_slice(&[0, 53]);
        assert!(parse_udp_packet(&p).is_err());
    }

    #[test]
    fn reject_truncated() {
        assert!(parse_udp_packet(&[0, 0, 0, ATYP_IPV4, 1, 1]).is_err());
        assert!(parse_udp_packet(&[0, 0]).is_err());
    }

    #[test]
    fn client_is_closed_detects_eof_without_blocking() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();

        // 连接存活且无数据：非阻塞 peek 应立即返回“未关闭”
        let started = std::time::Instant::now();
        assert!(!client_is_closed(&client));
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "存活检测不应阻塞在 peek 上"
        );

        drop(server);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut closed = false;
        while std::time::Instant::now() < deadline {
            if client_is_closed(&client) {
                closed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(closed, "对端关闭后应检测到 EOF");
    }
}
