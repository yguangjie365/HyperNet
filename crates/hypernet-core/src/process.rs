//! 客户端进程身份查询：审计 + 变更操作授权。

use std::path::{Path, PathBuf};

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ELEVATION_CLASS: u32 = 20;
const TOKEN_USER_CLASS: u32 = 1;

/// `TOKEN_ELEVATION`：仅一个 DWORD，表示令牌是否已提权。
#[repr(C)]
struct TokenElevation {
    token_is_elevated: u32,
}

#[repr(C)]
struct SidAndAttributes {
    sid: *mut std::ffi::c_void,
    attributes: u32,
}

#[repr(C)]
struct TokenUser {
    user: SidAndAttributes,
}

/// 最小 GUID 表示（仅用于 `SHGetKnownFolderPath`）。
#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `FOLDERID_Downloads`：{374DE290-123F-4565-9164-39C4925E467B}
const FOLDERID_DOWNLOADS: Guid = Guid {
    data1: 0x374D_E290,
    data2: 0x123F,
    data3: 0x4565,
    data4: [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B],
};

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn QueryFullProcessImageNameW(h: isize, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn GetCurrentProcess() -> isize;
    fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: isize, desired_access: u32, token: *mut isize) -> i32;
    fn GetTokenInformation(
        token: isize,
        class: u32,
        info: *mut std::ffi::c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *mut std::ffi::c_void, out: *mut *mut u16) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn SHGetKnownFolderPath(rfid: *const Guid, flags: u32, token: isize, path: *mut *mut u16) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(p: *mut std::ffi::c_void);
}

/// 取进程映像全路径。失败返回 None（权限不足或进程已退出）。
pub fn image_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h == 0 {
        return None;
    }

    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size) };
    unsafe {
        CloseHandle(h);
    }
    if ok == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..size as usize]))
}

/// 仅保留文件名，日志里比全路径更简洁。
pub fn image_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// 客户端进程令牌是否已提权（管理员）。
///
/// 管理员本来就能控制系统，因此对提权客户端放开变更操作；
/// 非管理员必须位于受信目录（见 [`is_trusted_client`]）。
pub fn is_elevated(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h == 0 {
        return false;
    }
    let mut token: isize = 0;
    let ok = unsafe { OpenProcessToken(h, TOKEN_QUERY, &mut token) };
    unsafe {
        CloseHandle(h);
    }
    if ok == 0 || token == 0 {
        return false;
    }
    let mut elevation = TokenElevation {
        token_is_elevated: 0,
    };
    let mut ret_len: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TOKEN_ELEVATION_CLASS,
            &mut elevation as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<TokenElevation>() as u32,
            &mut ret_len,
        )
    };
    unsafe {
        CloseHandle(token);
    }
    ok != 0 && elevation.token_is_elevated != 0
}

fn path_eq(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// 客户端是否允许执行变更操作（`tunnel.start/stop`、`engine.shutdown`）。
///
/// 授信优先级（防本地任意用户借助 LocalSystem 服务提权）：
/// 1. **HKLM SHA256 策略**（生产）：策略存在则 fail-closed——路径与哈希
///    必须同时匹配，不再回退同目录规则；策略不可读也拒绝。
/// 2. 客户端映像位于 Core 可执行文件同目录（开发/构建产物）；
/// 3. 或位于 `HYPERNET_TRUSTED_CLIENT_DIRS`（分号分隔）显式配置的目录；
/// 4. 或客户端令牌已提权（管理员本就有系统控制权）。
///
/// 只读方法（ping/status）不受此限制，避免切断 UI 的状态展示。
pub fn is_trusted_client(image: &str, pid: u32) -> bool {
    // 生产策略优先：一旦安装即独占授信判定（fail-closed）。
    match crate::policy::load() {
        Ok(Some(policy)) => {
            return crate::policy::verify(image, &policy).is_none();
        }
        Ok(None) => {} // 未安装策略 → 回退开发期同目录规则
        Err(e) => {
            crate::logging::warn(format!("授信策略不可读，拒绝变更操作: {e}"));
            return false;
        }
    }

    let core_dir: Option<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .and_then(|dir| dir.canonicalize().ok());

    if let (Some(core_dir), Ok(client)) = (core_dir, Path::new(image).canonicalize()) {
        if let Some(client_dir) = client.parent() {
            if path_eq(client_dir, &core_dir) {
                return true;
            }
            if let Ok(extra) = std::env::var("HYPERNET_TRUSTED_CLIENT_DIRS") {
                for dir in extra.split(';').map(str::trim).filter(|d| !d.is_empty()) {
                    if let Ok(dir) = Path::new(dir).canonicalize() {
                        if path_eq(client_dir, &dir) {
                            return true;
                        }
                    }
                }
            }
        }
    }

    is_elevated(pid)
}

/// 读取以 NUL 结尾的 UTF-16 字符串。
fn wide_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

/// 从令牌取用户 SID 字符串（`S-1-5-21-...`）。
fn token_user_sid(token: isize) -> Option<String> {
    let mut len: u32 = 0;
    unsafe {
        GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
    }
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            len,
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    let tu = unsafe { &*(buf.as_ptr() as *const TokenUser) };
    let mut s: *mut u16 = std::ptr::null_mut();
    let ok = unsafe { ConvertSidToStringSidW(tu.user.sid, &mut s) };
    if ok == 0 || s.is_null() {
        return None;
    }
    let out = wide_to_string(s);
    unsafe {
        LocalFree(s as *mut std::ffi::c_void);
    }
    Some(out)
}

/// 当前进程的用户 SID。
pub fn current_user_sid() -> Option<String> {
    let h = unsafe { GetCurrentProcess() };
    let mut token: isize = 0;
    let ok = unsafe { OpenProcessToken(h, TOKEN_QUERY, &mut token) };
    if ok == 0 || token == 0 {
        return None;
    }
    let sid = token_user_sid(token);
    unsafe {
        CloseHandle(token);
    }
    sid
}

/// 指定进程的用户 SID。
pub fn process_user_sid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h == 0 {
        return None;
    }
    let mut token: isize = 0;
    let ok = unsafe { OpenProcessToken(h, TOKEN_QUERY, &mut token) };
    unsafe {
        CloseHandle(h);
    }
    if ok == 0 || token == 0 {
        return None;
    }
    let sid = token_user_sid(token);
    unsafe {
        CloseHandle(token);
    }
    sid
}

/// 客户端与当前进程是否同一登录用户（N-03：console 模式不再无条件信任）。
pub fn same_user(pid: u32) -> bool {
    match (current_user_sid(), process_user_sid(pid)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        _ => false,
    }
}

/// 安装期记录的安装用户 SID 文件（%ProgramData%\HyPerNet\install.sid）。
fn install_sid_file() -> Option<PathBuf> {
    std::env::var_os("ProgramData")
        .map(|p| PathBuf::from(p).join("HyPerNet").join("install.sid"))
}

/// 读取安装时记录的用户 SID（N-02）。
pub fn install_user_sid() -> Option<String> {
    let path = install_sid_file()?;
    let text = std::fs::read_to_string(path).ok()?;
    let sid = text.trim().to_string();
    if sid.starts_with("S-1-") && sid.len() < 128 {
        Some(sid)
    } else {
        None
    }
}

/// 客户端是否属于安装用户（N-02 配套）。
///
/// 策略模式（HKLM 只固定 Bridge）下，UI 的只读探测也应可用；UI 以安装用户
/// 运行，SID 与 install.sid 一致。安装用户本就是机器所有者，且管道 DACL
/// 也只授予该用户，因此按 SID 放行不会扩大实际攻击面。
pub fn is_install_user(pid: u32) -> bool {
    match (install_user_sid(), process_user_sid(pid)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        _ => false,
    }
}

/// 当前线程令牌下的「下载」已知文件夹（N-01）。
///
/// 必须在 `ImpersonateNamedPipeClient` 之后调用，才能拿到**调用者**的下载目录；
/// 以 LocalSystem 自身身份调用会得到 SYSTEM 的目录，不具备安全意义。
pub fn known_folder_downloads() -> Option<PathBuf> {
    let mut p: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_DOWNLOADS, 0, 0, &mut p) };
    if hr != 0 || p.is_null() {
        return None;
    }
    let s = wide_to_string(p);
    unsafe {
        CoTaskMemFree(p as *mut std::ffi::c_void);
    }
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}
