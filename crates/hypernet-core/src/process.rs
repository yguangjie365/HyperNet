//! 客户端进程身份查询：审计 + 变更操作授权。

use std::path::{Path, PathBuf};

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ELEVATION_CLASS: u32 = 20;

/// `TOKEN_ELEVATION`：仅一个 DWORD，表示令牌是否已提权。
#[repr(C)]
struct TokenElevation {
    token_is_elevated: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn QueryFullProcessImageNameW(h: isize, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
    fn CloseHandle(h: isize) -> i32;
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
