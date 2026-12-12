//! 生产授信策略：HKLM 注册的 Bridge 路径 + SHA256 固定（借鉴 HypoMux
//! `service_policy_windows.go`）。
//!
//! 开发期授信仍由 [`crate::process::is_trusted_client`] 的同目录规则承担；
//! 生产安装包可通过本模块写入 HKLM 策略，Core 服务启动时读取。策略一旦
//! 存在即**优先于同目录规则**：即使 Bridge 被放到别的目录，也只有路径与
//! 哈希同时匹配注册值的映像受信，杜绝同目录 DLL/EXE 替换提权。
//!
//! 两阶段提交：写策略时先把 `SchemaVersion` 置 0（无效），逐个写值，最后
//! 才置为 1（生效）。安装中断只留下不完整策略，Core 会拒绝而非误信。
//!
//! 只读/无策略环境（开发期、非 Windows）无任何行为变化。

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const POLICY_PATH: &str = "SOFTWARE\\HyperNet\\BridgeTrustPolicy";
const SCHEMA_VERSION: u32 = 1;
const VALUE_SCHEMA: &str = "SchemaVersion";
const VALUE_PATH: &str = "BridgePath";
const VALUE_SHA256: &str = "BridgeSHA256";
/// N-04：额外受信映像（UI 等），JSON 数组 `[[path, sha256], ...]`。
const VALUE_EXTRA: &str = "ExtraEntries";

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: isize,
        sub_key: *const u16,
        options: u32,
        desired: u32,
        result: *mut isize,
    ) -> i32;
    fn RegCreateKeyExW(
        hkey: isize,
        sub_key: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        desired: u32,
        security: *const std::ffi::c_void,
        result: *mut isize,
        disposition: *mut u32,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: *const u32,
        value_type: *mut u32,
        data: *mut u8,
        data_len: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: u32,
        value_type: u32,
        data: *const u8,
        data_len: u32,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
    fn RegDeleteKeyW(hkey: isize, sub_key: *const u16) -> i32;
}

const HKEY_LOCAL_MACHINE: isize = 0x8000_0002;
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const KEY_CREATE_SUB_KEY: u32 = 0x0004;
const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;

fn wide(s: &str) -> Vec<u16> {
    OsString::from(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().to_string()
}

/// HKLM 授信策略快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustPolicy {
    pub schema: u32,
    pub bridge_path: PathBuf,
    pub bridge_sha256: String,
    /// N-04：额外受信映像（UI 等），(路径, SHA256)。
    /// 策略不再只认单个 Bridge，否则安装策略后 UI 的变更 RPC 会被误拒。
    pub extra: Vec<(PathBuf, String)>,
}

/// 读取 HKLM 策略。`Ok(None)` = 未安装（开发期回退同目录规则）；
/// `Err` = 策略存在但无效/不可读（fail-closed，由调用方拒绝变更操作）。
pub fn load() -> anyhow::Result<Option<TrustPolicy>> {
    let key_path = wide(POLICY_PATH);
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
        return Err(anyhow::anyhow!("打开授信策略注册表项失败: Win32 {rc}"));
    }
    let result = read_policy(key);
    unsafe { RegCloseKey(key) };
    result.map(Some)
}

fn read_policy(key: isize) -> anyhow::Result<TrustPolicy> {
    let schema = read_u32(key, VALUE_SCHEMA)?;
    if schema != SCHEMA_VERSION {
        return Err(anyhow::anyhow!("授信策略 schema 无效: {schema}（期望 {SCHEMA_VERSION}）"));
    }
    let path = read_sz(key, VALUE_PATH)?;
    let digest = read_sz(key, VALUE_SHA256)?;
    if path.trim().is_empty() || !valid_sha256_hex(&digest) {
        return Err(anyhow::anyhow!("授信策略路径或 SHA256 值无效"));
    }
    // N-04：额外映像列表可选；解析失败视为无额外项（不阻断 Bridge 校验）。
    let extra = read_sz(key, VALUE_EXTRA)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<(String, String)>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|(p, h)| !p.trim().is_empty() && valid_sha256_hex(h))
        .map(|(p, h)| (PathBuf::from(p), h.to_ascii_lowercase()))
        .collect();
    Ok(TrustPolicy {
        schema,
        bridge_path: PathBuf::from(path),
        bridge_sha256: digest.to_ascii_lowercase(),
        extra,
    })
}

fn read_u32(key: isize, name: &str) -> anyhow::Result<u32> {
    let name = wide(name);
    let mut kind = 0u32;
    let mut value = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            &mut value as *mut u32 as *mut u8,
            &mut len,
        )
    };
    if rc != ERROR_SUCCESS || kind != REG_DWORD {
        return Err(anyhow::anyhow!("读取注册表值 {name:?} 失败: Win32 {rc}"));
    }
    Ok(value)
}

fn read_sz(key: isize, name: &str) -> anyhow::Result<String> {
    let name = wide(name);
    let mut kind = 0u32;
    let mut len = 0u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            std::ptr::null_mut(),
            &mut len,
        )
    };
    if rc != ERROR_SUCCESS || kind != REG_SZ {
        return Err(anyhow::anyhow!("查询注册表值 {name:?} 失败: Win32 {rc}"));
    }
    let mut buf = vec![0u16; len as usize / 2 + 1];
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            buf.as_mut_ptr() as *mut u8,
            &mut len,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow::anyhow!("读取注册表值 {name:?} 失败: Win32 {rc}"));
    }
    Ok(from_wide(&buf))
}

fn write_u32(key: isize, name: &str, value: u32) -> anyhow::Result<()> {
    let name = wide(name);
    let rc = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_DWORD,
            &value as *const u32 as *const u8,
            std::mem::size_of::<u32>() as u32,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow::anyhow!("写注册表值 {name:?} 失败: Win32 {rc}"));
    }
    Ok(())
}

fn write_sz(key: isize, name: &str, value: &str) -> anyhow::Result<()> {
    let name = wide(name);
    let data = wide(value);
    let rc = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr() as *const u8,
            (data.len() * 2) as u32,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow::anyhow!("写注册表值 {name:?} 失败: Win32 {rc}"));
    }
    Ok(())
}

/// 计算文件 SHA256（小写十六进制，64 字符）。
pub fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let bytes = std::fs::read(path)
        .map_err(|e| anyhow::anyhow!("读取 {} 失败: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    // sha2 0.11 返回 hybrid-array，需先转切片再逐字节格式化。
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 两阶段提交安装策略。`bridge` 必须存在；哈希从文件实时计算。
///
/// 阶段 1：`SchemaVersion=0`（使旧策略立即失效）；阶段 2：写路径与哈希，
/// 最后 `SchemaVersion=1` 提交。任一步失败都留下无效策略，Core 拒绝。
pub fn install(bridge: &Path) -> anyhow::Result<TrustPolicy> {
    let bridge = bridge
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("Bridge 路径无效: {e}"))?;
    let digest = sha256_file(&bridge)?;
    if !valid_sha256_hex(&digest) {
        return Err(anyhow::anyhow!("SHA256 计算结果异常"));
    }

    let key_path = wide(POLICY_PATH);
    let mut key: isize = 0;
    let mut disposition = 0u32;
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            key_path.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_QUERY_VALUE,
            std::ptr::null(),
            &mut key,
            &mut disposition,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow::anyhow!(
            "创建授信策略注册表项失败: Win32 {rc}（需管理员权限）"
        ));
    }
    // 阶段 1：失效。
    if let Err(e) = write_u32(key, VALUE_SCHEMA, 0) {
        unsafe { RegCloseKey(key) };
        return Err(e);
    }
    // N-04：自动把 Bridge 同目录的 UI 纳入白名单（存在且可哈希时）。
    // 否则安装策略后 UI 的变更 RPC 会被误拒，只能靠"安装用户"身份绕过，
    // 那会让安装用户下的任意进程都能执行变更，策略的哈希绑定形同虚设。
    let mut extra: Vec<(PathBuf, String)> = Vec::new();
    if let Some(dir) = bridge.parent() {
        let ui = dir.join("hypernet-app.exe");
        if let Ok(c) = ui.canonicalize() {
            if let Ok(h) = sha256_file(&c) {
                if valid_sha256_hex(&h) {
                    extra.push((c, h.to_ascii_lowercase()));
                }
            }
        }
    }
    let extra_json = serde_json::to_string(
        &extra
            .iter()
            .map(|(p, h)| (p.to_string_lossy().to_string(), h.clone()))
            .collect::<Vec<_>>(),
    )?;
    // 阶段 2：写值并提交。
    let result = (|| -> anyhow::Result<()> {
        write_sz(key, VALUE_PATH, &bridge.to_string_lossy())?;
        write_sz(key, VALUE_SHA256, &digest)?;
        write_sz(key, VALUE_EXTRA, &extra_json)?;
        write_u32(key, VALUE_SCHEMA, SCHEMA_VERSION)?;
        Ok(())
    })();
    unsafe { RegCloseKey(key) };
    result?;

    // 顺带登记 Core 自身身份（客户端侧校验服务端用，防 Potato 提权）。
    // 与 BridgeTrustPolicy 独立成键：客户端读 CoreIdentity 严格校验服务端。
    // 此步失败不回滚 Bridge 策略（兼容无管理员/开发安装），仅告警。
    if let Err(e) = install_core_identity() {
        crate::logging::warn(format!(
            "Core 身份登记失败，客户端将回退同目录校验（生产环境建议重跑 --install-policy）: {e}"
        ));
    }

    Ok(TrustPolicy {
        schema: SCHEMA_VERSION,
        bridge_path: bridge,
        bridge_sha256: digest,
        extra,
    })
}

/// 登记 Core 自身路径 + SHA256 到 HKLM `SOFTWARE\HyperNet\CoreIdentity`。
///
/// 客户端（Bridge/UI/CLI）连接管道后读此策略校验服务端映像；两阶段提交，
/// 与 BridgeTrustPolicy 相同语义：先 SchemaVersion=0 失效，写完再置 1。
pub fn install_core_identity() -> anyhow::Result<()> {
    const CORE_POLICY_PATH: &str = "SOFTWARE\\HyperNet\\CoreIdentity";
    let core = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("无法取得 Core 路径: {e}"))?
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("Core 路径无效: {e}"))?;
    let digest = sha256_file(&core)?;
    if !valid_sha256_hex(&digest) {
        return Err(anyhow::anyhow!("Core SHA256 计算异常"));
    }

    let key_path = wide(CORE_POLICY_PATH);
    let mut key: isize = 0;
    let mut disposition = 0u32;
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            key_path.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_QUERY_VALUE,
            std::ptr::null(),
            &mut key,
            &mut disposition,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow::anyhow!("创建 CoreIdentity 注册表项失败: Win32 {rc}（需管理员）"));
    }
    // 阶段 1：失效旧策略。
    if let Err(e) = write_u32(key, VALUE_SCHEMA, 0) {
        unsafe { RegCloseKey(key) };
        return Err(e);
    }
    // 阶段 2：写路径与哈希，最后提交。
    let result = (|| -> anyhow::Result<()> {
        write_sz(key, "CorePath", &core.to_string_lossy())?;
        write_sz(key, "CoreSHA256", &digest)?;
        write_u32(key, VALUE_SCHEMA, SCHEMA_VERSION)?;
        Ok(())
    })();
    unsafe { RegCloseKey(key) };
    result
}

/// 删除策略，回退到开发期同目录规则。
pub fn uninstall() -> anyhow::Result<()> {
    let key_path = wide(POLICY_PATH);
    let rc = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, key_path.as_ptr()) };
    if rc == ERROR_FILE_NOT_FOUND || rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(anyhow::anyhow!("删除授信策略失败: Win32 {rc}（需管理员权限）"))
    }
}

/// 校验客户端映像是否符合策略。返回 `Some(reason)` 表示拒绝原因。
///
/// fail-closed：策略存在但不可读、路径不匹配或哈希不符，一律拒绝。
pub fn verify(image: &str, policy: &TrustPolicy) -> Option<String> {
    let Ok(candidate) = Path::new(image).canonicalize() else {
        return Some("客户端映像路径不存在".into());
    };
    // N-04：按多映像白名单校验（Bridge + UI 等），不再只认单个 Bridge。
    let mut entries: Vec<(&Path, &str)> = vec![(
        policy.bridge_path.as_path(),
        policy.bridge_sha256.as_str(),
    )];
    for (p, h) in &policy.extra {
        entries.push((p.as_path(), h.as_str()));
    }
    for (pinned, expected) in entries {
        let Ok(pinned) = pinned.canonicalize() else {
            continue;
        };
        if !candidate.eq_ignore_ascii_case_path(&pinned) {
            continue;
        }
        return match sha256_file(&candidate) {
            Ok(digest) if digest.eq_ignore_ascii_case(expected) => None,
            Ok(_) => Some("客户端映像 SHA256 与策略不符（二进制被替换）".into()),
            Err(e) => Some(format!("无法校验客户端 SHA256: {e}")),
        };
    }
    Some(format!(
        "客户端映像不在策略白名单: {}",
        candidate.display()
    ))
}

/// Windows 路径大小写不敏感比较（UTF-8 层近似，避免依赖 windows crate 类型）。
trait EqIgnoreCasePath {
    fn eq_ignore_ascii_case_path(&self, other: &Path) -> bool;
}

impl EqIgnoreCasePath for Path {
    fn eq_ignore_ascii_case_path(&self, other: &Path) -> bool {
        self.to_string_lossy()
            .eq_ignore_ascii_case(&other.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_file_matches_known_digest() {
        // "abc" 的 SHA256 已知值。
        let dir = std::env::temp_dir().join(format!("hypernet-sha-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let file = dir.join("abc.bin");
        std::fs::write(&file, b"abc").expect("write");
        assert_eq!(
            sha256_file(&file).expect("hash"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_rejects_path_and_digest_mismatch() {
        let dir = std::env::temp_dir().join(format!("hypernet-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let bridge = dir.join("hypernet-bridge.exe");
        std::fs::write(&bridge, b"trusted").expect("write");
        let digest = sha256_file(&bridge).expect("hash");
        let policy = TrustPolicy {
            schema: 1,
            bridge_path: bridge.clone(),
            bridge_sha256: digest.clone(),
            extra: Vec::new(),
        };
        assert_eq!(verify(bridge.to_str().unwrap(), &policy), None);

        let tampered = policy.clone();
        let mut bad = tampered;
        bad.bridge_sha256 = "0".repeat(64);
        assert!(verify(bridge.to_str().unwrap(), &bad).is_some());

        let other = dir.join("other.exe");
        std::fs::write(&other, b"trusted").expect("write");
        assert!(verify(other.to_str().unwrap(), &policy).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_sha256_hex_checks_length_and_chars() {
        assert!(valid_sha256_hex(&"a".repeat(64)));
        assert!(!valid_sha256_hex(&"a".repeat(63)));
        assert!(!valid_sha256_hex(&"g".repeat(64)));
    }
}
