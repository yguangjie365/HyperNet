//! Wintun 动态加载与适配器生命周期。
//!
//! 设计约束：
//! - **不做静态链接**：wintun.dll 随应用分发、路径可变，缺失时要能给出明确提示而不是启动失败。
//! - **RAII 释放**：`WintunAdapter` 的 Drop 会调 `WintunCloseAdapter`。网络事务中途失败时，
//!   适配器随作用域销毁自动清理，不会留下孤儿虚拟网卡。
//! - API 签名按 wintun 0.14（`WintunCreateAdapter` 三参数；0.13 及更早是四参数带 LastError）。

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};

type Module = isize;
type AdapterHandle = *mut c_void;
type SessionHandle = *mut c_void;

/// NET_LUID_LH 是 8 字节联合体，这里只取原始值（配置 IP 时用）。
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct NetLuid {
    pub value: u64,
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(path: *const u16, file: isize, flags: u32) -> Module;
    fn GetProcAddress(module: Module, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: Module) -> i32;
    fn GetLastError() -> u32;
}

const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;

type CreateAdapterFn =
    unsafe extern "system" fn(*const u16, *const u16, *const c_void) -> AdapterHandle;
type CloseAdapterFn = unsafe extern "system" fn(AdapterHandle);
type StartSessionFn = unsafe extern "system" fn(AdapterHandle, u32) -> SessionHandle;
type EndSessionFn = unsafe extern "system" fn(SessionHandle);
type DriverVersionFn = unsafe extern "system" fn() -> u32;
type AdapterLuidFn = unsafe extern "system" fn(AdapterHandle, *mut NetLuid);

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn sym(module: Module, name: &str) -> Result<*mut c_void> {
    let cname = std::ffi::CString::new(name).map_err(|_| anyhow!("符号名含 NUL"))?;
    let p = unsafe { GetProcAddress(module, cname.as_ptr() as *const u8) };
    if p.is_null() {
        return Err(anyhow!("wintun.dll 缺少导出: {name}"));
    }
    Ok(p)
}

/// 已解析的 Wintun 函数表。
pub struct WintunApi {
    module: Module,
    create_adapter: CreateAdapterFn,
    close_adapter: CloseAdapterFn,
    start_session: StartSessionFn,
    end_session: EndSessionFn,
    driver_version: DriverVersionFn,
    adapter_luid: AdapterLuidFn,
    path: String,
}

// 函数指针本身可跨线程共享；适配器句柄由调用方保证不并发使用
unsafe impl Send for WintunApi {}
unsafe impl Sync for WintunApi {}

impl WintunApi {
    /// 从指定 DLL 路径加载（用 LOAD_WITH_ALTERED_SEARCH_PATH，避免被同名 DLL 劫持）。
    pub fn load(dll: &Path) -> Result<Arc<Self>> {
        if !dll.exists() {
            return Err(anyhow!("未找到 wintun.dll: {}", dll.display()));
        }
        let wpath = wide(&dll.to_string_lossy());

        let module = unsafe { LoadLibraryExW(wpath.as_ptr(), 0, LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module == 0 {
            let err = unsafe { GetLastError() };
            return Err(anyhow!("加载 wintun.dll 失败 (Win32 {err})"));
        }

        macro_rules! resolve {
            ($t:ty, $name:literal) => {{
                let raw = sym(module, $name)?;
                unsafe { std::mem::transmute::<*mut c_void, $t>(raw) }
            }};
        }

        let api = Self {
            module,
            create_adapter: resolve!(CreateAdapterFn, "WintunCreateAdapter"),
            close_adapter: resolve!(CloseAdapterFn, "WintunCloseAdapter"),
            start_session: resolve!(StartSessionFn, "WintunStartSession"),
            end_session: resolve!(EndSessionFn, "WintunEndSession"),
            driver_version: resolve!(DriverVersionFn, "WintunGetRunningDriverVersion"),
            adapter_luid: resolve!(AdapterLuidFn, "WintunGetAdapterLUID"),
            path: dll.display().to_string(),
        };
        Ok(Arc::new(api))
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// 已加载的 Wintun 驱动版本；0 表示驱动尚未安装（首次创建适配器时才安装）。
    pub fn running_driver_version(&self) -> u32 {
        unsafe { (self.driver_version)() }
    }
}

impl Drop for WintunApi {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

/// 一个已创建的虚拟网卡。Drop 时自动关闭，保证异常路径不留残渣。
pub struct WintunAdapter {
    api: Arc<WintunApi>,
    handle: AdapterHandle,
    name: String,
}

impl WintunAdapter {
    /// 创建适配器。需要管理员权限；首次调用会安装 Wintun 驱动。
    pub fn create(api: &Arc<WintunApi>, name: &str, tunnel_type: &str) -> Result<Self> {
        let wname = wide(name);
        let wtype = wide(tunnel_type);

        // RequestedGUID 传 null：由 Wintun 生成，避免固定 GUID 与其他实例冲突
        let handle =
            unsafe { (api.create_adapter)(wname.as_ptr(), wtype.as_ptr(), std::ptr::null()) };
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            let hint = match err {
                5 => " —— 需要管理员权限",
                0 => " —— 驱动未安装或安装被拒绝",
                _ => "",
            };
            return Err(anyhow!("WintunCreateAdapter 失败 (Win32 {err}){hint}"));
        }

        Ok(Self {
            api: Arc::clone(api),
            handle,
            name: name.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 适配器 LUID，配置 IP / 路由时需要。
    pub fn luid(&self) -> u64 {
        let mut luid = NetLuid::default();
        unsafe { (self.api.adapter_luid)(self.handle, &mut luid) };
        luid.value
    }

    /// 打开一个收发会话（P0-3 用户态栈接入点）。
    pub fn start_session(&self, capacity_mb: u32) -> Result<WintunSession> {
        let capacity = capacity_mb.saturating_mul(1024 * 1024).max(0x4_0000);
        let handle = unsafe { (self.api.start_session)(self.handle, capacity) };
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(anyhow!("WintunStartSession 失败 (Win32 {err})"));
        }
        Ok(WintunSession {
            api: Arc::clone(&self.api),
            handle,
        })
    }
}

impl Drop for WintunAdapter {
    fn drop(&mut self) {
        unsafe { (self.api.close_adapter)(self.handle) };
    }
}

/// 会话句柄，Drop 时结束。
pub struct WintunSession {
    api: Arc<WintunApi>,
    handle: SessionHandle,
}

impl Drop for WintunSession {
    fn drop(&mut self) {
        unsafe { (self.api.end_session)(self.handle) };
    }
}

/// 在常见位置查找 wintun.dll：exe 同目录 → `HYPERNET_WINTUN_DLL` 环境变量。
/// 生产环境由安装包放到 exe 同级（审查 MN-5：硬编码开发机绝对路径在
/// 其他机器上不存在，且若恰好存在同名文件可能加载非预期 DLL，删除）。
pub fn locate_dll() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("wintun.dll"));
        }
    }
    // 开发期兜底：环境变量显式注入（不写死路径）
    if let Ok(p) = std::env::var("HYPERNET_WINTUN_DLL") {
        candidates.push(p.into());
    }

    candidates.into_iter().find(|p| p.exists())
}

/// 便于调用方在错误里带上具体路径。
pub fn load_default() -> Result<Arc<WintunApi>> {
    let dll = locate_dll().context("未找到 wintun.dll（应与 exe 同目录）")?;
    WintunApi::load(&dll)
}
