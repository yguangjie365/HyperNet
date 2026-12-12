//! 客户端侧命名管道服务端身份认证（防 Potato 类本地提权）。
//!
//! 背景：命名管道按名称连接，客户端无法保证连到的就是目标进程。若攻击者
//! 抢占管道名并建立服务端，特权客户端连上后会向它发送 hello/auth/令牌，
//! 恶意服务端读到消息即可 `ImpersonateNamedPipeClient` 窃取客户端令牌
//! （Potato 类提权，详见 `Doc/详细设计.md` §v0.4）。
//!
//! 防护：**连接后、发送任何字节之前**，用 `GetNamedPipeServerProcessId`
//! 取服务端 PID，再用 `QueryFullProcessImageNameW` 取映像路径，校验是否为
//! 受信任的 Core：
//! - 生产：HKLM `SOFTWARE\HyperNet\CoreIdentity` 登记 CorePath + CoreSHA256，
//!   路径与哈希必须同时匹配；策略存在但无效 → fail-closed（拒绝连接）；
//! - 开发期（策略缺失）：服务端映像须与本进程同目录的 `hypernet-core.exe`
//!   一致（构建产物布局）。
//!
//! 本 crate 只做身份核验，不读/写管道数据，调用方负责在认证失败时立即断开。

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};

/// 服务端身份核验结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    pub pid: u32,
    pub image_path: String,
}

// Kernel32 FFI（手写，延续 hypernet-core::ipc::pipe 的做法避免 windows-rs 版本漂移）。
#[link(name = "advapi32")]
extern "system" {
    fn OpenSCManagerW(machine: *const u16, database: *const u16, access: u32) -> isize;
    fn OpenServiceW(scm: isize, name: *const u16, access: u32) -> isize;
    fn QueryServiceStatusEx(
        service: isize,
        level: u32,
        buffer: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn CloseServiceHandle(handle: isize) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ServiceStatusProcess {
    service_type: u32,
    current_state: u32,
    controls: u32,
    win32_exit: u32,
    service_exit: u32,
    check_point: u32,
    wait_hint: u32,
    process_id: u32,
    tag: u32,
}

const SC_MANAGER_CONNECT: u32 = 0x0001;
const SERVICE_QUERY_STATUS: u32 = 0x0004;
const SC_STATUS_PROCESS_INFO: u32 = 0;
const SERVICE_RUNNING: u32 = 4;

#[link(name = "kernel32")]
extern "system" {
    fn GetNamedPipeServerProcessId(pipe: RawHandle, pid: *mut u32) -> i32;
    fn OpenProcess(desired_access: u32, inherit: i32, pid: u32) -> RawHandle;
    fn CloseHandle(h: RawHandle) -> i32;
    fn QueryFullProcessImageNameW(
        h: RawHandle,
        flags: u32,
        name: *mut u16,
        size: *mut u32,
    ) -> i32;
}

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const NULL_HANDLE: RawHandle = std::ptr::null_mut();
const REG_POLICY_PATH: &str = "SOFTWARE\\HyperNet\\CoreIdentity";

/// 校验一个已打开的管道句柄所连接的服务端身份。
///
/// 调用时机：打开管道之后、发送任何数据之前。本函数**不读管道**，
/// 因此恶意服务端无法通过"先读到消息"满足模拟前提。
pub fn verify_pipe_server(handle: RawHandle) -> Result<ServerIdentity> {
    let mut pid = 0u32;
    if unsafe { GetNamedPipeServerProcessId(handle, &mut pid) } == 0 {
        bail!("GetNamedPipeServerProcessId 失败（管道未连接？）");
    }
    if pid == 0 {
        bail!("管道服务端 PID 为 0，拒绝连接");
    }
    // 服务模式下 Core 以 SYSTEM 运行：非管理员 UI 无法读其映像路径
    //（OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION) 被进程 DACL 拒绝）。
    // 回退：核对管道对端 PID 是否就是 HyperNetCore 服务进程——PID 唯一占用，
    // 这是比路径更精确的"对端就是 Core 服务"证明，且服务状态普通用户可读。
    match process_image_path(pid) {
        Some(image) => {
            verify_server_image(&image)?;
            Ok(ServerIdentity { pid, image_path: image })
        }
        None => {
            let core_pid = core_service_pid()
                .ok_or_else(|| anyhow!("无法取得服务端 PID={pid} 映像路径，且无法核对 Core 服务 PID"))?;
            if core_pid != pid {
                bail!("管道服务端 PID={pid} 与 Core 服务 PID={core_pid} 不符，拒绝连接");
            }
            Ok(ServerIdentity { pid, image_path: "<SYSTEM 服务进程，路径不可见>".into() })
        }
    }
}

/// 便捷封装：从 `std::fs::File` 校验（Bridge/UI 用它打开命名管道）。
pub fn verify_pipe_server_file(file: &std::fs::File) -> Result<ServerIdentity> {
    verify_pipe_server(file.as_raw_handle())
}

/// 查询 HyperNetCore 服务的进程 PID。
///
/// 用最小权限：SC_MANAGER_CONNECT + SERVICE_QUERY_STATUS，普通安装用户可读。
/// 不读服务二进制路径，避免受 C:\Program Files ACL 影响；PID 唯一占用即可
/// 作为"管道对端就是 Core 服务"的强证明。
fn core_service_pid() -> Option<u32> {
    let name: Vec<u16> = "HyperNetCore".encode_utf16().chain(std::iter::once(0)).collect();
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm == 0 {
        return None;
    }
    let service = unsafe { OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS) };
    unsafe { CloseServiceHandle(scm) };
    if service == 0 {
        return None;
    }
    let mut status = ServiceStatusProcess::default();
    let mut needed = 0u32;
    let ok = unsafe {
        QueryServiceStatusEx(
            service,
            SC_STATUS_PROCESS_INFO,
            &mut status as *mut _ as *mut c_void,
            std::mem::size_of_val(&status) as u32,
            &mut needed,
        )
    };
    unsafe { CloseServiceHandle(service) };
    if ok == 0
        || status.current_state != SERVICE_RUNNING
        || status.process_id == 0
    {
        return None;
    }
    Some(status.process_id)
}

fn process_image_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h == NULL_HANDLE || h == (-1isize as RawHandle) {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size) };
    unsafe { CloseHandle(h) };
    if ok == 0 || size == 0 || size as usize > buf.len() {
        return None;
    }
    Some(OsString::from_wide(&buf[..size as usize]).to_string_lossy().into_owned())
}

/// 校验服务端映像：优先 HKLM 策略（存在即 fail-closed），否则同目录回退。
pub fn verify_server_image(image: &str) -> Result<()> {
    match crate::policy::read_core_identity()? {
        Some(policy) => crate::policy::verify_server(image, &policy),
        None => {
            // 开发期：服务端须为本进程同目录的 hypernet-core.exe。
            let self_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
                .ok_or_else(|| anyhow!("无法取得本进程目录"))?;
            let expected = self_dir.join("hypernet-core.exe").canonicalize()
                .map_err(|e| anyhow!("定位受信 Core 失败: {e}"))?;
            let candidate = Path::new(image).canonicalize()?;
            if !path_eq_ignore_case(&candidate, &expected) {
                bail!(
                    "管道服务端不是受信 Core: {}（开发期期望与本进程同目录的 {}；生产环境请以管理员运行 hypernet-core.exe --install-policy <bridge.exe> 登记 CoreIdentity 策略）",
                    candidate.display(),
                    expected.display()
                );
            }
            Ok(())
        }
    }
}


/// Windows 路径大小写不敏感比较。
pub fn path_eq_ignore_case(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// 计算文件 SHA256（策略校验用）。
pub fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).context("打开映像文件失败")?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// 策略读写（HKLM，需管理员安装期写入）。
pub mod policy {
    use super::*;

    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            sub_key: *const u16,
            options: u32,
            desired: u32,
            result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            value_name: *const u16,
            reserved: *const u32,
            value_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        OsString::from(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Core 身份策略快照。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CoreIdentity {
        pub path: PathBuf,
        pub sha256: String,
    }

    /// 读取 HKLM CoreIdentity。Ok(None)=未安装（开发期回退）；
    /// Err=策略存在但无效（fail-closed）。
    pub fn read_core_identity() -> Result<Option<CoreIdentity>> {
        let key_path = wide(REG_POLICY_PATH);
        let mut key: isize = 0;
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                key_path.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut key,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != ERROR_SUCCESS {
            bail!("打开 CoreIdentity 策略失败: Win32 {rc}");
        }
        let result = read_values(key);
        unsafe { RegCloseKey(key) };
        result.map(Some)
    }

    fn read_values(key: isize) -> Result<CoreIdentity> {
        let path = read_sz(key, "CorePath")?;
        let sha = read_sz(key, "CoreSHA256")?;
        if path.trim().is_empty() || !is_sha256_hex(&sha) {
            bail!("CoreIdentity 策略路径或 SHA256 值无效");
        }
        Ok(CoreIdentity { path: PathBuf::from(path), sha256: sha })
    }

    fn read_sz(key: isize, name: &str) -> Result<String> {
        let n = wide(name);
        let mut len = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                n.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            bail!("读取 CoreIdentity.{name} 失败: Win32 {rc}");
        }
        let mut buf = vec![0u16; (len as usize / 2) + 2];
        let mut typ = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                n.as_ptr(),
                std::ptr::null(),
                &mut typ,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS || typ != REG_SZ {
            bail!("CoreIdentity.{name} 类型或读取失败");
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(OsString::from_wide(&buf[..end]).to_string_lossy().into_owned())
    }

    pub fn is_sha256_hex(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// 生产校验：路径 canonicalize 后比对，SHA256 同时匹配。
    pub fn verify_server(image: &str, policy: &CoreIdentity) -> Result<()> {
        let candidate = Path::new(image).canonicalize()?;
        let pinned = policy.path.canonicalize()?;
        if !super::path_eq_ignore_case(&candidate, &pinned) {
            bail!("管道服务端路径与 CoreIdentity 策略不符");
        }
        let digest = super::sha256_file(&candidate)?;
        if !digest.eq_ignore_ascii_case(&policy.sha256) {
            bail!("管道服务端 SHA256 与 CoreIdentity 策略不符（二进制被替换）");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn core_service_pid_readable_by_regular_user() {
        // 服务模式下 Core 以 SYSTEM 运行，非管理员 UI 读不到其映像路径，
        // 但必须能通过最小权限服务查询拿到 PID（认证回退路径依赖此）。
        // 未安装服务的开发机上返回 None 也是合法结果。
        if let Some(pid) = core_service_pid() {
            assert!(pid > 0, "服务 PID 必须有效");
        }
    }

    #[test]
    fn sha256_hex_check_rejects_bad_input() {
        assert!(policy::is_sha256_hex("a".repeat(64).as_str()));
        assert!(!policy::is_sha256_hex("abc"));
        assert!(!policy::is_sha256_hex(&"g".repeat(64)));
    }

    #[test]
    fn policy_verify_accepts_matching_path_and_hash() {
        // 用一个真实文件构造策略，校验同路径+同哈希应通过。
        let tmp = std::env::temp_dir().join(format!("hn-auth-ok-{}.bin", std::process::id()));
        std::fs::write(&tmp, b"hypernet core binary").unwrap();
        let digest = sha256_file(&tmp).unwrap();
        let p = policy::CoreIdentity { path: tmp.clone(), sha256: digest };
        assert!(policy::verify_server(tmp.to_str().unwrap(), &p).is_ok());
        std::fs::remove_file(&tmp).unwrap();
    }

    #[test]
    fn policy_verify_rejects_wrong_hash_and_wrong_path() {
        // 哈希不符 → 拒绝（二进制被替换场景）。
        let tmp = std::env::temp_dir().join(format!("hn-auth-bad-{}.bin", std::process::id()));
        std::fs::write(&tmp, b"real core").unwrap();
        let p = policy::CoreIdentity { path: tmp.clone(), sha256: "0".repeat(64) };
        assert!(policy::verify_server(tmp.to_str().unwrap(), &p).is_err());

        // 路径不符 → 拒绝（伪造进程场景）。
        let other = std::env::temp_dir().join(format!("hn-auth-other-{}.bin", std::process::id()));
        std::fs::write(&other, b"real core").unwrap();
        let p2 = policy::CoreIdentity {
            path: other.clone(),
            sha256: sha256_file(&tmp).unwrap(),
        };
        assert!(policy::verify_server(tmp.to_str().unwrap(), &p2).is_err());
        std::fs::remove_file(&tmp).unwrap();
        std::fs::remove_file(&other).unwrap();
    }

    #[test]
    fn path_case_insensitive_compare() {
        // Windows 路径大小写不敏感。
        assert!(path_eq_ignore_case(Path::new("C:\\Program Files\\HyperNet\\core.exe"),
            Path::new("c:\\program files\\hypernet\\CORE.EXE")));
        assert!(!path_eq_ignore_case(Path::new("C:\\A\\core.exe"), Path::new("C:\\B\\core.exe")));
    }

    #[test]
    fn sha256_file_matches_known_digest() {
        // 空输入的 SHA256 是固定值。
        let h = Sha256::new();
        let expected = h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>();
        let tmp = std::env::temp_dir().join(format!("hn-auth-test-{}.bin", std::process::id()));
        std::fs::write(&tmp, b"").unwrap();
        assert_eq!(sha256_file(&tmp).unwrap(), expected);
        std::fs::remove_file(&tmp).unwrap();
    }
}
