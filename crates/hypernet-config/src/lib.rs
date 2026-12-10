//! HyPerNet 引擎配置：文件 + 环境变量覆盖。
//!
//! 配置优先级（从低到高）：
//! 1. 内置默认值
//! 2. `%ProgramData%\HyPerNet\config.json`（服务配置，存在时优先）
//!    或 `%LOCALAPPDATA%\HyPerNet\config.json`（用户配置）
//! 3. 环境变量：`HYPERNET_TUN_NAME` / `HYPERNET_TUN_IP` /
//!    `HYPERNET_PROXY_PORT` / `HYPERNET_IF_INDEXES`
//!
//! 文件可用部分字段（`#[serde(default)]`），缺省字段回落默认值。

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// 最近一次配置加载错误（N-26）。
///
/// 服务模式下 stderr 通常不可见，仅 `eprintln!` 会让配置损坏静默回落默认值。
/// 这里留存错误，供 Core 启动时写入正式日志。
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// 取走最近一次配置加载错误。
pub fn take_last_error() -> Option<String> {
    LAST_ERROR.lock().ok().and_then(|mut g| g.take())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    /// Wintun 适配器名（tun2socks 创建）。
    pub tun_name: String,
    /// TUN 的 IPv4（配 /24）。
    pub tun_ip: String,
    /// 内置代理监听端口。
    pub proxy_port: u16,
    /// 出口池 IfIndex；空表示自动枚举候选物理网卡。
    pub if_indices: Vec<u32>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            tun_name: "HyPerNet".into(),
            tun_ip: "10.99.0.1".into(),
            proxy_port: 8080,
            if_indices: Vec::new(),
        }
    }
}

fn data_dir(env: &str) -> Option<PathBuf> {
    std::env::var_os(env).map(|v| PathBuf::from(v).join("HyPerNet"))
}

/// 服务配置路径（可能不存在）。
pub fn service_config_path() -> Option<PathBuf> {
    data_dir("ProgramData").map(|d| d.join("config.json"))
}

/// 用户配置路径（可能不存在）。
pub fn user_config_path() -> Option<PathBuf> {
    data_dir("LOCALAPPDATA").map(|d| d.join("config.json"))
}

impl EngineConfig {
    /// 加载生效配置：服务配置 > 用户配置 > 默认值，再应用环境变量。
    pub fn load() -> Self {
        let mut cfg = Self::default();

        // 服务配置与用户配置只取第一个存在的文件，避免两份配置互相覆盖歧义
        if let Some(path) = service_config_path()
            .filter(|p| p.exists())
            .or_else(|| user_config_path().filter(|p| p.exists()))
        {
            if let Ok(text) = std::fs::read_to_string(&path) {
                match serde_json::from_str::<EngineConfig>(&text) {
                    Ok(file_cfg) => cfg = file_cfg,
                    Err(e) => {
                        let msg = format!("[config] 解析 {} 失败，使用默认值: {e}", path.display());
                        eprintln!("{msg}");
                        // N-26：留存错误，Core 启动时写入正式日志。
                        if let Ok(mut g) = LAST_ERROR.lock() {
                            *g = Some(msg);
                        }
                    }
                }
            }
        }

        if let Ok(v) = std::env::var("HYPERNET_TUN_NAME") {
            if !v.is_empty() {
                cfg.tun_name = v;
            }
        }
        if let Ok(v) = std::env::var("HYPERNET_TUN_IP") {
            if !v.is_empty() {
                cfg.tun_ip = v;
            }
        }
        if let Ok(v) = std::env::var("HYPERNET_PROXY_PORT") {
            if let Ok(p) = v.parse::<u16>() {
                if p != 0 {
                    cfg.proxy_port = p;
                }
            }
        }
        if let Ok(v) = std::env::var("HYPERNET_IF_INDEXES") {
            let idx: Vec<u32> = v
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            if !idx.is_empty() {
                cfg.if_indices = idx;
            }
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values_are_stable() {
        let c = EngineConfig::default();
        assert_eq!(c.tun_name, "HyPerNet");
        assert_eq!(c.tun_ip, "10.99.0.1");
        assert_eq!(c.proxy_port, 8080);
        assert!(c.if_indices.is_empty());
    }

    #[test]
    fn partial_json_uses_defaults() {
        let c: EngineConfig = serde_json::from_str(r#"{"proxy_port": 9090}"#).unwrap();
        assert_eq!(c.proxy_port, 9090);
        assert_eq!(c.tun_name, "HyPerNet");
    }
}
