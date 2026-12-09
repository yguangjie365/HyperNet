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

    if args.len() < 3 {
        eprintln!("用法:");
        eprintln!("  hypernet-probe-tun probe  <wintun.dll>          加载与导出探测");
        eprintln!("  hypernet-probe-tun create <wintun.dll> [名称]   创建适配器（需管理员）");
        eprintln!("  hypernet-probe-tun txn    [名称] [--commit]     网络事务回滚验证（需管理员）");
        std::process::exit(2);
    }
    let dll = Path::new(&args[2]);
    match cmd {
        "probe" => cmd_probe(dll),
        "create" => cmd_create(dll, args.get(3).map(|s| s.as_str()).unwrap_or("HyPerNet Probe")),
        _ => {
            eprintln!("未知命令: {cmd}（可用: probe / create / txn）");
            std::process::exit(2);
        }
    }
}
