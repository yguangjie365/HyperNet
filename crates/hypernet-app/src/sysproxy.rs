//! Windows 系统代理（WinINET）设置与恢复（E1 入口）。
//!
//! 只修改当前用户的 HKCU Internet Settings，不创建 TUN、不改路由。
//! 开启前把原值备份到 `%LOCALAPPDATA%\HyperNet\sysproxy-backup.json`，
//! 关闭、应用退出或上次异常残留时还原。
//!
//! 同时代理 HTTP 与 HTTPS：`ProxyServer=http=...;https=...`。
//! HTTP 由代理的正向转发处理，HTTPS 由 CONNECT 处理。

use std::ffi::c_void;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
const KEY_READ: u32 = 0x20019;
const KEY_WRITE: u32 = 0x20006;
const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;
const ERROR_FILE_NOT_FOUND: i32 = 2;

const INTERNET_OPTION_REFRESH: u32 = 37;
const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;

const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

/// 本地/内网目标不走代理，避免环回与内网访问异常。
const BYPASS: &str = "<local>;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;\
172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;\
172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;*.local";

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: isize,
        sub_key: *const u16,
        options: u32,
        sam: u32,
        out: *mut isize,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
    fn RegQueryValueExW(
        hkey: isize,
        name: *const u16,
        reserved: *mut u32,
        ty: *mut u32,
        data: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: isize,
        name: *const u16,
        reserved: u32,
        ty: u32,
        data: *const u8,
        len: u32,
    ) -> i32;
    fn RegDeleteValueW(hkey: isize, name: *const u16) -> i32;
}

#[link(name = "wininet")]
extern "system" {
    fn InternetSetOptionW(handle: isize, option: u32, buffer: *mut c_void, len: u32) -> i32;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub enabled: bool,
    pub server: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Backup {
    enable: Option<u32>,
    server: Option<String>,
    over: Option<String>,
    /// 本次启用实际写入的代理端口。修复 T-01：关闭时必须按**实际端口**
    /// 判归属，不能回退到 EngineConfig 的默认端口（用户可在 UI 改端口，
    /// 而配置没有写回接口）。旧备份缺该字段时 serde 默认 None，走兼容分支。
    #[serde(default)]
    port: Option<u16>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn backup_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("HyperNet")
        .join("sysproxy-backup.json")
}

fn open_key(access: u32) -> Result<isize, String> {
    let sub = wide(SUBKEY);
    let mut h: isize = 0;
    let ret = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, access, &mut h) };
    if ret != 0 {
        return Err(format!("RegOpenKeyExW 失败: {ret}"));
    }
    Ok(h)
}

fn read_raw(h: isize, name: &str) -> Option<(u32, Vec<u8>)> {
    let name = wide(name);
    let mut ty = 0u32;
    let mut len = 0u32;
    let ret = unsafe {
        RegQueryValueExW(
            h,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            std::ptr::null_mut(),
            &mut len,
        )
    };
    if ret != 0 || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let ret = unsafe {
        RegQueryValueExW(
            h,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if ret != 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some((ty, buf))
}

fn read_dword(h: isize, name: &str) -> Option<u32> {
    let (ty, buf) = read_raw(h, name)?;
    if ty == REG_DWORD && buf.len() >= 4 {
        Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
    } else {
        None
    }
}

fn read_sz(h: isize, name: &str) -> Option<String> {
    let (ty, buf) = read_raw(h, name)?;
    if ty != REG_SZ {
        return None;
    }
    let mut units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    Some(String::from_utf16_lossy(&units))
}

fn set_dword(h: isize, name: &str, value: u32) -> Result<(), String> {
    let name = wide(name);
    let ret = unsafe {
        RegSetValueExW(
            h,
            name.as_ptr(),
            0,
            REG_DWORD,
            &value as *const u32 as *const u8,
            4,
        )
    };
    if ret != 0 {
        Err(format!("写入 {name:?} 失败: {ret}"))
    } else {
        Ok(())
    }
}

fn set_sz(h: isize, name: &str, value: &str) -> Result<(), String> {
    let name_w = wide(name);
    let data = wide(value);
    let ret = unsafe {
        RegSetValueExW(
            h,
            name_w.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr() as *const u8,
            (data.len() * 2) as u32,
        )
    };
    if ret != 0 {
        Err(format!("写入 {name} 失败: {ret}"))
    } else {
        Ok(())
    }
}

fn delete_value(h: isize, name: &str) -> Result<(), String> {
    let name = wide(name);
    let ret = unsafe { RegDeleteValueW(h, name.as_ptr()) };
    if ret == 0 || ret == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("删除值失败: {ret}"))
    }
}

fn notify() {
    unsafe {
        InternetSetOptionW(0, INTERNET_OPTION_SETTINGS_CHANGED, std::ptr::null_mut(), 0);
        InternetSetOptionW(0, INTERNET_OPTION_REFRESH, std::ptr::null_mut(), 0);
    }
}

fn write_backup(backup: &Backup) -> Result<(), String> {
    let path = backup_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建备份目录失败: {e}"))?;
    }
    let json = serde_json::to_string_pretty(backup).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("写备份文件失败: {e}"))
}

fn read_backup() -> Option<Backup> {
    let data = std::fs::read_to_string(backup_path()).ok()?;
    serde_json::from_str(&data).ok()
}

/// 启用系统代理（仅 HTTPS），并备份原设置。
pub fn enable(port: u16) -> Result<(), String> {
    if backup_path().exists() {
        // 已启用（或上次异常残留）：更新代理地址即可，不覆盖原备份中的
        // 原始系统设置；但必须把本次实际端口写进备份，供关闭路径判归属。
        let mut backup = read_backup().ok_or_else(|| {
            "系统代理备份文件已损坏，拒绝覆盖以避免无法还原原设置".to_string()
        })?;
        backup.port = Some(port);
        write_backup(&backup)?;
        let h = open_key(KEY_READ | KEY_WRITE)?;
        let result = set_sz(
            h,
            "ProxyServer",
            &format!("http=127.0.0.1:{port};https=127.0.0.1:{port}"),
        )
        // v4.82（R4-08）：旧备份分支漏写 ProxyOverride，历史版本或崩溃残留
        // 会让 bypass 列表缺失/过期（本机流量被送进代理）。与首次启用对齐。
        .and_then(|_| set_sz(h, "ProxyOverride", BYPASS))
        .and_then(|_| set_dword(h, "ProxyEnable", 1));
        unsafe {
            RegCloseKey(h);
        }
        result?;
        notify();
        return Ok(());
    }

    let h = open_key(KEY_READ | KEY_WRITE)?;
    let backup = Backup {
        enable: read_dword(h, "ProxyEnable"),
        server: read_sz(h, "ProxyServer"),
        over: read_sz(h, "ProxyOverride"),
        port: Some(port),
    };
    let result = write_backup(&backup)
        .and_then(|_| {
            set_sz(
                h,
                "ProxyServer",
                &format!("http=127.0.0.1:{port};https=127.0.0.1:{port}"),
            )
        })
        .and_then(|_| set_sz(h, "ProxyOverride", BYPASS))
        .and_then(|_| set_dword(h, "ProxyEnable", 1));
    unsafe {
        RegCloseKey(h);
    }
    result?;
    notify();
    Ok(())
}

/// ProxyServer 是否指向指定端口的本机代理。
/// 判断系统代理是否指向本应用的实际端口。
///
/// HN-NEW-06：不能做子串匹配——端口 8080 会命中 `127.0.0.1:80801`，
/// 导致关闭时误以为代理仍属于自己，用备份覆盖其他软件刚设置的值。
/// 这里拆 `;` 分项、剥 `scheme=` 前缀，取末段端口做整数比对。
fn server_uses_port(server: Option<&str>, port: u16) -> bool {
    let Some(server) = server else {
        return false;
    };
    server.split(';').any(|entry| {
        // 形如 `http=127.0.0.1:8080` 或裸 `127.0.0.1:8080`
        let value = entry.rsplit('=').next().unwrap_or(entry).trim();
        // 只认本机回环
        let Some((host, port_str)) = value.rsplit_once(':') else {
            return false;
        };
        let host = host.trim().trim_start_matches('[').trim_end_matches(']');
        if host != "127.0.0.1" && host != "localhost" {
            return false;
        }
        port_str.trim().parse::<u16>().map(|p| p == port).unwrap_or(false)
    })
}

/// 还原系统代理：有备份则恢复原值，否则关闭 ProxyEnable。
pub fn disable() -> Result<(), String> {
    // N-28/T-01：只有当前系统代理仍指向**本应用实际启用的端口**时才还原。
    // 端口来自备份文件（enable 时写入），不能用 EngineConfig 默认值——
    // UI 允许改端口，而配置文件没有写回接口，二者会永久不一致。
    // 归属不符时保留备份（不再提前删除），避免用户改回后无法还原。
    let backup = read_backup();
    let config_port = hypernet_config::EngineConfig::load().proxy_port;
    if let Ok(st) = status() {
        let actual_port = backup.as_ref().and_then(|b| b.port).unwrap_or(config_port);
        // v4.82（R4-08）：旧版备份没记端口，但不能因此把「任何指向
        // 127.0.0.1:任意端口」的代理都认成自己（会误关其他工具的本地代理）。
        // 退而只认与配置端口一致者。
        let legacy_backup = backup.as_ref().map(|b| b.port.is_none()).unwrap_or(false)
            && server_uses_port(st.server.as_deref(), config_port);
        let ours = server_uses_port(st.server.as_deref(), actual_port) || legacy_backup;
        if !st.enabled || !ours {
            eprintln!(
                "[sysproxy] 当前代理非本应用设置（实际端口 {actual_port}），保留备份且不动用户配置"
            );
            return Ok(());
        }
    }

    let Some(backup) = backup else {
        let h = open_key(KEY_READ | KEY_WRITE)?;
        let result = set_dword(h, "ProxyEnable", 0);
        unsafe {
            RegCloseKey(h);
        }
        result?;
        notify();
        return Ok(());
    };

    let h = open_key(KEY_READ | KEY_WRITE)?;
    let mut result = match backup.enable {
        Some(v) => set_dword(h, "ProxyEnable", v),
        None => delete_value(h, "ProxyEnable"),
    };
    if result.is_ok() {
        result = match backup.server.as_deref() {
            Some(v) => set_sz(h, "ProxyServer", v),
            None => delete_value(h, "ProxyServer"),
        };
    }
    if result.is_ok() {
        result = match backup.over.as_deref() {
            Some(v) => set_sz(h, "ProxyOverride", v),
            None => delete_value(h, "ProxyOverride"),
        };
    }
    unsafe {
        RegCloseKey(h);
    }
    result?;
    let _ = std::fs::remove_file(backup_path());
    notify();
    Ok(())
}

/// 查询当前系统代理状态。
pub fn status() -> Result<Status, String> {
    let h = open_key(KEY_READ)?;
    let enabled = read_dword(h, "ProxyEnable").unwrap_or(0) == 1;
    let server = read_sz(h, "ProxyServer");
    unsafe {
        RegCloseKey(h);
    }
    Ok(Status { enabled, server })
}

/// 应用启动时调用：上次异常退出可能残留系统代理，先还原再继续。
pub fn restore_on_startup() {
    if backup_path().exists() {
        match disable() {
            Ok(()) => eprintln!("[sysproxy] 已还原上次残留的系统代理设置"),
            Err(e) => eprintln!("[sysproxy] 还原残留系统代理失败: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 显式设置 HYPERNET_TEST_SYSPROXY=1 才执行：会短暂修改当前用户代理。
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = disable();
        }
    }

    #[test]
    fn enable_disable_roundtrip() {
        if std::env::var("HYPERNET_TEST_SYSPROXY").is_err() {
            return;
        }
        let _guard = Restore;
        let before = status().unwrap();
        enable(18080).unwrap();
        let on = status().unwrap();
        assert!(on.enabled, "enable 后 ProxyEnable 应为 1");
        assert!(
            on.server.as_deref().unwrap_or("").contains("18080"),
            "ProxyServer 应指向测试端口"
        );
        disable().unwrap();
        let off = status().unwrap();
        assert_eq!(off.enabled, before.enabled, "应恢复原 ProxyEnable");
        assert_eq!(off.server, before.server, "应恢复原 ProxyServer");
    }

    #[test]
    fn ownership_checks_actual_port_not_config_default() {
        let server = Some("http=127.0.0.1:8888;https=127.0.0.1:8888".to_string());
        assert!(server_uses_port(server.as_deref(), 8888));
        // 配置默认 8080 时不能误判为「不是本应用」而留下残留代理。
        assert!(!server_uses_port(server.as_deref(), 8080));
    }

    /// HN-NEW-06：端口前缀碰撞不得误判归属。
    #[test]
    fn ownership_rejects_port_prefix_collision() {
        let s = |v: &str| Some(v.to_string());
        // 80801 / 80800 都不能被当成 8080
        assert!(!server_uses_port(s("127.0.0.1:80801").as_deref(), 8080));
        assert!(!server_uses_port(s("127.0.0.1:80800").as_deref(), 8080));
        assert!(!server_uses_port(s("127.0.0.1:808").as_deref(), 8080));
        // 精确匹配仍成立（裸值、多协议、localhost、方括号 IPv6 形式）
        assert!(server_uses_port(s("127.0.0.1:8080").as_deref(), 8080));
        assert!(server_uses_port(
            s("http=127.0.0.1:8080;https=127.0.0.1:8080;socks=127.0.0.1:8080").as_deref(),
            8080
        ));
        assert!(server_uses_port(s("localhost:8888").as_deref(), 8888));
        // 非本机地址不属于本应用
        assert!(!server_uses_port(s("10.0.0.5:8080").as_deref(), 8080));
        // 非法端口不 panic
        assert!(!server_uses_port(s("127.0.0.1:abc").as_deref(), 8080));
        assert!(!server_uses_port(None, 8080));
    }

    #[test]
    fn backup_deserializes_without_port_for_compatibility() {
        let b: Backup =
            serde_json::from_str(r#"{"enable":0,"server":null,"over":null}"#).unwrap();
        assert_eq!(b.port, None);
    }
}
