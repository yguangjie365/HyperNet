//! IPv4 路由（`MIB_IPFORWARD_ROW2` 路径）。
//!
//! 为什么需要第二套：
//!
//! 经典 `CreateIpForwardEntry`（`MIB_IPFORWARDROW`，见 `route.rs`）在 Wintun 适配器上
//! 稳定返回 `ERROR_BAD_ARGUMENTS(160)`——已排除 next_hop 与 route_type 的错误
//! （0.0.0.0 与接口自身 IP、DIRECT/INDIRECT 四种组合都试过）。
//!
//! 新版 API 的差别在于**用 `NET_LUID` 而不是 `IF_INDEX` 指定接口**，绕开了
//! 「IP Helper 的 NET_IFINDEX 与 IPv4 接口索引是否等价」这个歧义；并且
//! `InitializeIpForwardEntry` 会先把所有字段铺好默认值，只需要改必要项，
//! 不必手动填 14 个 DWORD。
//!
//! **布局策略**：先 `dump_routes()` 读出系统现有路由与 `route print -4` 对照，
//! 确认结构体解析正确后再写——读错写必错，而读不需要管理员，可以低成本自证。

use anyhow::{bail, Result};
use std::ffi::c_void;
use std::net::Ipv4Addr;

const NO_ERROR: u32 = 0;
const ERROR_OBJECT_ALREADY_EXISTS: u32 = 5010;
const ERROR_NOT_FOUND: u32 = 1168;
const ERROR_OBJECT_NOT_FOUND: u32 = 4874;
const ERROR_FILE_NOT_FOUND: u32 = 2;

const AF_INET: u16 = 2;

/// `MIB_IPROUTE_TYPE_DIRECT`
pub const ROUTE_TYPE_DIRECT: u32 = 3;
/// `MIB_IPROUTE_TYPE_INDIRECT`
pub const ROUTE_TYPE_INDIRECT: u32 = 4;

/// `SOCKADDR_IN`：16 字节。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SockaddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: u32,
    sin_zero: [u8; 8],
}

/// `SOCKADDR_INET` 是 union，最大成员是 `SOCKADDR_IN6`（28 字节）。
#[repr(C)]
#[derive(Clone, Copy)]
pub union SockaddrInet {
    ipv4: SockaddrIn,
    raw: [u8; 28],
}

impl SockaddrInet {
    /// 构造 IPv4 地址（`sin_addr` 取网络序内存布局）。
    pub fn v4(ip: Ipv4Addr) -> Self {
        SockaddrInet {
            ipv4: SockaddrIn {
                sin_family: AF_INET,
                sin_port: 0,
                sin_addr: u32::from_ne_bytes(ip.octets()),
                sin_zero: [0; 8],
            },
        }
    }

    /// 读回 IPv4 地址（非 IPv4 返回 None）。
    pub fn as_v4(&self) -> Option<Ipv4Addr> {
        let sa = unsafe { self.ipv4 };
        if sa.sin_family != AF_INET {
            return None;
        }
        Some(Ipv4Addr::from(sa.sin_addr.to_ne_bytes()))
    }
}

/// `IP_ADDRESS_PREFIX`：SOCKADDR_INET（28） + UINT8，对齐后 32 字节。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IpAddressPrefix {
    pub prefix: SockaddrInet,
    pub prefix_length: u8,
}

/// `MIB_IPFORWARD_ROW2`：104 字节（64 位下）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MibIpForwardRow2 {
    pub interface_luid: u64,
    pub interface_index: u32,
    pub destination_prefix: IpAddressPrefix,
    pub next_hop: SockaddrInet,
    pub site_prefix_length: u8,
    pub valid_lifetime: u32,
    pub preferred_lifetime: u32,
    pub metric: u32,
    pub protocol: u32,
    pub loopback: u8,
    pub autoconfigure_address: u8,
    pub publish: u8,
    pub immortal: u8,
    pub age: u32,
    pub origin: u32,
}

/// `MIB_IPFORWARD_TABLE2` 的头：ULONG NumEntries + 对齐填充到 8，
/// 之后紧跟 `NumEntries` 个 104 字节的行。
const TABLE2_HEADER: usize = 8;

#[link(name = "iphlpapi")]
extern "system" {
    fn InitializeIpForwardEntry(row: *mut MibIpForwardRow2);
    fn CreateIpForwardEntry2(row: *const MibIpForwardRow2) -> u32;
    fn DeleteIpForwardEntry2(row: *const MibIpForwardRow2) -> u32;
    fn GetIpForwardTable2(family: u16, table: *mut *mut c_void) -> u32;
    fn FreeMibTable(memory: *const c_void);
}

/// 一条路由的打印友好形式。
#[derive(Debug, Clone)]
pub struct RouteEntry {
    pub destination: Ipv4Addr,
    pub prefix_length: u8,
    pub next_hop: Ipv4Addr,
    pub interface_index: u32,
    pub interface_luid: u64,
    pub metric: u32,
    pub protocol: u32,
}

impl std::fmt::Display for RouteEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}/{} via {} if={} luid=0x{:016x} metric={} proto={}",
            self.destination,
            self.prefix_length,
            self.next_hop,
            self.interface_index,
            self.interface_luid,
            self.metric,
            self.protocol
        )
    }
}

/// 枚举 IPv4 路由表。
///
/// 不需要管理员权限——这也是它适合做「布局自证」的原因。
pub fn dump_routes() -> Result<Vec<RouteEntry>> {
    let mut table: *mut c_void = std::ptr::null_mut();
    let ret = unsafe { GetIpForwardTable2(AF_INET, &mut table) };
    if ret != NO_ERROR || table.is_null() {
        bail!("GetIpForwardTable2 失败，Win32 {ret}");
    }

    let mut out = Vec::new();
    unsafe {
        let count = *(table as *const u32) as usize;
        let rows = (table as *const u8).add(TABLE2_HEADER) as *const MibIpForwardRow2;
        for i in 0..count {
            let row = *rows.add(i);
            out.push(RouteEntry {
                destination: row
                    .destination_prefix
                    .prefix
                    .as_v4()
                    .unwrap_or(Ipv4Addr::UNSPECIFIED),
                prefix_length: row.destination_prefix.prefix_length,
                next_hop: row.next_hop.as_v4().unwrap_or(Ipv4Addr::UNSPECIFIED),
                interface_index: row.interface_index,
                interface_luid: row.interface_luid,
                metric: row.metric,
                protocol: row.protocol,
            });
        }
        FreeMibTable(table);
    }
    Ok(out)
}

/// 按接口 LUID + 目标前缀添加一条路由。
pub fn add_route(
    interface_luid: u64,
    destination: Ipv4Addr,
    prefix_length: u8,
    next_hop: Ipv4Addr,
    metric: u32,
    route_protocol: u32,
) -> Result<()> {
    let row = build_row(interface_luid, destination, prefix_length, next_hop, metric, route_protocol);
    let ret = unsafe { CreateIpForwardEntry2(&row) };
    if ret == NO_ERROR || ret == ERROR_OBJECT_ALREADY_EXISTS {
        return Ok(());
    }
    bail!("CreateIpForwardEntry2 失败，Win32 {ret}{}", hint(ret));
}

/// 按接口 LUID + 目标前缀删除一条路由（幂等）。
pub fn delete_route(
    interface_luid: u64,
    destination: Ipv4Addr,
    prefix_length: u8,
    next_hop: Ipv4Addr,
    route_protocol: u32,
) -> Result<()> {
    let row = build_row(interface_luid, destination, prefix_length, next_hop, 0, route_protocol);
    let ret = unsafe { DeleteIpForwardEntry2(&row) };
    if ret == NO_ERROR || ret == ERROR_NOT_FOUND || ret == ERROR_OBJECT_NOT_FOUND
        || ret == ERROR_FILE_NOT_FOUND
    {
        return Ok(());
    }
    bail!("DeleteIpForwardEntry2 失败，Win32 {ret}{}", hint(ret));
}

/// 构造一行：先让系统铺默认值，只覆盖必要的字段。
fn build_row(
    interface_luid: u64,
    destination: Ipv4Addr,
    prefix_length: u8,
    next_hop: Ipv4Addr,
    metric: u32,
    route_protocol: u32,
) -> MibIpForwardRow2 {
    let mut row: MibIpForwardRow2 = unsafe { std::mem::zeroed() };
    unsafe { InitializeIpForwardEntry(&mut row) };
    row.interface_luid = interface_luid;
    row.interface_index = 0; // LUID 优先；两者同时给会被判参数冲突
    row.destination_prefix = IpAddressPrefix {
        prefix: SockaddrInet::v4(destination),
        prefix_length,
    };
    row.next_hop = SockaddrInet::v4(next_hop);
    row.metric = metric;
    row.protocol = route_protocol;
    row
}

fn hint(code: u32) -> &'static str {
    match code {
        5 => " —— 需要管理员权限",
        87 => " —— 参数无效",
        160 => " —— 参数错误（目标前缀/下一跳/接口不匹配）",
        1168 => " —— 找不到元素",
        5010 => " —— 对象已存在",
        _ => "",
    }
}

/// `MIB_IPPROTO_NETMGMT`：由管理工具添加的路由。
pub const PROTO_NETMGMT: u32 = 3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_layout_matches_sdk() {
        assert_eq!(std::mem::size_of::<SockaddrIn>(), 16);
        assert_eq!(std::mem::size_of::<SockaddrInet>(), 28);
        assert_eq!(std::mem::size_of::<IpAddressPrefix>(), 32);
        assert_eq!(std::mem::size_of::<MibIpForwardRow2>(), 104);
    }

    #[test]
    fn v4_roundtrip() {
        for ip in [
            Ipv4Addr::new(0, 0, 0, 0),
            Ipv4Addr::new(10, 99, 0, 1),
            Ipv4Addr::new(192, 168, 1, 2),
            Ipv4Addr::new(255, 255, 255, 255),
        ] {
            assert_eq!(SockaddrInet::v4(ip).as_v4(), Some(ip));
        }
    }

    /// 读通才敢写：本机路由表必须能被解析出合理的默认路由。
    #[test]
    fn dump_routes_reads_default_route() {
        let routes = match dump_routes() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("跳过（GetIpForwardTable2 不可用）: {e}");
                return;
            }
        };
        assert!(!routes.is_empty(), "IPv4 路由表不应为空");
        // 默认路由 0.0.0.0/0 必须存在，且接口索引/下一跳非零
        let default = routes
            .iter()
            .find(|r| r.destination.is_unspecified() && r.prefix_length == 0)
            .expect("应存在默认路由 0.0.0.0/0");
        assert_ne!(default.interface_index, 0, "默认路由的接口索引不应为 0");
        assert_ne!(default.interface_luid, 0, "默认路由的 LUID 不应为 0");
        assert!(
            !default.next_hop.is_unspecified(),
            "默认路由的下一跳不应为 0.0.0.0"
        );
        eprintln!("默认路由: {default}");
    }
}
