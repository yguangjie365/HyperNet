//! HyPerNet 桌面端外壳。
//!
//! 本 crate 只做两件事：
//! 1. 托管 Tauri 窗口（自绘标题栏，decorations = false）
//! 2. 暴露只读查询命令给前端（网卡枚举、应用信息）
//!
//! 实时速率、任务进度等业务数据的权威来源是 Core 服务（命名管道 IPC）。
//! 在 Core 就绪前，前端通过 `DataSource` 接口使用 Mock 实现；本 crate 暂不
//! 持有业务状态，避免把状态错误地放在 UI 进程里。

use serde::Serialize;

mod core_bridge;
mod sysproxy;

/// 应用与协议版本信息，供前端状态栏展示。
#[derive(Serialize)]
pub struct AppInfo {
    pub version: String,
    pub protocol: u32,
    pub core_pipe: String,
}

/// 枚举本机网卡（真实数据，直接复用 hypernet-nics）。
///
/// 这是 UI 阶段唯一接真实后端的命令：链路详情页需要真实的 IfIndex / IP / 状态，
/// 用假数据没有验证价值。
#[tauri::command]
fn list_adapters() -> Result<Vec<hypernet_nics::Adapter>, String> {
    hypernet_nics::enumerate_adapters().map_err(|e| format!("网卡枚举失败: {e}"))
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol: hypernet_protocol::PROTOCOL_VERSION,
        core_pipe: hypernet_protocol::CORE_PIPE_PATH.to_string(),
    }
}

pub fn run() {
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            list_adapters,
            app_info,
            core_bridge::core_probe,
            core_bridge::tunnel_start,
            core_bridge::tunnel_stop,
            core_bridge::tunnel_status,
            core_bridge::proxy_start,
            core_bridge::proxy_stop,
            core_bridge::system_proxy_enable,
            core_bridge::system_proxy_disable,
            core_bridge::system_proxy_status,
            core_bridge::engine_config,
            core_bridge::download_cancel
        ])
        .setup(|app| {
            use tauri::{WebviewUrl, WebviewWindowBuilder};

            // 上次异常退出可能残留系统代理（HKCU），先还原再继续
            sysproxy::restore_on_startup();

            // 窗口在代码里创建而非 tauri.conf.json：只有这里才能把
            // additional_browser_args 真正传给 WebView2。
            //
            // --no-sandbox：本机 WebView2 158 在默认沙箱下渲染进程不导航，
            // 窗口整片纯白（CDP 页面目标 url 为空、脚本不执行）。实测加该参数后
            // 页面立即加载。UI 只加载本地内嵌资源，攻击面有限。
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("HyPerNet")
                .inner_size(1180.0, 760.0)
                .min_inner_size(960.0, 640.0)
                .decorations(false)
                .resizable(true)
                .center()
                .additional_browser_args(
                    "--no-sandbox --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection",
                )
                .build()?;

            let _ = &window;
            Ok(())
        })
        .on_page_load(|_window, payload| {
            println!("[page_load] {:?} {}", payload.event(), payload.url());
        })
        .build(tauri::generate_context!())
        .expect("HyPerNet 启动失败");

    app.run(|_app, event| {
        // 正常退出时还原系统代理，避免留下指向已关闭代理的配置
        if let tauri::RunEvent::Exit = event {
            let _ = sysproxy::disable();
        }
    });
}
