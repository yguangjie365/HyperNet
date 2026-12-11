//! Windows 服务管理：CreateService / StartService / ControlService / DeleteService。
//!
//! **不使用 `sc.exe`**：企业环境和沙箱常把 sc.exe 列入程序黑名单，走 API 不受影响，
//! 且能拿到精确的错误码。这里用 `windows-service` 的 ServiceManager 封装（微软维护），
//! 避免自己写 CreateServiceW 的 FFI 细节。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
    ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState,
    ServiceStatus, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use crate::service::{SERVICE_DISPLAY_NAME, SERVICE_NAME};

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

/// 把 windows-service 的模糊错误（`IO error in winapi call`）展开成可读信息 + Win32 码。
fn describe(e: windows_service::Error, action: &str) -> anyhow::Error {
    match e {
        windows_service::Error::Winapi(io) => {
            let code = io.raw_os_error().unwrap_or(0);
            let hint = match code {
                5 => " —— 需要管理员权限",
                1060 => " —— 服务未安装",
                1072 => " —— 服务正被标记删除，请稍后重试",
                1056 => " —— 服务已在运行",
                1062 => " —— 服务未运行",
                _ => "",
            };
            anyhow!("{action}失败: {io}{hint} [Win32 {code}]")
        }
        other => anyhow!("{action}失败: {other}"),
    }
}

fn manager(access: ServiceManagerAccess) -> Result<ServiceManager> {
    ServiceManager::local_computer(None::<&str>, access)
        .map_err(|e| describe(e, "打开服务控制管理器"))
}

/// Bridge 授信部署状态（决策 A：同目录 = 受信）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeDeployStatus {
    /// 已在 Core 同目录，授信链完整。
    Present,
    /// 缺失：Native Messaging 会报 not found，或因目录不受信被拒变更操作。
    Missing,
}

/// 去掉 Windows 服务 ImagePath 常见的包裹引号。
///
/// SCM 里服务路径常存为 `"C:\Program Files\HyperNet\hypernet-core.exe"`。
/// 带引号的 `Path` 调 `parent()` 时，`"C:` 不会被识别为盘符前缀，得到
/// `"C:\Program Files\HyperNet`（残留前导引号），再拼 bridge 名字就永远
/// 匹配不到真实文件，导致 `--status` 误报 BRIDGE_TRUST 缺失。
fn unquote_service_path(p: &Path) -> PathBuf {
    let raw = p.as_os_str().to_string_lossy();
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix('"').unwrap_or(trimmed);
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    PathBuf::from(inner)
}

/// 检查 `hypernet-bridge.exe` 是否与 Core 同目录（纯函数，便于单测）。
pub fn bridge_deploy_status(core_dir: &Path) -> BridgeDeployStatus {
    let core_dir = unquote_service_path(core_dir);
    if core_dir.join("hypernet-bridge.exe").is_file() {
        BridgeDeployStatus::Present
    } else {
        BridgeDeployStatus::Missing
    }
}

#[cfg(test)]
mod bridge_deploy_tests {
    use super::*;

    #[test]
    fn unquote_service_path_handles_quoted_and_plain_paths() {
        // SCM ImagePath：首尾都有引号
        let quoted = Path::new("\"C:\\Program Files\\HyperNet\\hypernet-core.exe\"");
        assert_eq!(
            unquote_service_path(quoted),
            PathBuf::from("C:\\Program Files\\HyperNet\\hypernet-core.exe")
        );
        // parent() 残留前导引号的场景
        let parent_with_quote = Path::new("\"C:\\Program Files\\HyperNet");
        assert_eq!(
            unquote_service_path(parent_with_quote),
            PathBuf::from("C:\\Program Files\\HyperNet")
        );
        // 正常路径不变
        let plain = Path::new("C:\\Program Files\\HyperNet");
        assert_eq!(
            unquote_service_path(plain),
            PathBuf::from("C:\\Program Files\\HyperNet")
        );
    }
}

/// install 时校验 Bridge 同目录部署，缺失时给出修复指引。
///
/// 生产安装包（P3）会把全部二进制放同一目录，届时此检查自然通过；
/// 开发期手动安装则按指引复制或配置受信目录。
fn warn_bridge_deployment(exe: &Path) {
    let Some(core_dir) = exe.parent() else {
        return;
    };
    match bridge_deploy_status(core_dir) {
        BridgeDeployStatus::Present => {
            println!("  Bridge 授信: 同目录 hypernet-bridge.exe 存在 ✓");
        }
        BridgeDeployStatus::Missing => {
            println!("  ⚠ Bridge 授信: 同目录缺少 hypernet-bridge.exe");
            println!("    下载接管会被拒（非受信目录 + 变更操作门槛）。修复任选：");
            println!("      1. 把 hypernet-bridge.exe 复制到 {}", core_dir.display());
            println!("      2. 为服务配置 HYPERNET_TRUSTED_CLIENT_DIRS 指向 Bridge 所在目录");
        }
    }
}

fn open(access: ServiceAccess) -> Result<Service> {
    let mgr = manager(ServiceManagerAccess::CONNECT)?;
    mgr.open_service(SERVICE_NAME, access)
        .map_err(|e| describe(e, &format!("打开服务 {SERVICE_NAME}")))
}

/// 轮询等待目标状态，超时报当前状态。
fn wait_for(
    svc: &Service,
    target: ServiceState,
    timeout: Duration,
    what: &str,
) -> Result<ServiceStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        let st = svc.query_status().context("查询服务状态失败")?;
        if st.current_state == target {
            return Ok(st);
        }
        if Instant::now() >= deadline {
            return Err(anyhow!(
                "{what} 超时：期望 {:?}，当前 {:?}",
                target,
                st.current_state
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// 安装（幂等）：已存在则先停后删，再重建，并设置描述与失败自动重启。
pub fn install(exe: &Path) -> Result<()> {
    let mgr = manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;

    // 已存在则清理，保证可重复执行
    if let Ok(existing) = mgr.open_service(
        SERVICE_NAME,
        ServiceAccess::STOP | ServiceAccess::QUERY_STATUS | ServiceAccess::DELETE,
    ) {
        if !matches!(
            existing.query_status().map(|s| s.current_state),
            Ok(ServiceState::Stopped)
        ) {
            let _ = existing.stop();
            let _ = wait_for(&existing, ServiceState::Stopped, OPEN_TIMEOUT, "停止旧服务");
        }
        let _ = existing.delete();
        // 标记删除后句柄需全部关闭，稍等再重建
        drop(existing);
        thread::sleep(Duration::from_millis(600));
    }

    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_path_buf(),
        launch_arguments: Vec::new(),
        dependencies: Vec::new(),
        account_name: None, // LocalSystem
        account_password: None,
    };

    let service = mgr
        .create_service(
            &info,
            ServiceAccess::CHANGE_CONFIG
                | ServiceAccess::START
                | ServiceAccess::STOP
                | ServiceAccess::QUERY_STATUS
                | ServiceAccess::DELETE,
        )
        .map_err(|e| describe(e, "创建服务"))?;

    if let Err(e) = service.set_description("HyperNet 多链路聚合与加速核心服务") {
        eprintln!("警告：设置服务描述失败（不影响运行）: {e}");
    }

    // 失败恢复：5s / 10s / 30s 三次重启，一天后重置计数
    let actions = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(10),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(30),
            },
        ]),
    };
    if let Err(e) = service.update_failure_actions(actions) {
        eprintln!("警告：设置失败恢复策略失败（不影响运行）: {e}");
    }
    if let Err(e) = service.set_failure_actions_on_non_crash_failures(true) {
        eprintln!("警告：设置非崩溃失败策略失败: {e}");
    }

    println!("服务 {SERVICE_NAME} 已安装");
    println!("  可执行文件: {}", exe.display());
    println!("  启动类型: 自动（LocalSystem）");
    println!("  失败恢复: 5s / 10s / 30s 三次重启");
    record_install_sid()?;
    warn_bridge_deployment(exe);
    Ok(())
}

/// 把当前（安装者）用户 SID 写入 `%ProgramData%\HyperNet\install.sid`（N-02）。
///
/// 管道 DACL 据此只授予该用户读写，而非所有交互用户。写入失败不阻断安装，
/// 但服务模式的 DACL 随之 fail-closed（仅 SYSTEM/管理员，不回退 IU）并记录告警，
/// 需重新执行 `--install` 恢复安装用户访问；见 `pipe::service_sddl()` 与 `server.rs::accept_loop`。
fn record_install_sid() -> anyhow::Result<()> {
    let Some(sid) = crate::process::current_user_sid() else {
        anyhow::bail!("无法获取安装用户 SID，管道 DACL 将无法收紧");
    };
    let Some(dir) = std::env::var_os("ProgramData")
        .map(|p| std::path::PathBuf::from(p).join("HyperNet"))
    else {
        anyhow::bail!("缺少 ProgramData，无法记录安装 SID");
    };
    std::fs::create_dir_all(&dir).context("创建 ProgramData\\HyperNet 失败")?;

    // T-21：安装以管理员运行，必须显式重置目录/文件 ACL。否则普通用户若
    // 预先在 ProgramData\HyperNet 放置带 Deny ACE 的 install.sid，会让服务
    // 读不到 SID 或读到攻击者 SID，进而破坏管道 DACL。
    let icacls = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join(r"System32\icacls.exe");
    let sec_args = [
        "/inheritance:r",
        "/grant:r",
        "*S-1-5-18:(OI)(CI)F",
        "*S-1-5-32-544:(OI)(CI)F",
    ];
    let st = std::process::Command::new(&icacls)
        .arg(&dir)
        .args(sec_args)
        .status()
        .context("调用 icacls 重置 ProgramData\\HyperNet ACL 失败")?;
    if !st.success() {
        anyhow::bail!("重置 ProgramData\\HyperNet ACL 失败: exit={st}");
    }

    let file = dir.join("install.sid");
    std::fs::write(&file, &sid).context("写入 install.sid 失败")?;
    let st = std::process::Command::new(&icacls)
        .arg(&file)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:F", "*S-1-5-32-544:F"])
        .status()
        .context("调用 icacls 重置 install.sid ACL 失败")?;
    if !st.success() {
        anyhow::bail!("重置 install.sid ACL 失败: exit={st}");
    }
    let written = std::fs::read_to_string(&file).context("复核 install.sid 失败")?;
    if written != sid {
        anyhow::bail!("install.sid 写入内容与安装用户 SID 不一致");
    }
    println!("安装用户 SID 已记录并收紧 ACL: {}", file.display());
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let svc = open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS | ServiceAccess::DELETE)?;

    if !matches!(
        svc.query_status().map(|s| s.current_state),
        Ok(ServiceState::Stopped)
    ) {
        let _ = svc.stop();
        let _ = wait_for(&svc, ServiceState::Stopped, OPEN_TIMEOUT, "停止服务");
    }

    svc.delete().map_err(|e| describe(e, "删除服务"))?;
    println!("服务 {SERVICE_NAME} 已卸载");
    Ok(())
}

pub fn start() -> Result<ServiceStatus> {
    let svc = open(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;

    match svc.query_status().map(|s| s.current_state) {
        Ok(ServiceState::Running) => {
            println!("服务已在运行");
            return svc.query_status().context("查询状态失败");
        }
        Ok(ServiceState::StartPending) => {
            return wait_for(&svc, ServiceState::Running, OPEN_TIMEOUT, "等待启动");
        }
        _ => {}
    }

    let empty: [&std::ffi::OsStr; 0] = [];
    svc.start(&empty).map_err(|e| describe(e, "启动服务"))?;
    let st = wait_for(&svc, ServiceState::Running, OPEN_TIMEOUT, "等待启动")?;
    println!("服务已启动（pid {:?}）", st.process_id);
    Ok(st)
}

pub fn stop() -> Result<ServiceStatus> {
    let svc = open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?;

    if matches!(
        svc.query_status().map(|s| s.current_state),
        Ok(ServiceState::Stopped)
    ) {
        println!("服务已停止");
        return svc.query_status().context("查询状态失败");
    }

    let _ = svc.stop();
    let st = wait_for(&svc, ServiceState::Stopped, OPEN_TIMEOUT, "等待停止")?;
    println!("服务已停止");
    Ok(st)
}

pub fn restart() -> Result<()> {
    let _ = stop();
    thread::sleep(Duration::from_millis(500));
    start().map(|_| ())
}

/// 打印状态，格式贴近 `sc query` 但更精简。
pub fn status() -> Result<()> {
    let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG)?;
    let st = svc.query_status().context("查询服务状态失败")?;

    let state_text = match st.current_state {
        ServiceState::Running => "RUNNING",
        ServiceState::Stopped => "STOPPED",
        ServiceState::StartPending => "START_PENDING",
        ServiceState::StopPending => "STOP_PENDING",
        ServiceState::Paused => "PAUSED",
        ServiceState::PausePending => "PAUSE_PENDING",
        ServiceState::ContinuePending => "CONTINUE_PENDING",
    };

    println!("SERVICE_NAME   : {SERVICE_NAME}");
    println!("DISPLAY_NAME   : {SERVICE_DISPLAY_NAME}");
    println!("STATE          : {state_text}");
    println!(
        "PID            : {}",
        st.process_id
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".into())
    );
    println!("WIN32_EXIT_CODE: {:?}", st.exit_code);

    // 配置信息（失败不影响状态输出）
    if let Ok(cfg) = svc.query_config() {
        println!("START_TYPE     : {:?}", cfg.start_type);
        println!("EXECUTABLE     : {}", cfg.executable_path.display());
        match bridge_deploy_status(
            cfg.executable_path
                .parent()
                .unwrap_or_else(|| Path::new(".")),
        ) {
            BridgeDeployStatus::Present => println!("BRIDGE_TRUST   : 同目录部署 ✓"),
            BridgeDeployStatus::Missing => {
                println!("BRIDGE_TRUST   : 缺失（下载接管将被拒，见 --install 指引）")
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_deploy_status_reflects_presence() {
        let dir = std::env::temp_dir().join(format!("hn-svc-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert_eq!(bridge_deploy_status(&dir), BridgeDeployStatus::Missing);
        std::fs::write(dir.join("hypernet-bridge.exe"), b"stub").expect("write stub");
        assert_eq!(bridge_deploy_status(&dir), BridgeDeployStatus::Present);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
