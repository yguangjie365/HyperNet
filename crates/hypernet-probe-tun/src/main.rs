//! hypernet-probe-tun —— P0-0 技术验证：Wintun 数据通路可行性探测。
//!
//! 分层验证（区分「不需要管理员」与「需要管理员」的边界）：
//!   probe  加载 wintun.dll、解析全部导出函数、查询运行中驱动版本（无需管理员）。
//!   create 尝试创建 TUN 适配器（需要管理员；普通权限预期失败，用于确认权限边界）。
//!
//! 本探针刻意不创建真实 TUN / 配路由 / 跑用户态栈 —— 那些是 P0-2 的职责，
//! 且需要 SYSTEM/管理员环境。这里只回答一个问题：Wintun 这条数据通路在本机
//! 「是否具备成立的静态与加载前提」，以及「权限门槛在哪」。

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use anyhow::{bail, Context, Result};

// ---------------------------------------------------------------------------
// Win32 最小声明（kernel32）
// ---------------------------------------------------------------------------

type Hmodule = *mut c_void;
type FarProc = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> Hmodule;
    fn GetProcAddress(h_module: Hmodule, lp_proc_name: *const i8) -> FarProc;
    fn FreeLibrary(h_module: Hmodule) -> i32;
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

// Wintun 函数指针类型
type GetRunningDriverVersionFn = unsafe extern "system" fn() -> u32;

/// Wintun 必须解析的关键导出（P0-2 会用到全集）。
const REQUIRED_EXPORTS: &[&str] = &[
    "WintunCreateAdapter",
    "WintunOpenAdapter",
    "WintunCloseAdapter",
    "WintunDeleteDriver",
    "WintunGetAdapterLUID",
    "WintunGetRunningDriverVersion",
    "WintunSetLogger",
    "WintunStartSession",
    "WintunEndSession",
    "WintunGetReadWaitEvent",
    "WintunReceivePacket",
    "WintunReleaseReceivePacket",
    "WintunAllocateSendPacket",
    "WintunSendPacket",
];

struct Lib(Hmodule);
impl Drop for Lib {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
}

fn load(dll_path: &Path) -> Result<Lib> {
    let abs = dll_path
        .canonicalize()
        .with_context(|| format!("wintun.dll 路径不存在: {}", dll_path.display()))?;
    let wide = to_wide(abs.as_os_str());
    let h = unsafe { LoadLibraryW(wide.as_ptr()) };
    if h.is_null() {
        let err = unsafe { GetLastError() };
        bail!("LoadLibraryW(wintun.dll) 失败, Win32 错误码: {err}");
    }
    Ok(Lib(h))
}

fn get_proc(lib: &Lib, name: &str) -> Option<FarProc> {
    let cname = std::ffi::CString::new(name).unwrap();
    let p = unsafe { GetProcAddress(lib.0, cname.as_ptr()) };
    if p.is_null() { None } else { Some(p) }
}

fn cmd_probe(dll_path: &Path) -> Result<()> {
    println!("=== Wintun 数据通路可行性探测（无需管理员）===");
    println!("DLL: {}\n", dll_path.display());

    let lib = load(dll_path)?;
    println!("✅ wintun.dll 加载成功");

    println!("\n关键导出函数解析:");
    let mut all_ok = true;
    for name in REQUIRED_EXPORTS {
        match get_proc(&lib, name) {
            Some(_) => println!("  ✅ {name}"),
            None => {
                println!("  ❌ {name} —— 缺失");
                all_ok = false;
            }
        }
    }
    if !all_ok {
        bail!("wintun.dll 缺少关键导出函数，无法支撑 P0-2 数据通路");
    }

    // WintunGetRunningDriverVersion: 0 = 驱动未加载（需 WintunInstallDriver / 管理员）。
    let p = get_proc(&lib, "WintunGetRunningDriverVersion")
        .context("无法解析 WintunGetRunningDriverVersion")?;
    let get_ver: GetRunningDriverVersionFn = unsafe { std::mem::transmute(p) };
    let version = unsafe { get_ver() };
    println!("\n运行中 Wintun 驱动版本: {version}");
    if version == 0 {
        println!("  ⚠️  驱动未加载 —— 创建 TUN 前需先安装 Wintun 驱动（需要管理员）");
    } else {
        let major = version >> 16;
        let minor = version & 0xFFFF;
        println!("  ✅ 驱动已加载: v{major}.{minor}");
    }

    println!("\n结论: DLL 加载 + API 符号 + 驱动状态探测完成。");
    println!("  静态前提: ✅ 成立（DLL 可用、导出齐全）");
    if version == 0 {
        println!("  驱动前提: ⚠️  待满足（需管理员安装驱动 / CreateAdapter 触发）");
    }
    Ok(())
}

fn cmd_create(dll_path: &Path, name: &str) -> Result<()> {
    println!("=== Wintun 适配器创建权限边界探测（需要管理员）===");
    let lib = load(dll_path)?;
    let p = get_proc(&lib, "WintunCreateAdapter")
        .context("无法解析 WintunCreateAdapter")?;
    // wintun 0.14: WINTUN_ADAPTER* WintunCreateAdapter(LPCWSTR Name, LPCWSTR TunnelType, const GUID* RequestedGUID)
    // 0.13 及更早是四参数（末尾多一个 DWORD* LastError），按旧签名调会读错栈。
    type CreateAdapterFn =
        unsafe extern "system" fn(*const u16, *const u16, *const c_void) -> *mut c_void;
    let create: CreateAdapterFn = unsafe { std::mem::transmute(p) };

    let name_w = to_wide(OsStr::new(name));
    let tunnel_type = to_wide(OsStr::new("HyPerNet"));
    let adapter =
        unsafe { create(name_w.as_ptr(), tunnel_type.as_ptr(), std::ptr::null()) };
    if adapter.is_null() {
        let err = unsafe { GetLastError() };
        println!("❌ 创建适配器失败 Win32={err}（普通权限下预期，需管理员/SYSTEM）");
        return Ok(()); // 预期结果，不算探针失败
    }
    println!("✅ 适配器创建成功（当前进程具备管理员权限）");
    // 仅关闭，不做后续配置 —— 交由 P0-2 在网络事务里完整管理。
    let p_close = get_proc(&lib, "WintunCloseAdapter").context("无法解析 WintunCloseAdapter")?;
    type CloseFn = unsafe extern "system" fn(*mut c_void);
    let close: CloseFn = unsafe { std::mem::transmute(p_close) };
    unsafe { close(adapter) };
    Ok(())
}

/// 网络事务验证：创建适配器 → 登记回滚 → 模拟后续失败 → 确认无残留。
///
/// 这是 P0-2「失败不留残渣」的最小可验证闭环：适配器的释放不靠显式清理，
/// 而是靠 WintunAdapter 的 Drop + NetworkTransaction 的逆序回滚。
fn cmd_txn(name: &str, commit: bool) -> Result<()> {
    use hypernet_nics::txn::NetworkTransaction;
    use hypernet_nics::wintun::{self, WintunAdapter};

    println!("=== 网络事务：Wintun 创建 + 回滚验证 ===");

    let api = wintun::load_default().context("加载 wintun.dll 失败")?;
    println!("DLL      : {}", api.path());
    let ver = api.running_driver_version();
    println!(
        "驱动版本 : {}",
        if ver == 0 {
            "未安装（首次创建时自动安装，需管理员）".to_string()
        } else {
            format!("{}.{}", ver >> 16, ver & 0xffff)
        }
    );

    let before: Vec<String> = hypernet_nics::enumerate_adapters()?
        .into_iter()
        .map(|a| a.name)
        .collect();
    println!("创建前网卡数: {}", before.len());

    let mut txn = NetworkTransaction::new();

    let adapter = WintunAdapter::create(&api, name, "HyperNet")?;
    let luid = adapter.luid();
    let adapter_name = adapter.name().to_string();
    println!("✅ 适配器已创建: {adapter_name}  LUID=0x{luid:016x}");

    txn.on_rollback("close wintun adapter", move || {
        println!("  [undo] 关闭适配器 {adapter_name}");
        drop(adapter);
    });
    println!("已登记回滚动作，共 {} 步", txn.step_count());

    if commit {
        txn.commit();
        println!("已提交事务 —— 适配器保留，需手动清理:");
        println!("  Get-NetAdapter | Where-Object Name -like '{name}*' | Remove-NetAdapter");
        return Ok(());
    }

    println!("模拟后续步骤失败，触发回滚…");
    drop(txn);

    // Windows 注销虚拟网卡有延迟，轮询几次
    let mut residual = true;
    for i in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let names: Vec<String> = hypernet_nics::enumerate_adapters()?
            .into_iter()
            .map(|a| a.name)
            .collect();
        if !names.iter().any(|n| n.contains(name)) {
            residual = false;
            println!("回滚后网卡数: {}（第 {} 次检查，残留已消失）", names.len(), i + 1);
            break;
        }
    }

    if residual {
        println!("⚠️  仍能枚举到 {name} 相关网卡，可能注销延迟较长");
    } else {
        println!("✅ 回滚干净，无残留适配器");
    }
    Ok(())
}

/// Ctrl+C 兜底：路由生效后被强行终止时 Drop 不会执行，用户会断网。
///
/// 这里只做一件事——删掉我们添加的两条 /1 路由（幂等，删不存在的路由不报错）。
/// handler 里不做分配、不打日志以外的复杂操作，避免在信号上下文里出错。
static TUN_IF_INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// TUN 的 LUID —— 新版路由 API 用它指定接口，绕开 IF_INDEX 歧义。
static TUN_LUID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// TUN 自身的 IPv4（`u32::from(Ipv4Addr)` 语义），供 Ctrl+C 兜底删路由时还原 next_hop。
static TUN_NEXT_HOP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn on_console_ctrl(_ctrl_type: u32) -> i32 {
    use std::sync::atomic::Ordering;
    let luid = TUN_LUID.load(Ordering::SeqCst);
    if luid != 0 {
        let hop = std::net::Ipv4Addr::from(TUN_NEXT_HOP.load(Ordering::SeqCst));
        for (dest, prefix) in hypernet_nics::route::split_default_routes() {
            let _ = hypernet_nics::route2::delete_route(
                luid,
                dest,
                prefix,
                hop,
                hypernet_nics::route2::PROTO_NETMGMT,
            );
        }
        eprintln!("\n[!] 捕获到中断，已兜底删除 TUN 路由");
    }
    1
}

/// 打印 IPv4 路由表（不需要管理员）。用于和 `route print -4` 对照，
/// 也是 ROW2 结构体布局的自证手段。
fn cmd_routes() -> Result<()> {
    use hypernet_nics::route2;

    let routes = route2::dump_routes()?;
    println!("IPv4 路由共 {} 条：", routes.len());
    for r in &routes {
        println!("  {r}");
    }
    println!("\n对照: 用 `route print -4` 检查 目标/掩码/网关/接口 是否一致");
    Ok(())
}

/// P0-2 网络闭环验证：适配器 → IP → /1 路由 → 校验 → 回滚。
///
/// 唯一会「动真格」的地方是两条 /1 路由：生效期间本机真实出站流量会被导向
/// TUN（而 TUN 尚未接用户态栈），表现为短暂断网。因此默认立即回滚，
/// 并注册 Ctrl+C 兜底与手动清理提示。
fn cmd_route(name: &str, hold_ms: u64, tun_ip: std::net::Ipv4Addr, no_session: bool) -> Result<()> {
    use hypernet_nics::route;
    use hypernet_nics::txn::NetworkTransaction;
    use hypernet_nics::wintun::{self, WintunAdapter};
    use std::sync::atomic::Ordering;

    const TARGET: std::net::Ipv4Addr = std::net::Ipv4Addr::new(8, 8, 8, 8);

    println!("=== P0-2 网络闭环：适配器 + IP + /1 路由 + 回滚 ===");
    unsafe {
        SetConsoleCtrlHandler(Some(on_console_ctrl), 1);
    }

    let api = wintun::load_default().context("加载 wintun.dll 失败")?;
    println!("DLL      : {}", api.path());

    let baseline = route::best_interface_for(TARGET)?;
    println!("基线     : 访问 {TARGET} → IfIndex={baseline}");

    let mut txn = NetworkTransaction::new();

    let adapter = WintunAdapter::create(&api, name, "HyperNet")?;
    let luid = adapter.luid();
    let adapter_name = adapter.name().to_string();
    println!("✅ 适配器已创建: {adapter_name}  LUID=0x{luid:016x}");
    // 开启 session。Wintun 的 miniport 在 ring buffer 打开后才真正激活，
    // 只创建适配器时接口会长时间停在非 Up 状态（第一版没开 session，
    // 接口 52 等 8 秒仍是 Down，导致加路由前置条件阻塞）。
    // 这里只开不读——P0-2 不消费数据，ring 满了驱动丢包即可。
    //
    // `--no-session`：Wintun 的 session 是**独占**的，同一适配器只能有一个。
    // P0-3 要把适配器交给 tun2socks 独占，此时本方必须不 start session，
    // 只保留适配器句柄（保持其存活）与网络配置。
    let session = if no_session {
        println!("   跳过 Wintun session（留给 tun2socks 独占）");
        None
    } else {
        let s = adapter.start_session(4)?;
        println!("✅ session 已开启（ring 4MB）");
        Some(s)
    };

    txn.on_rollback("close wintun adapter", move || {
        println!("  [undo] 关闭适配器 {adapter_name}");
        drop(adapter);
    });
    // 逆序回滚保证 session 先于 adapter 释放（Wintun 要求 EndSession 在 CloseAdapter 前）
    if let Some(s) = session {
        txn.on_rollback("end wintun session", move || {
            println!("  [undo] 结束 session");
            drop(s);
        });
    }

    let if_index = route::luid_to_if_index(luid).context("LUID 转接口索引失败")?;
    TUN_IF_INDEX.store(if_index, Ordering::SeqCst);
    println!("   接口索引 : {if_index}");

    let ctx = route::add_ipv4(if_index, tun_ip, 24)
        .with_context(|| format!("给接口 {if_index} 配置 {tun_ip}/24 失败"))?;
    println!("✅ IP 已配置: {tun_ip}/24");
    txn.on_rollback("remove ipv4 address", move || {
        println!("  [undo] 撤销 IP (ctx={ctx})");
        let _ = route::remove_ipv4(ctx);
    });

    // 等 DAD 完成。实测约 3~4 秒，期间地址是 Tentative、不参与转发，
    // 路由能加进表但内核判定不可达。这里用显式等待而不是固定 sleep。
    let t_dad = std::time::Instant::now();
    let (_, admin0, oper0) = route::if_state(if_index);
    println!(
        "   初始状态: admin={}({}) oper={}({})，等待 IPv4 通过 DAD…",
        admin0,
        route::describe_if_status(admin0),
        oper0,
        route::describe_if_status(oper0)
    );
    hypernet_nics::wait_ipv4_preferred(if_index, std::time::Duration::from_secs(10))
        .context("等待 IPv4 地址完成 DAD 失败")?;
    let (_, admin, oper) = route::if_state(if_index);
    println!(
        "✅ IPv4 已可用（DAD 耗时 {}ms）admin={}({}) oper={}({})",
        t_dad.elapsed().as_millis(),
        admin,
        route::describe_if_status(admin),
        oper,
        route::describe_if_status(oper)
    );
    println!("   注：Wintun 的 oper 恒为 Dormant，判断可用性要看 dad_state，不看 oper");

    // 直接尝试加路由，失败重试。
    //
    // 用 ROW2 + LUID：经典 CreateIpForwardEntry（IF_INDEX 版）在这个 Wintun
    // 适配器上稳定返回 160（参数错误），next_hop 与 route_type 的四种组合都试过。
    // ROW2 支持 LUID，绕开「NET_IFINDEX 与 IPv4 接口索引是否等价」的歧义。
    //
    // next_hop 两种都试：dump 出来的系统 on-link 路由（10.44.148.0/24 等）的
    // next_hop 就是 0.0.0.0，说明 ROW2 接受它；经典 API 不接受。0.0.0.0 是
    // on-link 的标准表达，比伪装成 TUN 自身 IP 更正确，所以优先。
    TUN_LUID.store(luid, Ordering::SeqCst);
    for (dest, prefix) in route::split_default_routes() {
        let mut chosen: Option<std::net::Ipv4Addr> = None;
        let mut last_err = String::new();
        'try_hop: for hop in [std::net::Ipv4Addr::UNSPECIFIED, tun_ip] {
            for attempt in 1..=4u32 {
                match hypernet_nics::route2::add_route(
                    luid,
                    dest,
                    prefix,
                    hop,
                    1,
                    hypernet_nics::route2::PROTO_NETMGMT,
                ) {
                    Ok(()) => {
                        println!(
                            "✅ 路由已添加: {dest}/{prefix} via {hop} {}（第 {attempt} 次尝试）",
                            if hop.is_unspecified() { "[on-link]" } else { "[TUN IP]" }
                        );
                        chosen = Some(hop);
                        break 'try_hop;
                    }
                    Err(e) => {
                        last_err = format!("{e:#}");
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                }
            }
        }
        let hop = match chosen {
            Some(h) => h,
            None => bail!("添加路由 {dest}/{prefix} 失败（两种 next_hop 均失败）: {last_err}"),
        };
        TUN_NEXT_HOP.store(u32::from(hop), Ordering::SeqCst);
        txn.on_rollback("delete split route", move || {
            println!("  [undo] 删除路由 {dest}/{prefix}");
            let _ = hypernet_nics::route2::delete_route(
                luid,
                dest,
                prefix,
                hop,
                hypernet_nics::route2::PROTO_NETMGMT,
            );
        });
    }

    // 先确认两条路由真的进了表（API 返回成功不等于表里有）
    if let Ok(routes) = hypernet_nics::route2::dump_routes() {
        let matched: Vec<_> = routes.iter().filter(|r| r.prefix_length == 1).collect();
        println!("\n表中 /1 路由 {} 条：", matched.len());
        for r in matched {
            println!("   {r}");
        }
    }

    // 强证据：让内核重新做一次出口决策。
    // 接口未 Up 时 GetBestInterfaceEx 会返回 1232(HOST_UNREACHABLE)，
    // 这本身是有效信息，不中断流程——后面的环回验证仍值得做。
    match route::best_interface_for(TARGET) {
        Ok(after) if after == if_index => {
            println!("\n✅ 路由生效：访问 {TARGET} → IfIndex={after}（已导向 TUN）");
        }
        Ok(after) => println!(
            "\n⚠️  内核仍选 IfIndex={after}（期望 {if_index}，基线 {baseline}）——路由在表中但未被选用"
        ),
        Err(e) => println!(
            "\n⚠️  内核判定目标不可达: {e:#}\n    （接口非 Up 时的预期表现；路由已在表中）"
        ),
    }

    // 环回防御：/1 路由一旦生效，Core 自己的出站请求也会被导向 TUN（而 TUN 还没接
    // 用户态栈），结果就是包被吞、连接挂死。P0-0 已验证 IP_UNICAST_IF 能把出口钉到
    // 指定网卡，这里在路由真实生效的状态下再验一次——这是 E2 入口能否成立的关键。
    let loop_target = std::net::SocketAddrV4::new(std::net::Ipv4Addr::new(223, 5, 5, 5), 443);
    match hypernet_nics::enumerate_adapters()?
        .into_iter()
        .find(|a| a.if_index == baseline)
    {
        Some(exit) => {
            println!(
                "\n环回防御 : 绑定 IfIndex={baseline}（{}）直连 {loop_target}",
                exit.name
            );
            match hypernet_nics::connect_via(&exit, loop_target, hypernet_nics::ByteOrder::Network) {
                Ok(r) => {
                    println!(
                        "  setsockopt={} connect={} 源地址={}",
                        if r.setsockopt_ok { "OK" } else { "FAIL" },
                        if r.connect_ok { "OK" } else { "FAIL" },
                        r.bound_source_ip
                    );
                    if r.connect_ok {
                        println!("✅ 环回防御成立：路由指向 TUN 时，绑定出口的 socket 仍直连物理网卡");
                    } else {
                        println!("❌ 环回防御不成立：连接未能出网，流量疑被 TUN 吞掉");
                    }
                }
                Err(e) => println!("  连接异常: {e}"),
            }
        }
        None => println!("\n⚠️  未找到 IfIndex={baseline} 的网卡，跳过环回防御验证"),
    }

    println!("已登记回滚动作，共 {} 步", txn.step_count());
    if hold_ms > 0 {
        println!(
            "\n保持 {}s 期间：可启动 tun2socks 接管 TUN",
            hold_ms / 1000
        );
        println!("  tun2socks -device wintun://{name} -proxy http://127.0.0.1:8080");
        println!("  此时本机上网流量会经 TUN；Ctrl+C 可提前结束并回滚");
        std::thread::sleep(std::time::Duration::from_millis(hold_ms));
    }

    println!("\n触发回滚（模拟后续步骤失败）…");
    drop(txn);
    TUN_IF_INDEX.store(0, Ordering::SeqCst);
    TUN_LUID.store(0, Ordering::SeqCst);
    TUN_NEXT_HOP.store(0, Ordering::SeqCst);

    match route::best_interface_for(TARGET) {
        Ok(r) if r == baseline => println!("回滚后   : 访问 {TARGET} → IfIndex={r}（已回到基线）"),
        Ok(r) => {
            println!("回滚后   : 访问 {TARGET} → IfIndex={r}（基线 {baseline}）");
            println!("⚠️  未回到基线，可能是系统中其它路由变动所致，请人工确认");
            println!("   手动清理: route delete 0.0.0.0 mask 128.0.0.0");
            println!("             route delete 128.0.0.0 mask 128.0.0.0");
        }
        Err(e) => {
            println!("回滚后   : 查询失败 {e:#}");
            println!("⚠️  请人工确认路由表已恢复:");
            println!("    route print -4 | findstr 128.0.0.0");
        }
    }

    let mut residual = true;
    for i in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let names: Vec<String> = hypernet_nics::enumerate_adapters()?
            .into_iter()
            .map(|a| a.name)
            .collect();
        if !names.iter().any(|n| n.contains(name)) {
            residual = false;
            println!("回滚后网卡数: {}（第 {} 次检查，残留消失）", names.len(), i + 1);
            break;
        }
    }
    if residual {
        println!("⚠️  仍能枚举到 {name}，注销可能较慢，请确认:");
        println!("    Get-NetAdapter | Where-Object Name -like '{name}*' | Remove-NetAdapter");
    } else {
        println!("✅ 适配器已注销，无残留");
    }

    println!("\n结论: 适配器/IP/路由的创建-校验-回滚闭环成立。");
    Ok(())
}

/// P0-3：接管一个**别人创建的** Wintun 适配器，只做网络配置。
///
/// 为什么需要这个模式：Wintun 的 session 是独占的，且 **DAD 必须靠 session 才能完成**
/// —— P0-2 实测：有 session 时 DAD 3.4s 通过、`oper=5(Dormant)`；`--no-session` 时
/// `oper=0` 且 DAD 10s 卡在 Tentative（ARP 探测发不出去）。
///
/// 所以正确的分工是：
/// - TUN 设备（创建 + session + 读包）→ tun2socks
/// - 网络配置（IP + DAD + 路由 + 回滚）→ 本进程
///
/// 本进程完全不碰 session，因此不需要跨进程传递句柄；按适配器名找到 IfIndex，
/// 再用 `ConvertInterfaceIndexToLuid` 换成 LUID 即可。
fn cmd_attach(name: &str, tun_ip: std::net::Ipv4Addr, hold_ms: u64) -> Result<()> {
    use hypernet_nics::route;
    use hypernet_nics::route2;
    use hypernet_nics::txn::NetworkTransaction;
    use std::sync::atomic::Ordering;

    const TARGET: std::net::Ipv4Addr = std::net::Ipv4Addr::new(8, 8, 8, 8);

    println!("=== P0-3 接管 TUN：按名字定位适配器，只做网络配置 ===");
    unsafe {
        SetConsoleCtrlHandler(Some(on_console_ctrl), 1);
    }

    let baseline = route::best_interface_for(TARGET)?;
    println!("基线     : 访问 {TARGET} → IfIndex={baseline}");
    println!("等待适配器 “{name}” 出现（tun2socks 是否已启动？）…");

    let started = std::time::Instant::now();
    let if_index = loop {
        if let Ok(list) = hypernet_nics::enumerate_adapters() {
            if let Some(a) = list.iter().find(|a| {
                a.name.eq_ignore_ascii_case(name)
                    || a.name.contains(name)
                    || a.description.contains(name)
            }) {
                break a.if_index;
            }
        }
        if started.elapsed() > std::time::Duration::from_secs(60) {
            if let Ok(list) = hypernet_nics::enumerate_adapters() {
                let mut cands: Vec<String> = list
                    .iter()
                    .filter(|a| {
                        let s = format!("{} {}", a.name, a.description).to_ascii_lowercase();
                        s.contains("wintun") || s.contains("hypernet")
                    })
                    .map(|a| format!("{} (if={})", a.name, a.if_index))
                    .collect();
                if cands.is_empty() {
                    bail!("60s 内未找到适配器 {name}，系统里也没有 Wintun 相关适配器");
                }
                cands.sort();
                bail!(
                    "60s 内未找到 “{name}”；疑似候选: {}",
                    cands.join(" | ")
                );
            }
            bail!("60s 内未找到适配器 {name}");
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    println!(
        "✅ 适配器已出现: {name}  IfIndex={if_index}（等待 {}ms）",
        started.elapsed().as_millis()
    );

    let luid = route::if_index_to_luid(if_index).context("IfIndex 转 LUID 失败")?;
    println!("   LUID     : 0x{luid:016x}");

    let mut txn = NetworkTransaction::new();

    let ctx = route::add_ipv4(if_index, tun_ip, 24)
        .with_context(|| format!("给接口 {if_index} 配置 {tun_ip}/24 失败"))?;
    println!("✅ IP 已配置: {tun_ip}/24");
    txn.on_rollback("remove ipv4 address", move || {
        println!("  [undo] 撤销 IP (ctx={ctx})");
        let _ = route::remove_ipv4(ctx);
    });

    // 这一步是 P0-3 的关键差别：session 由 tun2socks 持有，DAD 才能完成。
    let t_dad = std::time::Instant::now();
    let (_, admin0, oper0) = route::if_state(if_index);
    println!(
        "   初始状态: admin={}({}) oper={}({})，等待 DAD…",
        admin0,
        route::describe_if_status(admin0),
        oper0,
        route::describe_if_status(oper0)
    );
    hypernet_nics::wait_ipv4_preferred(if_index, std::time::Duration::from_secs(15))
        .context("等待 IPv4 完成 DAD 失败（tun2socks 的 session 是否已就绪？）")?;
    println!(
        "✅ IPv4 已可用（DAD 耗时 {}ms）",
        t_dad.elapsed().as_millis()
    );

    TUN_LUID.store(luid, Ordering::SeqCst);
    for (dest, prefix) in route::split_default_routes() {
        let mut chosen: Option<std::net::Ipv4Addr> = None;
        let mut last_err = String::new();
        'try_hop: for hop in [std::net::Ipv4Addr::UNSPECIFIED, tun_ip] {
            for attempt in 1..=4u32 {
                match route2::add_route(luid, dest, prefix, hop, 1, route2::PROTO_NETMGMT) {
                    Ok(()) => {
                        println!(
                            "✅ 路由已添加: {dest}/{prefix} via {hop} {}（第 {attempt} 次尝试）",
                            if hop.is_unspecified() { "[on-link]" } else { "[TUN IP]" }
                        );
                        chosen = Some(hop);
                        break 'try_hop;
                    }
                    Err(e) => {
                        last_err = format!("{e:#}");
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                }
            }
        }
        let hop = match chosen {
            Some(h) => h,
            None => bail!("添加路由 {dest}/{prefix} 失败: {last_err}"),
        };
        TUN_NEXT_HOP.store(u32::from(hop), Ordering::SeqCst);
        txn.on_rollback("delete split route", move || {
            println!("  [undo] 删除路由 {dest}/{prefix}");
            let _ = route2::delete_route(luid, dest, prefix, hop, route2::PROTO_NETMGMT);
        });
    }

    match route::best_interface_for(TARGET) {
        Ok(after) if after == if_index => {
            println!("\n✅ 路由生效：访问 {TARGET} → IfIndex={after}（已导向 TUN）");
        }
        Ok(after) => println!(
            "\n⚠️  内核仍选 IfIndex={after}（期望 {if_index}，基线 {baseline}）"
        ),
        Err(e) => println!("\n⚠️  内核判定不可达: {e:#}"),
    }

    println!("已登记回滚动作，共 {} 步", txn.step_count());
    if hold_ms > 0 {
        println!(
            "\n保持 {}s：tun2socks 应已接管流量，可另开终端执行 curl 验证",
            hold_ms / 1000
        );
        println!("  curl --noproxy \"*\" http://ip.3322.net");
        std::thread::sleep(std::time::Duration::from_millis(hold_ms));
    }

    println!("\n回滚网络配置（适配器由 tun2socks 负责销毁）…");
    drop(txn);
    TUN_LUID.store(0, Ordering::SeqCst);
    TUN_NEXT_HOP.store(0, Ordering::SeqCst);

    match route::best_interface_for(TARGET) {
        Ok(r) if r == baseline => println!("✅ 路由已回到基线 IfIndex={r}"),
        Ok(r) => println!("⚠️  回滚后走 IfIndex={r}（基线 {baseline}），请人工确认"),
        Err(e) => println!("⚠️  回滚后查询失败: {e:#}"),
    }
    println!("结论: 接管-配置-校验-回滚闭环完成（适配器生命周期归 tun2socks）");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");

    if cmd == "txn" {
        let name = args
            .iter()
            .skip(2)
            .find(|a| !a.starts_with("--"))
            .map(String::as_str)
            .unwrap_or("HyPerNet");
        let commit = args.iter().any(|a| a == "--commit");
        return cmd_txn(name, commit);
    }

    if cmd == "attach" {
        let name = args
            .iter()
            .skip(2)
            .find(|a| !a.starts_with("--"))
            .map(String::as_str)
            .unwrap_or("HyPerNet");
        let hold_ms = args
            .iter()
            .position(|a| a == "--hold")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let tun_ip = args
            .iter()
            .position(|a| a == "--ip")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok())
            .unwrap_or_else(|| std::net::Ipv4Addr::new(10, 99, 0, 1));
        return cmd_attach(name, tun_ip, hold_ms);
    }

    if cmd == "routes" {
        return cmd_routes();
    }

    if cmd == "route" {
        let name = args
            .iter()
            .skip(2)
            .find(|a| !a.starts_with("--"))
            .map(String::as_str)
            .unwrap_or("HyPerNet");
        let hold_ms = args
            .iter()
            .position(|a| a == "--hold")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let tun_ip = args
            .iter()
            .position(|a| a == "--ip")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok())
            .unwrap_or_else(|| std::net::Ipv4Addr::new(10, 99, 0, 1));
        let no_session = args.iter().any(|a| a == "--no-session");
        return cmd_route(name, hold_ms, tun_ip, no_session);
    }

    if args.len() < 3 {
        eprintln!("用法:");
        eprintln!("  hypernet-probe-tun probe  <wintun.dll>          加载与导出探测");
        eprintln!("  hypernet-probe-tun create <wintun.dll> [名称]   创建适配器（需管理员）");
        eprintln!("  hypernet-probe-tun txn    [名称] [--commit]     网络事务回滚验证（需管理员）");
        eprintln!("  hypernet-probe-tun routes                          打印 IPv4 路由表（无需管理员）");
        eprintln!("  hypernet-probe-tun attach [名称] [--hold ms] [--ip A.B.C.D]");
        eprintln!("                                                  接管已存在的 TUN（tun2socks 创建，需管理员）");
        eprintln!("  hypernet-probe-tun route  [名称] [--hold ms] [--ip A.B.C.D] [--no-session]");
        eprintln!("                                                  适配器+IP+/1路由+回滚闭环（需管理员）");
        eprintln!("                                                  --no-session 留给 tun2socks 独占");
        std::process::exit(2);
    }
    let dll = Path::new(&args[2]);
    match cmd {
        "probe" => cmd_probe(dll),
        "create" => cmd_create(dll, args.get(3).map(|s| s.as_str()).unwrap_or("HyPerNet Probe")),
        _ => {
            eprintln!("未知命令: {cmd}（可用: probe / create / txn / route）");
            std::process::exit(2);
        }
    }
}
