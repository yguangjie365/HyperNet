//! IPv4 接口地址与路由配置，全部走 IP Helper API。
//!
//! **为什么不调 `netsh` / `route.exe`**：本项目所在环境曾把 `sc.exe` 列入程序
//! 黑名单，外部可执行文件的可用性不由我们控制；直接调 API 既无外部依赖，
//! 又能拿到精确的 Win32 错误码用于诊断。
//!
//! **字节序**：这些 API 的地址参数按**网络字节序的内存布局**解释。在
//! little-endian 上必须用 [`net_order`]（等价 `u32::from_ne_bytes(octets)`）
//! 构造，否则地址会字节翻转——这与 `IP_UNICAST_IF` 是同一个坑，只是那次
//! 错在常量值、这次错在字节序。
//!
//! **路由策略**：不改系统默认路由，而是加 `0.0.0.0/1` 与 `128.0.0.0/1`
//! 两条更具体的路由指向 TUN。两条 /1 合起来覆盖整个 IPv4 空间且都比
//! 默认路由（/0）更具体，因此优先生效；删除时只删这两条，用户的默认
//! 路由自始至终没被动过——这是"失败不留残渣"的前提。

use anyhow::{bail, Result};
use std::net::Ipv4Addr;

const NO_ERROR: u32 = 0;
const ERROR_OBJECT_ALREADY_EXISTS: u32 = 5010;
const ERROR_NOT_FOUND: u32 = 1168;
const ERROR_OBJECT_NOT_FOUND: u32 = 4874;
const ERROR_FILE_NOT_FOUND: u32 = 2;

/// 直连路由（下一跳在链路上，TUN 场景用这个）。
pub const ROUTE_TYPE_DIRECT: u32 = 3;
/// 间接路由（经由下一跳）。
pub const ROUTE_TYPE_INDIRECT: u32 = 4;

/// 由 netmgmt 添加的路由（区别于 ICMP/自动学习）。创建路由必须显式指定。
const PROTO_NETMGMT: u32 = 3;

/// `MIB_IPFORWARDROW`：14 个 DWORD，纯 POD，无指针无对齐陷阱。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct MibIpForwardRow {
    dest: u32,
    mask: u32,
    policy: u32,
    next_hop: u32,
    if_index: u32,
    route_type: u32,
    proto: u32,
    age: u32,
    next_hop_as: u32,
    metric1: u32,
    metric2: u32,
    metric3: u32,
    metric4: u32,
    metric5: u32,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn CreateIpForwardEntry(route: *const MibIpForwardRow) -> u32;
    fn DeleteIpForwardEntry(route: *const MibIpForwardRow) -> u32;
    fn AddIPAddress(
        address: u32,
        mask: u32,
        if_index: u32,
        nte_context: *mut u32,
        nte_instance: *mut u32,
    ) -> u32;
    fn DeleteIPAddress(nte_context: u32) -> u32;
    fn ConvertInterfaceLuidToIndex(luid: *const u64, if_index: *mut u32) -> u32;
    fn ConvertInterfaceIndexToLuid(interface_index: u32, interface_luid: *mut u64) -> u32;
    fn GetBestInterfaceEx(sockaddr: *const std::ffi::c_void, best_if_index: *mut u32) -> u32;
    fn GetIfEntry(row: *mut MibIfRow) -> u32;
}

/// 把 IPv4 地址转成 API 期望的「网络字节序内存布局」DWORD。
fn net_order(ip: Ipv4Addr) -> u32 {
    u32::from_ne_bytes(ip.octets())
}

/// 前缀长度转点分掩码。
fn mask_of_prefix(prefix_len: u8) -> Option<Ipv4Addr> {
    if prefix_len > 32 {
        return None;
    }
    let bits: u32 = if prefix_len == 0 {
        0
    } else {
        u32::MAX << (32 - prefix_len)
    };
    Some(Ipv4Addr::from(bits))
}

/// LUID（Wintun 创建后返回）→ 接口索引。
pub fn luid_to_if_index(luid: u64) -> Result<u32> {
    let mut index: u32 = 0;
    let ret = unsafe { ConvertInterfaceLuidToIndex(&luid, &mut index) };
    if ret != NO_ERROR {
        bail!("ConvertInterfaceLuidToIndex 失败，Win32 {ret}");
    }
    Ok(index)
}

/// 接口索引 → LUID。
///
/// 用于「适配器不是我创建的」场景：P0-3 里 TUN 由 tun2socks 创建并持有 session，
/// 控制面只能按名字找到 IfIndex，其余配置需要 LUID 时靠这个换算。
pub fn if_index_to_luid(if_index: u32) -> Result<u64> {
    let mut luid: u64 = 0;
    let ret = unsafe { ConvertInterfaceIndexToLuid(if_index, &mut luid) };
    if ret != NO_ERROR {
        bail!("ConvertInterfaceIndexToLuid({if_index}) 失败，Win32 {ret}");
    }
    Ok(luid)
}

/// 给接口添加一个 IPv4 地址，返回可用于撤销的 NTE 上下文。
///
/// 用 `AddIPAddress`（而非 `CreateUnicastIpAddressEntry`）是因为 `MIB_UNICASTIPADDRESS_ROW`
/// 含 LUID/SOCKADDR_INET 联合体、布局风险高；`AddIPAddress` 只收三个 DWORD + 两个输出参数，
/// 且地址随接口销毁自动消失，不会留下持久化的静态配置。
pub fn add_ipv4(if_index: u32, ip: Ipv4Addr, prefix_len: u8) -> Result<u32> {
    let mask_ip = mask_of_prefix(prefix_len)
        .ok_or_else(|| anyhow::anyhow!("非法前缀长度 {prefix_len}"))?;
    let mut ctx: u32 = 0;
    let mut instance: u32 = 0;
    let ret = unsafe {
        AddIPAddress(
            net_order(ip),
            net_order(mask_ip),
            if_index,
            &mut ctx,
            &mut instance,
        )
    };
    if ret != NO_ERROR {
        bail!(
            "AddIPAddress({ip}/{prefix_len}, if={if_index}) 失败，Win32 {ret}{}",
            hint(ret)
        );
    }
    Ok(ctx)
}

/// 撤销 [`add_ipv4`] 添加的地址。
///
/// 幂等语义：`ERROR_NOT_FOUND(1168)` 视为成功——tun2socks 崩溃时适配器
/// 随之销毁，IP 一并消失，"目标已不存在" 即回滚目标已达成
/// （P0-4 崩溃自愈实测确认此路径；与 [`delete_route`] 的处理一致）。
pub fn remove_ipv4(nte_context: u32) -> Result<()> {
    let ret = unsafe { DeleteIPAddress(nte_context) };
    if ret == NO_ERROR || ret == ERROR_NOT_FOUND {
        return Ok(());
    }
    bail!("DeleteIPAddress(ctx={nte_context}) 失败，Win32 {ret}{}", hint(ret));
}

/// 添加一条 IPv4 路由。已存在视为成功（幂等）。
///
/// `route_type` 必须与 `next_hop` 语义一致，这是 `CreateIpForwardEntry` 报
/// `ERROR_BAD_ARGUMENTS(160)` 的常见原因：
/// - [`ROUTE_TYPE_DIRECT`]：目标在链路上，`next_hop` 必须是**接口自身的 IP**
/// - [`ROUTE_TYPE_INDIRECT`]：`next_hop` 是网关地址
///
/// 注意 `next_hop = 0.0.0.0` 是 `route.exe` 的语法糖（表示 on-link），
/// **API 层不接受**——传 0.0.0.0 会直接返回 160。
pub fn add_route(
    dest: Ipv4Addr,
    prefix_len: u8,
    next_hop: Ipv4Addr,
    if_index: u32,
    metric: u32,
    route_type: u32,
) -> Result<()> {
    let mask_ip = mask_of_prefix(prefix_len)
        .ok_or_else(|| anyhow::anyhow!("非法前缀长度 {prefix_len}"))?;
    let row = MibIpForwardRow {
        dest: net_order(dest),
        mask: net_order(mask_ip),
        policy: 0,
        next_hop: net_order(next_hop),
        if_index,
        route_type,
        proto: PROTO_NETMGMT,
        age: 0,
        next_hop_as: 0,
        metric1: metric,
        metric2: 0,
        metric3: 0,
        metric4: 0,
        metric5: 0,
    };
    let ret = unsafe { CreateIpForwardEntry(&row) };
    if ret == NO_ERROR || ret == ERROR_OBJECT_ALREADY_EXISTS {
        return Ok(());
    }
    bail!(
        "CreateIpForwardEntry({dest}/{prefix_len} via {next_hop} if={if_index} type={route_type}) 失败，Win32 {ret}{}",
        hint(ret)
    );
}

/// 删除一条 IPv4 路由。不存在视为成功（幂等）。
pub fn delete_route(
    dest: Ipv4Addr,
    prefix_len: u8,
    next_hop: Ipv4Addr,
    if_index: u32,
    route_type: u32,
) -> Result<()> {
    // 删除时必须提供与添加时一致的 dest/mask/if_index/next_hop/proto，
    // 否则内核会认为不匹配而返回「找不到元素」。
    let mask_ip = mask_of_prefix(prefix_len)
        .ok_or_else(|| anyhow::anyhow!("非法前缀长度 {prefix_len}"))?;
    let row = MibIpForwardRow {
        dest: net_order(dest),
        mask: net_order(mask_ip),
        policy: 0,
        next_hop: net_order(next_hop),
        if_index,
        route_type,
        proto: PROTO_NETMGMT,
        age: 0,
        next_hop_as: 0,
        metric1: 0,
        metric2: 0,
        metric3: 0,
        metric4: 0,
        metric5: 0,
    };
    let ret = unsafe { DeleteIpForwardEntry(&row) };
    if ret == NO_ERROR || ret == ERROR_NOT_FOUND || ret == ERROR_OBJECT_NOT_FOUND || ret == ERROR_FILE_NOT_FOUND
    {
        return Ok(());
    }
    bail!(
        "DeleteIpForwardEntry({dest}/{prefix_len} if={if_index}) 失败，Win32 {ret}{}",
        hint(ret)
    );
}

/// 查询内核认为访问 `target` 会走哪个接口。
///
/// 这是"路由是否真的生效"的直接证据——不是查表比对，而是让内核自己选一次。
pub fn best_interface_for(target: Ipv4Addr) -> Result<u32> {
    // sockaddr_in: family(2) + port(2) + addr(4) + zero(8)
    #[repr(C)]
    struct SockaddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: u32,
        sin_zero: [u8; 8],
    }
    const AF_INET: u16 = 2;
    let sa = SockaddrIn {
        sin_family: AF_INET,
        sin_port: 0,
        sin_addr: net_order(target),
        sin_zero: [0; 8],
    };
    let mut index: u32 = 0;
    let ret = unsafe {
        GetBestInterfaceEx(
            &sa as *const SockaddrIn as *const std::ffi::c_void,
            &mut index,
        )
    };
    if ret != NO_ERROR {
        bail!("GetBestInterfaceEx({target}) 失败，Win32 {ret}{}", hint(ret));
    }
    Ok(index)
}

/// `MIB_IFROW` 只需前几个字段即可读 `dwOperStatus`，但结构体必须整体足够大，
/// 否则 API 会按自身大小写入导致栈溢出。这里按真实布局给足 860 字节。
#[repr(C)]
struct MibIfRow {
    wsz_name: [u16; 256],
    index: u32,
    if_type: u32,
    mtu: u32,
    speed: u32,
    phys_addr_len: u32,
    phys_addr: [u8; 8],
    admin_status: u32,
    oper_status: u32,
    last_change: u32,
    in_octets: u32,
    in_ucast_pkts: u32,
    in_nucast_pkts: u32,
    in_discards: u32,
    in_errors: u32,
    in_unknown_protos: u32,
    out_octets: u32,
    out_ucast_pkts: u32,
    out_nucast_pkts: u32,
    out_discards: u32,
    out_errors: u32,
    out_qlen: u32,
    descr_len: u32,
    descr: [u8; 256],
}

/// 接口是否 operational up（`IF_OPER_STATUS` 1 = Up，与 lib.rs 的判定一致）。
pub fn interface_is_up(if_index: u32) -> bool {
    let mut row: MibIfRow = unsafe { std::mem::zeroed() };
    row.index = if_index;
    let ret = unsafe { GetIfEntry(&mut row) };
    ret == NO_ERROR && row.oper_status == 1
}

/// 读接口状态，返回 `(GetIfEntry 返回码, admin_status, oper_status)`。
///
/// 诊断用：Wintun 是虚拟 miniport，`oper_status` 的语义与物理网卡不同，
/// 不能简单地用 `== 1` 当门槛。
pub fn if_state(if_index: u32) -> (u32, u32, u32) {
    let mut row: MibIfRow = unsafe { std::mem::zeroed() };
    row.index = if_index;
    let ret = unsafe { GetIfEntry(&mut row) };
    (ret, row.admin_status, row.oper_status)
}

/// `IF_OPER_STATUS` / `IF_ADMIN_STATUS` 的中文说明（用于诊断输出）。
pub fn describe_if_status(code: u32) -> &'static str {
    match code {
        1 => "Up",
        2 => "Down",
        3 => "Testing",
        4 => "Unknown",
        5 => "Dormant",
        6 => "NotPresent",
        7 => "LowerLayerDown",
        _ => "?",
    }
}

/// 轮询等待接口 up（Wintun 配了 IP 之后需要一小段时间才转为 Up）。
pub fn wait_interface_up(if_index: u32, timeout: std::time::Duration) -> Result<()> {
    let started = std::time::Instant::now();
    while started.elapsed() < timeout {
        if interface_is_up(if_index) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    bail!(
        "接口 {if_index} 在 {}ms 内未转为 Up",
        timeout.as_millis()
    );
}

/// 常见错误码的可读提示。
fn hint(code: u32) -> &'static str {
    match code {
        5 => " —— 需要管理员权限",
        87 => " —— 参数无效",
        1168 => " —— 找不到元素（路由不存在或目标接口不对）",
        1231 => " —— 网络不可达",
        5010 => " —— 对象已存在",
        1169 => " —— 对象已存在",
        _ => "",
    }
}

/// TUN 网关对：`0.0.0.0/1` + `128.0.0.0/1`。
///
/// 返回 (目标, 前缀长度) 列表，供添加与删除共用——两侧必须完全一致，
/// 否则删不掉。
pub fn split_default_routes() -> [(Ipv4Addr, u8); 2] {
    [
        (Ipv4Addr::new(0, 0, 0, 0), 1),
        (Ipv4Addr::new(128, 0, 0, 0), 1),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_to_mask() {
        assert_eq!(mask_of_prefix(0), Some(Ipv4Addr::new(0, 0, 0, 0)));
        assert_eq!(mask_of_prefix(1), Some(Ipv4Addr::new(128, 0, 0, 0)));
        assert_eq!(mask_of_prefix(24), Some(Ipv4Addr::new(255, 255, 255, 0)));
        assert_eq!(mask_of_prefix(32), Some(Ipv4Addr::new(255, 255, 255, 255)));
        assert_eq!(mask_of_prefix(33), None);
    }

    #[test]
    fn split_routes_cover_entire_v4_space() {
        let routes = split_default_routes();
        assert_eq!(routes[0], (Ipv4Addr::new(0, 0, 0, 0), 1));
        assert_eq!(routes[1], (Ipv4Addr::new(128, 0, 0, 0), 1));
        // /1 + /1 恰好覆盖 /0，且互不重叠
        assert_eq!(routes[0].1 + routes[1].1, 2);
    }

    #[test]
    fn net_order_is_raw_memory_layout() {
        // 192.168.1.2 的地址字节序列在内存里必须就是 C0 A8 01 02
        let v = net_order(Ipv4Addr::new(192, 168, 1, 2));
        assert_eq!(v.to_ne_bytes(), [192, 168, 1, 2]);
    }

    #[test]
    fn struct_layout_matches_sdk() {
        // MIB_IPFORWARDROW 是 14 个 DWORD
        assert_eq!(std::mem::size_of::<MibIpForwardRow>(), 14 * 4);
        // MIB_IFROW 在 64 位下为 860 字节
        assert_eq!(std::mem::size_of::<MibIfRow>(), 860);
    }
}
