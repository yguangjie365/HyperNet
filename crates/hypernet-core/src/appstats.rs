//! 进程级连接与「经代理流量」统计（应用加速页的真实数据源）。
//!
//! 口径说明（很重要，UI 文案与此一致）：
//! - `connections`：系统 TCP 连接表里该进程 ESTABLISHED 连接数（含直连）。
//! - `proxied`：其中真的走了加速通路的连接数，包含两种情况：
//!   1. 系统代理模式：对端是 `127.0.0.1:proxy_port`；
//!   2. TUN 全局分流：本地地址是 TUN 适配器地址（如 10.99.0.1），
//!      数据包由 tun2socks 接管后送入本代理。
//! - `proxied_bytes` / `bytes_per_sec`：本代理按客户端 PID 累计的转发字节。
//!   TUN 模式下代理看到的直接客户端是 tun2socks，因此字节记在 tun2socks
//!   名下；应用进程名下的 `proxied` 连接数才是判定「是否被加速」的依据。
//!   直连流量系统不提供用户态计数（需 WFP/ETW）。
//!
//! 因此「连接数 > 0 且 proxied == 0」是**可判定**的结论：该进程在直连，
//! 没有被加速。这正是 Steam/WeGame 这类自带网络栈程序的真实状态。

use std::collections::HashMap;
use std::net::Ipv4Addr;

use hypernet_protocol as proto;

/// 一条 ESTABLISHED 连接的摘要。
#[derive(Debug, Clone, Copy)]
pub struct Conn {
    pub pid: u32,
    /// 本地地址：TUN 分流时应用侧连接会绑定到 TUN 适配器地址。
    pub local_ip: Ipv4Addr,
    pub remote_ip: Ipv4Addr,
    pub remote_port: u16,
}

/// 单进程聚合结果。
#[derive(Debug, Clone)]
pub struct AppAgg {
    pub pid: u32,
    pub exe: String,
    pub connections: usize,
    pub proxied: usize,
}

#[cfg(windows)]
mod win {
    use super::{Conn, Ipv4Addr};
    use std::ffi::c_void;

    const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
    const AF_INET: u32 = 2;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const MIB_TCP_STATE_ESTAB: u32 = 5;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TcpRowOwnerPid {
        state: u32,
        local_addr: u32,
        local_port: u32,
        remote_addr: u32,
        remote_port: u32,
        owning_pid: u32,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(
            table: *mut c_void,
            size: *mut u32,
            order: i32,
            af: u32,
            class: u32,
            reserved: u32,
        ) -> u32;
    }

    pub fn established() -> Vec<Conn> {
        let mut size: u32 = 0;
        let rc = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                AF_INET,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if rc != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        let rc = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr() as *mut c_void,
                &mut size,
                0,
                AF_INET,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if rc != 0 {
            return Vec::new();
        }
        let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let row_size = std::mem::size_of::<TcpRowOwnerPid>();
        let mut out = Vec::new();
        for i in 0..count {
            let off = 4 + i * row_size;
            if off + row_size > buf.len() {
                break;
            }
            let mut row = TcpRowOwnerPid::default();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    buf[off..].as_ptr(),
                    &mut row as *mut TcpRowOwnerPid as *mut u8,
                    row_size,
                );
            }
            if row.state != MIB_TCP_STATE_ESTAB {
                continue;
            }
            // MIB 里的地址是小端存放的 IPv4 网络序整数；端口在低 16 位网络序。
            let local_ip = Ipv4Addr::from(u32::from_be(row.local_addr));
            let remote_ip = Ipv4Addr::from(u32::from_be(row.remote_addr));
            let remote_port = u16::from_be((row.remote_port & 0xFFFF) as u16);
            out.push(Conn {
                pid: row.owning_pid,
                local_ip,
                remote_ip,
                remote_port,
            });
        }
        out
    }
}

#[cfg(not(windows))]
mod win {
    use super::Conn;
    pub fn established() -> Vec<Conn> {
        Vec::new()
    }
}

/// 单条连接是否走了加速通路（系统代理或 TUN）。
fn connection_is_proxied(
    c: &Conn,
    proxy_port: u16,
    proxy_running: bool,
    tun_ip: Option<Ipv4Addr>,
) -> bool {
    let via_proxy = proxy_running
        && proxy_port != 0
        && c.remote_port == proxy_port
        && c.remote_ip.is_loopback();
    let via_tun = tun_ip.map(|ip| c.local_ip == ip).unwrap_or(false);
    via_proxy || via_tun
}

/// 按 PID 聚合连接（区分是否经代理/TUN）。
///
/// `proxy_port` 为 0 或代理未运行时，系统代理通路不成立；但 TUN 分流仍可能
/// 生效（tun2socks 把包送入代理），因此 TUN 判定独立进行。
pub fn aggregate(
    proxy_port: u16,
    proxy_running: bool,
    tun_ip: Option<Ipv4Addr>,
    exclude_pid: Option<u32>,
) -> Vec<AppAgg> {
    let conns = win::established();
    let mut by_pid: HashMap<u32, (usize, usize)> = HashMap::new();
    for c in conns {
        // tun2socks 自身持有大量 TUN 连接，不能算到任何应用名下。
        if exclude_pid == Some(c.pid) {
            continue;
        }
        let e = by_pid.entry(c.pid).or_insert((0, 0));
        e.0 += 1;
        if connection_is_proxied(&c, proxy_port, proxy_running, tun_ip) {
            e.1 += 1;
        }
    }
    let mut out: Vec<AppAgg> = by_pid
        .into_iter()
        .map(|(pid, (connections, proxied))| AppAgg {
            pid,
            exe: exe_of(pid),
            connections,
            proxied,
        })
        .collect();
    // 连接多的在前，便于 UI 直接取用。
    out.sort_by(|a, b| b.connections.cmp(&a.connections));
    out
}

/// 进程可执行文件名（小写）；查不到返回空串。
///
/// 带 PID→名称缓存：短命进程（如一次 curl 传输）在采样时可能已退出，
/// 退出后 `image_path` 会失败，若不留缓存，这条已发生的加速流量就会从
/// 列表里凭空消失（用户看到"刚下载了 24MB 却查不到是哪个程序"）。
pub fn exe_of(pid: u32) -> String {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<u32, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    if let Some(name) = crate::process::image_path(pid)
        .map(|p| crate::process::image_name(&p).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        if let Ok(mut m) = cache.lock() {
            // 缓存只保留近期条目，避免长期运行无限增长。
            if m.len() > 512 {
                m.clear();
            }
            m.insert(pid, name.clone());
        }
        return name;
    }
    cache
        .lock()
        .ok()
        .and_then(|m| m.get(&pid).cloned())
        .unwrap_or_default()
}

/// 组装 `app.stats` 结果。
///
/// `totals` 是代理侧按 PID 的累计字节；`rates` 是调用方算好的瞬时速率。
/// 只在连接表里出现的进程（直连、未加速）也会返回，`proxied_bytes=0`，
/// 这样 UI 能明确区分「在跑但没被加速」与「没在跑」。
/// T-06：只有 TUN 数据面确实 Running 时才启用 `tun_ip` 判据。
/// TUN 已停止却仍用配置地址判定，会把碰巧绑定同地址的直连连接误报为加速。
fn effective_tun_ip(tunnel_active: bool) -> Option<Ipv4Addr> {
    if !tunnel_active {
        return None;
    }
    hypernet_config::EngineConfig::load()
        .tun_ip
        .parse::<Ipv4Addr>()
        .ok()
}

pub fn build_result(
    proxy_port: u16,
    proxy_running: bool,
    tunnel_active: bool,
    tun2socks_pid: Option<u32>,
    totals: &HashMap<u32, u64>,
    rates: &HashMap<u32, u64>,
) -> proto::AppStatsResult {
    let tun_ip = effective_tun_ip(tunnel_active);
    let mut aggs = aggregate(proxy_port, proxy_running, tun_ip, tun2socks_pid);
    let mut seen: std::collections::HashSet<u32> = aggs.iter().map(|a| a.pid).collect();

    // 代理侧记过账、但连接已关闭的进程也保留一行（连接数 0，字节仍在）。
    for (pid, bytes) in totals {
        if *bytes == 0 || seen.contains(pid) {
            continue;
        }
        aggs.push(AppAgg {
            pid: *pid,
            exe: exe_of(*pid),
            connections: 0,
            proxied: 0,
        });
        seen.insert(*pid);
    }

    let apps = aggs
        .into_iter()
        .filter(|a| {
            // 进程已退出且无连接：拿不到 exe 名，UI 无法匹配规则，直接丢弃，
            // 避免列表里堆一串空 exe 的历史条目。
            let has_bytes = totals.get(&a.pid).copied().unwrap_or(0) > 0;
            a.connections > 0 || (has_bytes && !a.exe.is_empty())
        })
        .map(|a| proto::AppStatEntry {
            pid: a.pid,
            exe: a.exe,
            connections: a.connections,
            proxied: a.proxied,
            proxied_bytes: totals.get(&a.pid).copied().unwrap_or(0),
            bytes_per_sec: rates.get(&a.pid).copied().unwrap_or(0),
        })
        .collect();

    proto::AppStatsResult {
        apps,
        proxy_port,
        proxy_running,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_is_proxied_covers_proxy_and_tun() {
        let base = Conn {
            pid: 1,
            local_ip: Ipv4Addr::new(192, 168, 1, 2),
            remote_ip: Ipv4Addr::new(103, 28, 54, 101),
            remote_port: 443,
        };
        assert!(!connection_is_proxied(&base, 8080, true, None));

        let via_proxy = Conn {
            local_ip: Ipv4Addr::LOCALHOST,
            remote_ip: Ipv4Addr::LOCALHOST,
            remote_port: 8080,
            ..base
        };
        assert!(connection_is_proxied(&via_proxy, 8080, true, None));
        assert!(!connection_is_proxied(&via_proxy, 8080, false, None));

        let via_tun = Conn {
            local_ip: Ipv4Addr::new(10, 99, 0, 1),
            ..base
        };
        assert!(connection_is_proxied(
            &via_tun,
            8080,
            false,
            Some(Ipv4Addr::new(10, 99, 0, 1))
        ));
        assert!(!connection_is_proxied(&via_tun, 8080, false, None));
    }

    #[test]
    fn aggregate_marks_loopback_proxy_connections() {
        // 直接验证聚合逻辑：用当前进程的真实连接表（至少本测试的回环连接
        // 可能存在），只断言不 panic 且字段自洽。
        let aggs = aggregate(8080, true, Some(Ipv4Addr::new(10, 99, 0, 1)), None);
        for a in &aggs {
            assert!(a.connections >= a.proxied, "proxied 不应超过总连接数");
        }
    }

    #[test]
    fn build_result_filters_idle_processes() {
        let totals = HashMap::new();
        let rates = HashMap::new();
        let r = build_result(8080, false, false, None, &totals, &rates);
        assert_eq!(r.proxy_port, 8080);
        assert!(!r.proxy_running);
        // 没有任何连接与字节时不应返回空 exe 的行。
        for a in &r.apps {
            assert!(a.connections > 0 || a.proxied_bytes > 0);
        }
    }

    #[test]
    fn tun_ip_judgement_requires_running_tunnel() {
        assert_eq!(effective_tun_ip(false), None);
        // TUN 未启动时即便配置里有地址，也不能据本地地址判定 proxied。
        assert!(!connection_is_proxied(
            &Conn {
                pid: 9,
                local_ip: Ipv4Addr::new(10, 99, 0, 1),
                remote_ip: Ipv4Addr::new(103, 28, 54, 101),
                remote_port: 443,
            },
            8080,
            false,
            effective_tun_ip(false),
        ));
    }
}
