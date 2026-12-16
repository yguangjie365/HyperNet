//! HyperNet Core 入口。
//!
//! 同一个二进制承担三种角色：
//! - 无参数（由 SCM 拉起）→ Windows 服务
//! - `--console` → 前台运行，便于开发与调试
//! - `--ping` → 客户端冒烟测试（握手 / ping / status / 错误路径）
//!
//! 另外提供 `--install` / `--uninstall` / `--status` 管理服务（需管理员）。

mod appstats;
mod ipc;
mod logging;
mod policy;
mod process;
mod service;
mod tunnel;
mod state;
mod svc_api;

use std::path::Path;
use std::sync::Arc;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use hypernet_protocol as proto;
use state::CoreState;

static GLOBAL_STATE: OnceLock<Arc<CoreState>> = OnceLock::new();

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None => run_service_mode(),
        Some("--console") => run_console(),
        Some("--ping") => run_ping(),
        Some("--stop") => run_stop(),
        Some("--tunnel-start") => run_tunnel_start(args.get(1).map(String::as_str)),
        Some("--tunnel-stop") => run_tunnel_stop(),
        Some("--tunnel-status") => run_tunnel_status(),
        Some("--proxy-start") => run_proxy_start(&args),
        Some("--proxy-stop") => run_proxy_stop(),
        Some("--proxy-status") => run_proxy_status(),
        Some("--download-list") => match ipc::client::download_list(proto::CORE_PIPE_PATH) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("download-list 失败: {e:#}");
                1
            }
        },
        Some("--app-stats") => match ipc::client::app_stats(proto::CORE_PIPE_PATH) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("app-stats 失败: {e:#}");
                1
            }
        },
        Some("--diagnostic") => {
            match ipc::client::diagnostic_run(proto::CORE_PIPE_PATH, args.get(1).map(String::as_str)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("diagnostic 失败: {e:#}");
                    1
                }
            }
        }
        Some("--download-cancel") => match args.get(1).map(String::as_str) {
            Some(id) => match ipc::client::download_cancel(proto::CORE_PIPE_PATH, id) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("download-cancel 失败: {e:#}");
                    1
                }
            },
            None => {
                eprintln!("用法: hypernet-core --download-cancel <task_id>");
                2
            }
        },
        Some("--install") => run_install(),
        Some("--uninstall") => run_uninstall(),
        Some("--status") => run_status(),
        Some("--install-policy") => run_install_policy(args.get(1).map(String::as_str)),
        Some("--remove-policy") => run_remove_policy(),
        Some("--policy-status") => run_policy_status(),
        Some("--svc-start") => run_svc_start(),
        Some("--svc-stop") => run_svc_stop(),
        Some("--svc-restart") => run_svc_restart(),
        Some("--help") | Some("-h") => {
            print_help();
            0
        }
        Some(other) => {
            eprintln!("未知参数: {other}\n");
            print_help();
            2
        }
    };
    std::process::exit(code);
}

fn print_help() {
    println!(
        "HyperNet Core {}\n\
         \n\
         用法:\n\
           hypernet-core              作为 Windows 服务运行（由 SCM 调用）\n\
           hypernet-core --console    前台运行（开发/调试）\n\
           hypernet-core --ping       连接管道做协议冒烟测试\n\
           hypernet-core --stop       请求控制台模式的 Core 优雅退出\n\
           hypernet-core --tunnel-start [tun2socks] 启动 TUN 数据面\n\
           hypernet-core --tunnel-stop  停止 TUN 数据面\n\
           hypernet-core --tunnel-status 查询数据面状态\n\
           hypernet-core --proxy-start [port] 仅启动内置代理（系统代理 E1，不建 TUN）\n\
           hypernet-core --proxy-stop   停止内置代理\n\
           hypernet-core --proxy-status 查询内置代理状态\n\
           hypernet-core --download-list 列出接管任务（含每出口字节贡献）\n\
           hypernet-core --app-stats 进程级连接与经代理吞吐（应用加速诊断）
           hypernet-core --diagnostic [路径] 一键诊断包（导出 JSON，不传则打印）\n\
           hypernet-core --download-cancel <task_id> 取消指定接管任务\n\
           hypernet-core --install    安装服务（需管理员，走 Service API 不用 sc.exe）\n\
           hypernet-core --uninstall  卸载服务（需管理员）\n\
           hypernet-core --status     查询服务状态\n\
           hypernet-core --install-policy <bridge.exe>  写入 HKLM SHA256 授信策略（需管理员）\n\
           hypernet-core --remove-policy  删除授信策略，回退同目录规则（需管理员）\n\
           hypernet-core --policy-status  查询授信策略状态\n\
           hypernet-core --svc-start  启动服务（需管理员）\n\
           hypernet-core --svc-stop   停止服务（需管理员）\n\
           hypernet-core --svc-restart 重启服务（需管理员）\n\
         \n\
         管道: {}",
        env!("CARGO_PKG_VERSION"),
        proto::CORE_PIPE_PATH
    );
}

/* ---------------- 服务模式 ---------------- */

fn run_service_mode() -> i32 {
    match service::start_dispatcher() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("以服务方式启动失败: {e:#}");
            eprintln!("如果是在终端里手动运行，请加 --console");
            1
        }
    }
}

/* ---------------- 控制台模式 ---------------- */

#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
    if let Some(st) = GLOBAL_STATE.get() {
        st.begin_shutdown();
        ipc::server::poke(proto::CORE_PIPE_PATH);
    }
    // 返回 1 表示已处理，阻止默认的立即终止，给清理留时间
    1
}

fn run_console() -> i32 {
    if let Err(e) = logging::init(false) {
        eprintln!("日志初始化失败（继续运行）: {e}");
    }
    logging::info("Core 控制台模式启动");
    // N-26：配置解析错误写入正式日志（服务/控制台 stderr 可能不可见）。
    let _ = hypernet_config::EngineConfig::load();
    if let Some(e) = hypernet_config::take_last_error() {
        logging::warn(e);
    }

    let state = Arc::new(CoreState::new("console"));
    let _ = GLOBAL_STATE.set(Arc::clone(&state));
    unsafe {
        SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }

    let ipc_state = Arc::clone(&state);
    let ipc_thread = thread::spawn(move || {
        ipc::server::accept_loop(ipc_state, proto::CORE_PIPE_PATH);
    });

    println!("Core 已启动（控制台模式）");
    println!("  管道: {}", proto::CORE_PIPE_PATH);
    if let Some(p) = logging::current_path() {
        println!("  日志: {}", p.display());
    }
    println!("按 Ctrl+C 退出；另开终端用 --ping 验证。");

    while !state.is_shutting_down() {
        thread::sleep(Duration::from_millis(200));
    }
    // CR-2：控制台退出同样必须停数据面（同 service.rs 注释）
    if let Err(e) = state.tunnel.stop() {
        // v4.82（R4-01）：stop() 失败不能只记日志就放行——退出后内存回滚表
        // 消失，残留 /1 路由会让整机断网。这里补一次强制清理并留下醒目告警。
        logging::error(format!("收尾停数据面失败: {e:#}；执行强制清理"));
        if state.tunnel.force_cleanup() {
            logging::error("强制清理已执行：请检查路由表与 HyperNet 适配器残留");
        }
    }
    ipc::server::poke(proto::CORE_PIPE_PATH);
    let _ = ipc_thread.join();

    logging::info("Core 控制台模式已停止");
    println!("已停止。");
    0
}

/* ---------------- 客户端冒烟 ---------------- */

fn run_stop() -> i32 {
    match ipc::client::request_shutdown(proto::CORE_PIPE_PATH) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("请求退出失败: {e:#}");
            1
        }
    }
}

fn run_tunnel_start(path: Option<&str>) -> i32 {
    match ipc::client::tunnel_start(proto::CORE_PIPE_PATH, path.map(String::from)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tunnel-start 失败: {e:#}");
            1
        }
    }
}

fn run_tunnel_stop() -> i32 {
    match ipc::client::tunnel_stop(proto::CORE_PIPE_PATH) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tunnel-stop 失败: {e:#}");
            1
        }
    }
}

fn run_tunnel_status() -> i32 {
    match ipc::client::tunnel_status(proto::CORE_PIPE_PATH) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tunnel-status 失败: {e:#}");
            1
        }
    }
}

fn run_proxy_start(args: &[String]) -> i32 {
    // 语法：--proxy-start [port] [if_index...]
    // 仅给 port 时出口取配置默认；给 indices 则精确指定出口子集。
    let mut port: Option<u16> = None;
    let mut indices: Vec<u32> = Vec::new();
    for a in args.iter().skip(1) {
        let n: u32 = match a.parse() {
            Ok(n) => n,
            Err(_) => continue,
        };
        if port.is_none() && indices.is_empty() {
            port = Some(n as u16); // 首个数字按端口解释（保持向后兼容）
        } else {
            indices.push(n);
        }
    }
    let port = port.unwrap_or_else(|| hypernet_config::EngineConfig::load().proxy_port);
    match ipc::client::proxy_start(proto::CORE_PIPE_PATH, port, &indices) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("proxy-start 失败: {e:#}");
            1
        }
    }
}

fn run_proxy_stop() -> i32 {
    match ipc::client::proxy_stop(proto::CORE_PIPE_PATH) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("proxy-stop 失败: {e:#}");
            1
        }
    }
}

fn run_proxy_status() -> i32 {
    match ipc::client::proxy_status(proto::CORE_PIPE_PATH) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("proxy-status 失败: {e:#}");
            1
        }
    }
}

fn run_ping() -> i32 {
    match ipc::client::smoke_test(proto::CORE_PIPE_PATH) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("协议检查失败: {e:#}");
            1
        }
    }
}

/* ---------------- 服务管理 ---------------- */

fn run_install() -> i32 {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("取当前可执行文件路径失败: {e}");
            return 1;
        }
    };
    match svc_api::install(&exe) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("安装失败: {e:#}");
            1
        }
    }
}

fn run_uninstall() -> i32 {
    match svc_api::uninstall() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("卸载失败: {e:#}");
            1
        }
    }
}

fn run_status() -> i32 {
    match svc_api::status() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("查询失败: {e:#}");
            1
        }
    }
}

fn run_install_policy(bridge: Option<&str>) -> i32 {
    let Some(bridge) = bridge else {
        eprintln!("用法: hypernet-core --install-policy <bridge.exe>");
        return 2;
    };
    match policy::install(Path::new(bridge)) {
        Ok(p) => {
            println!("授信策略已安装（两阶段提交完成）");
            println!("  Bridge 路径 : {}", p.bridge_path.display());
            println!("  SHA256      : {}", p.bridge_sha256);
            println!("  Schema      : {}", p.schema);
            0
        }
        Err(e) => {
            eprintln!("安装授信策略失败: {e:#}");
            1
        }
    }
}

fn run_remove_policy() -> i32 {
    match policy::uninstall() {
        Ok(()) => {
            println!("授信策略已删除（回退开发期同目录规则）");
            0
        }
        Err(e) => {
            eprintln!("删除授信策略失败: {e:#}");
            1
        }
    }
}

fn run_policy_status() -> i32 {
    match policy::load() {
        Ok(Some(p)) => {
            println!("授信策略: 已安装（优先于同目录规则）");
            println!("  Bridge 路径 : {}", p.bridge_path.display());
            println!("  SHA256      : {}", p.bridge_sha256);
            println!("  Schema      : {}", p.schema);
            0
        }
        Ok(None) => {
            println!("授信策略: 未安装（当前使用同目录/环境变量/提权规则）");
            0
        }
        Err(e) => {
            eprintln!("授信策略: 存在但无效（fail-closed，变更操作将被拒绝）: {e:#}");
            1
        }
    }
}

fn run_svc_start() -> i32 {
    match svc_api::start() {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("启动失败: {e:#}");
            1
        }
    }
}

fn run_svc_stop() -> i32 {
    match svc_api::stop() {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("停止失败: {e:#}");
            1
        }
    }
}

fn run_svc_restart() -> i32 {
    match svc_api::restart() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("重启失败: {e:#}");
            1
        }
    }
}
