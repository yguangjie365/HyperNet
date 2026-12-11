//! hypernet-nics —— 网卡发现、分类与出口绑定（P0-0 技术验证版）。
//!
//! 设计依据：`Doc/详细设计.md` v0.7 §2.2 / §4.1、`Doc/流量捕获与转发闭环设计.md`。
//!
//! 本实现刻意使用原始 Win32 FFI（`ws2_32` / `iphlpapi`）而非 windows-rs 高层封装，
//! 原因有二：
//!   1. 避免 windows-rs 各版本结构体字段命名漂移，确保探针在不同工具链下可编译；
//!   2. `IP_UNICAST_IF` 的参数字节序存在争议（MSDN 示意网络序，Go/Chromium 实现
//!      各有差异），探针必须能**同时测试主机序与网络序**，由实测数据定论，而非文档假设。

use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawSocket;
use std::ptr;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

// P0-2 网络基础：虚拟网卡与配置事务
pub mod route;
pub mod route2;
pub mod txn;
pub mod wintun;

// ---------------------------------------------------------------------------
// Win32 FFI 最小声明
// ---------------------------------------------------------------------------

const NO_ERROR: u32 = 0;
const ERROR_BUFFER_OVERFLOW: u32 = 111;
const AF_UNSPEC: u32 = 0;
const AF_INET: u16 = 2;
const IPPROTO_IP: i32 = 0;
// ws2ipdef.h: #define IP_UNICAST_IF 31 —— 不是 9（9 是 IP_TOS 附近，set 会返回 WSAEINVAL/10022）。
// 已由 SDK 头文件 + HypoMux / net-merge 两处参考实现三方交叉确认。
const IP_UNICAST_IF: i32 = 31;
const INVALID_SOCKET: isize = -1;
const SIO_ERROR: i32 = -1;

#[repr(C)]
#[derive(Clone, Copy)]
struct SockaddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: u32, // 网络字节序
    sin_zero: [u8; 8],
}

#[repr(C)]
struct SocketAddress {
    lp_sockaddr: *const SockaddrIn,
    i_sockaddr_length: i32,
}

#[repr(C)]
struct IpAdapterUnicastAddressLh {
    length: u32,
    flags: u32,
    next: *mut IpAdapterUnicastAddressLh,
    address: SocketAddress,
    prefix_origin: i32,
    suffix_origin: i32,
    dad_state: i32,
    valid_lifetime: u32,
    preferred_lifetime: u32,
    lease_lifetime: u32,
    on_link_prefix_length: u8,
}

/// IP_ADAPTER_ADDRESSES_LH 的前缀部分。仅读取前段字段，后段保留不访问。
#[repr(C)]
struct IpAdapterAddressesLh {
    length: u32,
    if_index: u32,
    next: *mut IpAdapterAddressesLh,
    adapter_name: *mut i8,
    first_unicast_address: *mut IpAdapterUnicastAddressLh,
    first_anycast_address: *mut std::ffi::c_void,
    first_multicast_address: *mut std::ffi::c_void,
    first_dns_server_address: *mut std::ffi::c_void,
    dns_suffix: *mut u16,
    description: *mut u16,
    friendly_name: *mut u16,
    physical_address: [u8; 8],
    physical_address_length: u32,
    flags: u32,
    mtu: u32,
    if_type: u32,
    oper_status: i32,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetAdaptersAddresses(
        family: u32,
        flags: u32,
        reserved: *mut std::ffi::c_void,
        addresses: *mut std::ffi::c_void,
        size_pointer: *mut u32,
    ) -> u32;
    fn GetBestInterfaceEx(sockaddr: *const std::ffi::c_void, best_if_index: *mut u32) -> u32;
}

#[link(name = "ws2_32")]
extern "system" {
    fn setsockopt(
        s: isize,
        level: i32,
        optname: i32,
        optval: *const u8,
        optlen: i32,
    ) -> i32;
    fn WSAGetLastError() -> i32;
}

unsafe fn wide_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.add(len) != 0 {
        len += 1;
        if len > 1024 {
            break;
        }
    }
    OsString::from_wide(std::slice::from_raw_parts(p, len))
        .to_string_lossy()
        .into_owned()
}

/// ANSI（`*mut i8`）字符串转 Rust String。IP_ADAPTER_ADDRESSES.AdapterName
/// 是 GUID 的安全/ANSI 表示（形如 `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`）。
unsafe fn ansi_to_string(p: *mut i8) -> String {
    if p.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// 公共类型
// ---------------------------------------------------------------------------

/// 网卡信息（对应详细设计的 Adapter 结构，P0 阶段取最小字段集）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Adapter {
    pub if_index: u32,
    pub name: String,
    pub description: String,
    /// 网卡 GUID（IP_ADAPTER_ADDRESSES.AdapterName），跨 DHCP 续租/热点重连稳定，
    /// 作为 UI 链路偏好（slot/启用态/权重）的持久化主键——不能用会变的 IPv4。
    pub guid: String,
    pub ipv4: Option<Ipv4Addr>,
    pub prefix_length: Option<u8>,
    pub if_type: u32,
    /// 接口 MTU（字节），来自 IP_ADAPTER_ADDRESSES.Mtu；0 表示驱动未上报。
    pub mtu: u32,
    /// IF_OPER_STATUS: 1 = IfOperStatusUp（见 ifdef.h / IP_ADAPTER_ADDRESSES.OperStatus）
    pub oper_status: i32,
    /// 该 IPv4 地址的 DAD 状态（`IP_DAD_STATE`）。`Tentative` 表示重复地址检测
    /// 尚未完成，此时地址不能用于收发——虚拟网卡没有对端应答 ARP 时会停在
    /// 这个状态，接口也就不会转为 Up。
    pub dad_state: Option<i32>,
    /// 基于名称/描述的启发式虚拟网卡判定，仅作提示，不作排除依据。
    pub looks_virtual: bool,
}

/// `IP_DAD_STATE` 的可读名。
pub fn describe_dad_state(code: i32) -> &'static str {
    match code {
        0 => "Invalid",
        1 => "Tentative(检测中)",
        2 => "Duplicate(地址冲突)",
        3 => "Deprecated",
        4 => "Preferred(可用)",
        _ => "?",
    }
}

/// 等待接口的 IPv4 地址完成 DAD（重复地址检测）并转为 `Preferred`。
///
/// 为什么必须等：`AddIPAddress` 配上的地址会先进入 `Tentative`，期间不参与转发。
/// Wintun 这类虚拟网卡没有对端应答 ARP，DAD 只能等超时（实测约 3~4 秒），
/// 在转 `Preferred` 之前**路由虽然能加进表，但内核判定目标不可达**
/// （`GetBestInterfaceEx` 返回 1232）。这是 P0-2 实测确定的时序。
///
/// 注意：**不能用 `IF_OPER_STATUS` 判断 Wintun 能否转发**——它的 `oper` 在
/// 整个生命周期内都是 `Dormant(5)`，即使地址已 `Preferred`、路由已生效。
/// 判断依据只能是 `dad_state == Preferred` 且有 IPv4 地址。
///
/// 遇到 `Duplicate`（地址冲突）立即失败，不白等。
pub fn wait_ipv4_preferred(if_index: u32, timeout: std::time::Duration) -> Result<()> {
    wait_ipv4_preferred_cancellable(if_index, timeout, &std::sync::atomic::AtomicBool::new(false))
}

/// 可取消版本的 DAD 等待：`cancel` 置位后立即返回错误（复审 R4）。
///
/// 服务停止发生在数据面启动窗口时，调用方需要能在 150ms 级别退出，
/// 而不是等满 DAD 超时。
pub fn wait_ipv4_preferred_cancellable(
    if_index: u32,
    timeout: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    use std::sync::atomic::Ordering;
    let started = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            bail!("操作已取消（等待 IPv4 DAD）");
        }
        if let Ok(list) = enumerate_adapters() {
            if let Some(a) = list.iter().find(|a| a.if_index == if_index) {
                match a.dad_state {
                    Some(4) if a.ipv4.is_some() => return Ok(()),
                    Some(2) => bail!(
                        "接口 {if_index} 的 IPv4 地址检测到冲突（Duplicate）: {:?}",
                        a.ipv4
                    ),
                    _ => {}
                }
            }
        }
        if started.elapsed() >= timeout {
            bail!(
                "接口 {if_index} 的 IPv4 地址在 {}ms 内未完成 DAD（仍非 Preferred）",
                timeout.as_millis()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

impl Adapter {
    pub fn is_up(&self) -> bool {
        // IF_OPER_STATUS: IfOperStatusUp = 1（不是 6；6 是 NotPresent）。
        self.oper_status == 1
    }

    /// 是否可作为聚合候选：状态 Up、有 IPv4、非回环。
    pub fn is_candidate(&self) -> bool {
        self.is_up() && self.ipv4.is_some() && !self.looks_loopback()
    }

    fn looks_loopback(&self) -> bool {
        let s = self.name.to_ascii_lowercase();
        s.contains("loopback") || s.contains("回环")
    }
}

/// IP_UNICAST_IF 参数字节序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ByteOrder {
    /// 直接传主机字节序的 u32（Go/部分实现采用）。
    Host,
    /// 传网络字节序（htonl；MSDN 与 Chromium 采用）。
    Network,
}

/// 出口验证级别（对应详细设计 §4.1 三级验证）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressVerification {
    /// L1：getsockname 检查本地地址是否等于绑定 IP。
    pub l1_bound_local: bool,
    pub l1_observed_local: Option<String>,
    /// L2：GetBestInterfaceEx 查询内核路由的预期出口。
    /// 注意：该函数不感知 socket 绑定，仅作"路由层预期"参考。
    pub l2_route_if_index: Option<u32>,
    pub l2_matches_expected: bool,
    /// L3：远端回显observed源地址（需配合 probe serve）。
    pub l3_remote_source: Option<String>,
    pub l3_matches_expected: bool,
}

/// 单次绑定测试结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindResult {
    pub adapter_name: String,
    pub adapter_if_index: u32,
    pub bound_source_ip: String,
    pub byte_order: ByteOrder,
    pub target: String,
    pub setsockopt_ok: bool,
    pub connect_ok: bool,
    pub last_error: Option<i32>,
    pub verification: Option<EgressVerification>,
}

// ---------------------------------------------------------------------------
// 网卡枚举
// ---------------------------------------------------------------------------

/// 依据网卡名与描述判定是否为虚拟网卡（纯函数，便于无 Win32 依赖地单测）。
///
/// v4.57：关键字表补 `tun2socks`。tun2socks 创建的 Wintun 适配器描述为
/// "tun2socks Tunnel"，原表只有 wintun/tap-windows 等关键字，恰好不含它，
/// 导致 Core 的 N-16 同名检查把正在运行的 TUN 自己误判为物理网卡而拒绝
/// 链路下发；同时让"允许同名残留 TUN（重启场景）"的设计真正生效。
pub fn classify_looks_virtual(name: &str, description: &str) -> bool {
    let s = format!("{} {}", name, description).to_ascii_lowercase();
    [
        "virtual",
        "vethernet",
        "vmware",
        "virtualbox",
        "tap-windows",
        "wintun",
        "tun2socks",
        "hyper-v",
        "wsl",
    ]
    .iter()
    .any(|k| s.contains(k))
}

/// 枚举系统全部网卡（含虚拟网卡），用于候选筛选与 Wintun IfIndex 对照。
pub fn enumerate_adapters() -> Result<Vec<Adapter>> {
    let mut size = 15_000u32;
    let mut buf = vec![0u8; size as usize];

    let ret = unsafe {
        GetAdaptersAddresses(
            AF_UNSPEC,
            0,
            ptr::null_mut(),
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            &mut size,
        )
    };
    if ret == ERROR_BUFFER_OVERFLOW {
        buf.resize(size as usize, 0);
    } else if ret != NO_ERROR {
        bail!("GetAdaptersAddresses 失败，Windows 错误码: {ret}");
    }

    let ret = unsafe {
        GetAdaptersAddresses(
            AF_UNSPEC,
            0,
            ptr::null_mut(),
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            &mut size,
        )
    };
    if ret != NO_ERROR {
        bail!("GetAdaptersAddresses(second) 失败，Windows 错误码: {ret}");
    }

    let mut adapters = Vec::new();
    let mut cur = buf.as_ptr() as *const IpAdapterAddressesLh;
    // 安全上限，防止异常链表导致死循环。
    for _ in 0..256 {
        if cur.is_null() {
            break;
        }
        let a = unsafe { &*cur };

        let name = unsafe { wide_to_string(a.friendly_name) };
        let description = unsafe { wide_to_string(a.description) };
        let guid = unsafe { ansi_to_string(a.adapter_name) };

        let mut ipv4 = None;
        let mut prefix_length = None;
        let mut dad_state = None;
        let mut ua = a.first_unicast_address;
        for _ in 0..32 {
            if ua.is_null() {
                break;
            }
            let u = unsafe { &*ua };
            if !u.address.lp_sockaddr.is_null()
                && u.address.i_sockaddr_length >= std::mem::size_of::<SockaddrIn>() as i32
            {
                let sa = unsafe { &*u.address.lp_sockaddr };
                if sa.sin_family == AF_INET {
                    ipv4 = Some(Ipv4Addr::from(u32::from_be(sa.sin_addr)));
                    prefix_length = Some(u.on_link_prefix_length);
                    dad_state = Some(u.dad_state);
                    break;
                }
            }
            ua = u.next;
        }

        let looks_virtual = classify_looks_virtual(&name, &description);

        adapters.push(Adapter {
            if_index: a.if_index,
            name,
            description,
            guid,
            ipv4,
            prefix_length,
            if_type: a.if_type,
            mtu: a.mtu,
            oper_status: a.oper_status,
            dad_state,
            looks_virtual,
        });

        cur = a.next;
    }

    Ok(adapters)
}

// ---------------------------------------------------------------------------
// 出口绑定与验证
// ---------------------------------------------------------------------------

/// 便捷封装：按指定出口建立一次连接并返回验证结果（不读取远端回显）。
///
/// 主要用途是「路由被指向 TUN 之后，绑定出口的 socket 是否仍能直连外网」——
/// 即环回防御验证。调用方不必为泛型参数写类型标注。
pub fn connect_via(
    adapter: &Adapter,
    target: SocketAddrV4,
    byte_order: ByteOrder,
) -> Result<BindResult> {
    bind_and_connect::<fn(&Socket) -> Result<String>>(adapter, target, byte_order, None)
}

/// 将套接字绑定到指定网卡并发起连接，返回三级验证结果。
///
/// `remote_source_reader`：若提供，连接成功后调用，返回值即"远端观察到的源地址"
/// （配合 `probe serve` 回显服务使用）。用于 L3 真实出口验证。
pub fn bind_and_connect<F>(
    adapter: &Adapter,
    target: SocketAddrV4,
    byte_order: ByteOrder,
    remote_source_reader: Option<F>,
) -> Result<BindResult>
where
    F: FnOnce(&Socket) -> Result<String>,
{
    let source_ip = adapter
        .ipv4
        .context("目标网卡没有 IPv4 地址，无法绑定")?;

    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
        .context("创建 TCP 套接字失败")?;

    // 步骤 1：源地址绑定 —— 将套接字本地 IP 钉到目标网卡。
    socket
        .bind(&SockAddr::from(SocketAddr::V4(SocketAddrV4::new(source_ip, 0))))
        .with_context(|| format!("bind 到 {source_ip}:0 失败"))?;

    // 步骤 2：接口索引强制 —— 覆盖内核默认路由决策。
    let if_value = match byte_order {
        ByteOrder::Host => adapter.if_index,
        ByteOrder::Network => adapter.if_index.to_be(),
    };
    let opt_bytes = if_value.to_ne_bytes();
    let ret = unsafe {
        setsockopt(
            socket.as_raw_socket() as isize,
            IPPROTO_IP,
            IP_UNICAST_IF,
            opt_bytes.as_ptr(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    let setsockopt_ok = ret == 0;
    if !setsockopt_ok {
        let err = unsafe { WSAGetLastError() };
        return Ok(BindResult {
            adapter_name: adapter.name.clone(),
            adapter_if_index: adapter.if_index,
            bound_source_ip: source_ip.to_string(),
            byte_order,
            target: target.to_string(),
            setsockopt_ok: false,
            connect_ok: false,
            last_error: Some(err),
            verification: None,
        });
    }

    // 三级验证：
    // L1 —— 绑定后本地地址校验。
    let l1_observed = socket
        .local_addr()
        .ok()
        .map(|a| a.as_socket().unwrap_or_else(|| SocketAddr::new(IpAddr::V4(source_ip), 0)).to_string());
    let l1_ok = socket
        .local_addr()
        .ok()
        .and_then(|a| match a.as_socket() {
            Some(SocketAddr::V4(v4)) => Some(*v4.ip() == source_ip),
            _ => None,
        })
        .unwrap_or(false);

    // L2 —— 内核路由查询（不感知 socket 绑定，仅作预期参考）。
    let mut best_if = 0u32;
    let sa = SockaddrIn {
        sin_family: AF_INET,
        sin_port: target.port().to_be(),
        sin_addr: u32::from(*target.ip()),
        sin_zero: [0; 8],
    };
    let l2_ret = unsafe {
        GetBestInterfaceEx(
            &sa as *const SockaddrIn as *const std::ffi::c_void,
            &mut best_if,
        )
    };
    let (l2_if, l2_match) = if l2_ret == NO_ERROR {
        (Some(best_if), best_if == adapter.if_index)
    } else {
        (None, false)
    };

    // 步骤 3：发起连接。
    let connect_res = socket.connect_timeout(&SockAddr::from(SocketAddr::V4(target)), std::time::Duration::from_secs(5));
    let connect_ok = connect_res.is_ok();
    let last_error = if connect_ok {
        None
    } else {
        Some(unsafe { WSAGetLastError() })
    };

    // L3 —— 远端回显源地址。
    let (l3_remote, l3_match) = if connect_ok {
        match remote_source_reader {
            Some(reader) => match reader(&socket) {
                Ok(s) => {
                    let matched = s.parse::<IpAddr>().map(|ip| ip == IpAddr::V4(source_ip)).unwrap_or(false)
                        || s.contains(&source_ip.to_string());
                    (Some(s), matched)
                }
                Err(_) => (None, false),
            },
            None => (None, false),
        }
    } else {
        (None, false)
    };

    Ok(BindResult {
        adapter_name: adapter.name.clone(),
        adapter_if_index: adapter.if_index,
        bound_source_ip: source_ip.to_string(),
        byte_order,
        target: target.to_string(),
        setsockopt_ok,
        connect_ok,
        last_error,
        verification: Some(EgressVerification {
            l1_bound_local: l1_ok,
            l1_observed_local: l1_observed,
            l2_route_if_index: l2_if,
            l2_matches_expected: l2_match,
            l3_remote_source: l3_remote,
            l3_matches_expected: l3_match,
        }),
    })
}

/// 仅设置 IP_UNICAST_IF 并报告结果，不发起连接（用于最小化排查）。
pub fn set_unicast_if(socket: &Socket, if_index: u32, byte_order: ByteOrder) -> Result<()> {
    let if_value = match byte_order {
        ByteOrder::Host => if_index,
        ByteOrder::Network => if_index.to_be(),
    };
    let opt_bytes = if_value.to_ne_bytes();
    let ret = unsafe {
        setsockopt(
            socket.as_raw_socket() as isize,
            IPPROTO_IP,
            IP_UNICAST_IF,
            opt_bytes.as_ptr(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    if ret != SIO_ERROR && ret == 0 {
        Ok(())
    } else {
        let err = unsafe { WSAGetLastError() };
        bail!("setsockopt(IP_UNICAST_IF, {byte_order:?}) 失败，WSA 错误码: {err}")
    }
}

/// 无效套接字常量（供外部诊断使用）。
pub const SOCKET_INVALID: isize = INVALID_SOCKET;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v457_tun2socks_adapter_is_virtual() {
        // v4.57：tun2socks 创建的 Wintun 适配器必须识别为虚拟网卡。
        // 这正是 N-16 同名检查误判的根源——实测网卡描述为 "tun2socks Tunnel"。
        assert!(classify_looks_virtual("HyperNet", "tun2socks Tunnel"));
        // 原有关键字仍需生效，防止回归。
        assert!(classify_looks_virtual("Ethernet", "Wintun Virtual Adapter"));
        assert!(classify_looks_virtual("vEthernet", "Hyper-V Virtual Ethernet Adapter"));
        // 真实物理网卡不应被误判为虚拟（否则 N-16 同名防护被架空）。
        assert!(!classify_looks_virtual("以太网", "Realtek PCIe GbE Family Controller"));
        assert!(!classify_looks_virtual("WLAN", "Intel(R) Wi-Fi 6 AX200 160MHz"));
    }
}
