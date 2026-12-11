//! HyperNet 出口分流代理（库形态）。
//!
//! 从 `hypernet-proxy-probe`（验证用独立进程）抽出的核心能力，供两类调用方使用：
//!
//! 1. `hypernet-proxy-probe` —— 独立命令行进程（保留，用于单独验证）
//! 2. `hypernet-core` —— 作为线程内嵌运行（产品形态，少一层 IPC）
//!
//! ## 提供
//!
//! - [`egress::EgressPool`] —— 物理网卡出口池：轮询选择，TCP/UDP socket
//!   均按「bind 源 IP + `IP_UNICAST_IF`(网络序)」双层绑定（P0-0/P0-2 实测结论）
//! - [`socks5`] —— RFC 1928 服务端：CONNECT + UDP ASSOCIATE（DNS/QUIC 命脉）
//! - [`http`] —— HTTP CONNECT 服务端（浏览器系统代理）
//!
//! ## 协议识别
//!
//! 两者可共用同一端口，按首字节区分：`0x05` → SOCKS5，其余 → HTTP CONNECT。
//! 见 [`detect_and_handle`]。
//!
//! ## 已知边界（验证阶段，与报告一致）
//!
//! - 轮询调度是最简策略，最终应为 `(busy+1)/weight` 加权 + 饱和检测
//! - UDP 路径的域名目标显式拒绝（DNS 解析自身走 UDP，会绕回递归）
//! - 无认证、无连接池、无缓存

pub mod clientid;
pub mod egress;
pub mod link_quality;
pub mod scheduler;
pub mod traffic_class;
pub mod http;
pub mod socks5;

use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub use egress::EgressPool;
pub use egress::{AutoWeighter, HealthProber};
pub use scheduler::{EgressHealth, Scheduler};

pub type LogFn = dyn Fn(&str) + Send + Sync;
static PROXY_LOGGER: OnceLock<Arc<LogFn>> = OnceLock::new();

/// 安装日志接收器（Core 服务模式用它把代理日志接进 core.log）。
///
/// 未安装时回退到 stderr（独立 proxy-probe / 控制台可见）。
pub fn set_logger(f: Arc<LogFn>) {
    let _ = PROXY_LOGGER.set(f);
}

pub(crate) fn log(msg: impl std::fmt::Display) {
    let s = msg.to_string();
    match PROXY_LOGGER.get() {
        Some(f) => f(&s),
        None => eprintln!("{s}"),
    }
}

/// 最大并发代理连接数（复审 R1）。
///
/// 系统级 TUN 代理承载全部应用流量，浏览器多标签 + keep-alive 即可轻松
/// 超过 64；原值 64 会拒绝正常流量。这里放宽到 1024，并在超限时按协议
/// 返回明确错误而不是静默断开。
pub const MAX_CONCURRENT_CONNS: usize = 1024;
/// 握手阶段读超时：首字节迟迟不来的连接不应永久占用线程。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

static ACTIVE_CONNS: AtomicUsize = AtomicUsize::new(0);

/// 连接计数 RAII。
struct ConnGuard;
impl Drop for ConnGuard {
    fn drop(&mut self) {
        ACTIVE_CONNS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// 超限拒绝：尽量按协议回一个明确错误，再关闭连接。
///
/// 用非阻塞 peek 识别协议，避免为了回错误反而阻塞线程；没有首字节
/// 时直接关闭（快速失败，防慢速连接进一步占用资源）。
fn reject_overloaded(client: &mut TcpStream) {
    let nonblocking = client.set_nonblocking(true).is_ok();
    if nonblocking {
        let mut first = [0u8; 1];
        match client.peek(&mut first) {
            Ok(1) if first[0] == 0x05 => {
                // SOCKS5：无可接受认证方法
                let _ = client.write_all(&[0x05, 0xFF]);
            }
            Ok(1) => {
                let _ = client.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n",
                );
            }
            _ => {}
        }
        let _ = client.set_nonblocking(false);
    }
    let _ = client.shutdown(std::net::Shutdown::Both);
}

/// 按首字节识别协议并处理连接：`0x05` → SOCKS5，其余 → HTTP CONNECT。
///
/// 这样浏览器系统代理（HTTP）与 tun2socks（SOCKS5）可以共用同一个监听端口。
///
/// 接入防护（MN-10/R1）：并发上限用 CAS 占坑（避免 load+fetch_add 竞态），
/// 握手读超时；进入转发阶段前各自负责清除超时（长连接不能带读超时）。
pub fn detect_and_handle(mut client: TcpStream, pool: Arc<EgressPool>) {
    // Windows 的 accept 会让新连接继承监听 socket 的非阻塞模式。监听器
    // 为了 stop 时快速退出被设为非阻塞（见 Core ensure_proxy），因此这里
    // 必须先恢复阻塞，否则 read_exact 在请求尚未到达时立即返回
    // WSAEWOULDBLOCK(10035)，表现为 SOCKS5 CONNECT 被重置。
    let _ = client.set_nonblocking(false);
    // 先设握手超时：后面的超限拒绝路径即使真阻塞也有上限
    let _ = client.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let mut current = ACTIVE_CONNS.load(Ordering::Relaxed);
    loop {
        if current >= MAX_CONCURRENT_CONNS {
            reject_overloaded(&mut client);
            return;
        }
        match ACTIVE_CONNS.compare_exchange_weak(
            current,
            current + 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
    let _guard = ConnGuard;

    let mut first = [0u8; 1];
    match client.peek(&mut first) {
        Ok(1) if first[0] == 0x05 => socks5::handle(client, pool),
        Ok(0) => {}
        _ => http::handle(client, pool),
    }
}
