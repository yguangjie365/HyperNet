//! Windows 服务生命周期（SCM 集成）与安装/卸载。
//!
//! 服务名 HyperNetCore：LocalSystem 运行，自动启动，失败后自动重启。
//! 安装/卸载需要管理员权限（通过 `sc` 实现，语义与 `sc create` 一致）。

use std::ffi::OsString;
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
pub const SERVICE_DISPLAY_NAME: &str = "HyperNet Core";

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
    // N-26：配置解析错误写入正式日志（服务模式 stderr 不可见）。
    let _ = hypernet_config::EngineConfig::load();
    if let Some(e) = hypernet_config::take_last_error() {
        logging::warn(e);
    }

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

    // CR-2：收尾必须停数据面（先回滚 IP//1 路由，再杀 tun2socks）。
    // 内置代理随进程消失，若 tun2socks 与路由残留，IPv4 流量继续进 TUN
    // 但上游 SOCKS5 不可达——整机断网且无法自愈。
    // "未在运行"属正常（服务停止前用户已手动停掉），忽略即可。
    if let Err(e) = state.tunnel.stop() {
        // v4.82（R4-01）：stop() 失败不能只记日志就放行——退出后内存回滚表
        // 消失，残留 /1 路由会让整机断网。这里补一次强制清理并留下醒目告警。
        logging::error(format!("收尾停数据面失败: {e:#}；执行强制清理"));
        if state.tunnel.force_cleanup() {
            logging::error("强制清理已执行：请检查路由表与 HyperNet 适配器残留");
        }
    }

    // 再 poke 一次，确保 accept 循环被唤醒（可能有竞态）
    server::poke(proto::CORE_PIPE_PATH);
    let _ = ipc_thread.join();

    set_status(ServiceState::Stopped, ServiceControlAccept::empty())?;
    logging::info("Core 服务已停止");
    Ok(())
}
