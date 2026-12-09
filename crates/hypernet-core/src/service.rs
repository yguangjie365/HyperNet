//! Windows 服务生命周期（SCM 集成）与安装/卸载。
//!
//! 服务名 HyperNetCore：LocalSystem 运行，自动启动，失败后自动重启。
//! 安装/卸载需要管理员权限（通过 `sc` 实现，语义与 `sc create` 一致）。

use std::ffi::OsString;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

use hypernet_protocol as proto;

use crate::ipc::server;
use crate::state::CoreState;
use crate::logging;

pub const SERVICE_NAME: &str = "HyperNetCore";
pub const SERVICE_DISPLAY_NAME: &str = "HyPerNet Core";

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run_service() {
        logging::error(format!("服务运行失败: {e:#}"));
    }
}

/// 启动 SCM 分发器（阻塞直到服务停止）。仅由 SCM 调用时使用。
pub fn start_dispatcher() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("无法连接服务控制管理器（是否以服务方式被调用？）")?;
    Ok(())
}

fn run_service() -> Result<()> {
    logging::init(true).ok();
    logging::info("Core 服务启动中");

    let state = Arc::new(CoreState::new("service"));

    let ctl_state = Arc::clone(&state);
    let event_handler = move |control| -> ServiceControlHandlerResult {
        match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                logging::info("收到停止请求");
                ctl_state.begin_shutdown();
                // 唤醒阻塞在 ConnectNamedPipe 的 accept 循环
                server::poke(proto::CORE_PIPE_PATH);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle =
        service_control_handler::register(SERVICE_NAME, event_handler).context("注册服务控制处理器失败")?;

    let set_status = |st: ServiceState, accepted: ServiceControlAccept| -> Result<()> {
        status_handle
            .set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: st,
                controls_accepted: accepted,
                exit_code: ServiceExitCode::Win32(0),
                checkpoint: 0,
                wait_hint: Duration::from_secs(10),
                process_id: None,
            })
            .context("上报服务状态失败")
    };

    set_status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN)?;

    let ipc_state = Arc::clone(&state);
    let ipc_thread = thread::spawn(move || {
        server::accept_loop(ipc_state, proto::CORE_PIPE_PATH);
    });

    logging::info(format!("管道已监听 {}", proto::CORE_PIPE_PATH));

    // 主线程只负责等待停止信号
    while !state.is_shutting_down() {
        thread::sleep(Duration::from_millis(200));
    }

    // 再 poke 一次，确保 accept 循环被唤醒（可能有竞态）
    server::poke(proto::CORE_PIPE_PATH);
    let _ = ipc_thread.join();

    set_status(ServiceState::Stopped, ServiceControlAccept::empty())?;
    logging::info("Core 服务已停止");
    Ok(())
}

fn run_sc(args: &[&str]) -> Result<()> {
    let output = Command::new("sc").args(args).output().context("无法执行 sc.exe")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        anyhow::bail!("sc {:?} 失败: {}{}", args, stdout.trim(), stderr.trim());
    }
    Ok(())
}

/// 注册服务 + 设置描述 + 配置失败自动重启。
pub fn install() -> Result<()> {
    let exe = std::env::current_exe().context("取当前可执行文件路径失败")?;
    let exe_str = exe.to_string_lossy().to_string();

    // 已存在则先删除，保证幂等
    let _ = run_sc(&["delete", SERVICE_NAME]);

    run_sc(&[
        "create",
        SERVICE_NAME,
        "binPath=",
        &exe_str,
        "start=",
        "auto",
        "DisplayName=",
        SERVICE_DISPLAY_NAME,
    ])
    .context("创建服务失败（需要管理员权限）")?;

    let _ = run_sc(&[
        "description",
        SERVICE_NAME,
        "HyPerNet 多链路聚合与加速核心服务（P0-1 基础设施）",
    ]);

    // 失败恢复：5s / 10s / 30s 三次重启，之后每天重置计数
    let _ = run_sc(&[
        "failure",
        SERVICE_NAME,
        "reset=",
        "86400",
        "actions=",
        "restart/5000/restart/10000/restart/30000",
    ]);

    println!("服务 {SERVICE_NAME} 已安装：{exe_str}");
    println!("启动：sc start {SERVICE_NAME}");
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let _ = run_sc(&["stop", SERVICE_NAME]);
    run_sc(&["delete", SERVICE_NAME]).context("删除服务失败（需要管理员权限）")?;
    println!("服务 {SERVICE_NAME} 已卸载");
    Ok(())
}

pub fn control(args: &[&str]) -> Result<()> {
    run_sc(args)
}
