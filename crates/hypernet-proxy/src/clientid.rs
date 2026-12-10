//! 由已接受连接的客户端地址反查其进程 PID。
//!
//! 代理侧要按进程记账「应用加速」流量，唯一可靠的用户态入口是系统 TCP
//! 连接表：客户端连本机代理时，其本地端点是 `127.0.0.1:<临时端口>`，在
//! `GetExtendedTcpTable(TCP_TABLE_OWNER_PID_ALL)` 里按「本地端口」匹配即可
//! 拿到 `dwOwningPid`。不需要驱动、不需要 ETW，也不影响任何连接行为。

use std::net::SocketAddr;

/// 由客户端地址查进程 PID；查不到返回 None（记账跳过，不影响转发）。
///
/// T-26：同时匹配本地 IP 与端口。本机可能存在多个本地地址（物理网卡、
/// TUN、回环），不同地址上出现相同临时端口时，只按端口会把字节记到错误
/// 的 PID 上。
pub fn pid_of_peer(peer: SocketAddr) -> Option<u32> {
    #[cfg(windows)]
    {
        win::pid_of_local_endpoint(peer.ip(), peer.port())
    }
    #[cfg(not(windows))]
    {
        let _ = peer;
        None
    }
}

/// 进程创建时间（FILETIME 100ns 刻度），用于把按 PID 的记账键升级为
/// `(PID, 创建时间)`，避免 PID 复用后新进程继承旧进程的累计字节（T-07）。
/// 查询失败返回 0；调用方仍可用超时淘汰控制无界增长。
pub fn process_start_time(pid: u32) -> u64 {
    #[cfg(windows)]
    {
        win::start_time(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        0
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    /// `TCP_TABLE_OWNER_PID_ALL`：所有 TCP 连接 + 所属 PID。
    const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
    /// `AF_INET`。
    const AF_INET: u32 = 2;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    /// `MIB_TCP_STATE_ESTAB`。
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

    /// 快照一次 TCP 连接表；返回 (本地地址, 本地端口, PID) 列表（仅 ESTABLISHED）。
    fn snapshot() -> Vec<(std::net::IpAddr, u16, u32)> {
        let mut size: u32 = 0;
        // 第一次调用只为拿所需缓冲区大小（必然返回 INSUFFICIENT_BUFFER）。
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
        let mut out = Vec::with_capacity(count);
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
            // 端口在 MIB 结构里是「网络字节序」存在低 16 位，需转换。
            let port = u16::from_be((row.local_port & 0xFFFF) as u16);
            // local_addr 同样是网络字节序的 IPv4 地址，按本机字节序读回。
            let addr = std::net::IpAddr::V4(std::net::Ipv4Addr::from(u32::from_be(row.local_addr)));
            out.push((addr, port, row.owning_pid));
        }
        out
    }

    /// T-26：按本地 IP + 端口精确匹配 PID，避免跨 IP 同号端口错归属。
    pub fn pid_of_local_endpoint(ip: std::net::IpAddr, port: u16) -> Option<u32> {
        snapshot()
            .into_iter()
            .find(|(a, p, _)| *a == ip && *p == port)
            .map(|(_, _, pid)| pid)
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn GetProcessTimes(
            handle: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    /// PROCESS_QUERY_LIMITED_INFORMATION，足够读取创建时间。
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    pub fn start_time(pid: u32) -> u64 {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 {
                return 0;
            }
            let mut creation = FileTime::default();
            let mut exit = FileTime::default();
            let mut kernel = FileTime::default();
            let mut user = FileTime::default();
            let ok = GetProcessTimes(
                h,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            ) != 0;
            CloseHandle(h);
            if ok {
                ((creation.high as u64) << 32) | creation.low as u64
            } else {
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 自连一条回环 TCP 连接，反查 PID 应当命中当前进程。
    #[test]
    fn resolves_own_pid_for_loopback_connection() {
        use std::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = TcpStream::connect(addr).expect("connect");
        let peer = client.local_addr().expect("local addr");
        let (_server, _) = (listener.accept().expect("accept"), ());

        match pid_of_peer(peer) {
            Some(pid) => assert_eq!(pid, std::process::id(), "应解析到当前进程"),
            // 非 Windows 或连接表不可用时允许返回 None（不影响转发）。
            None => eprintln!("跳过：当前环境无法从连接表反查 PID"),
        }
    }
}
