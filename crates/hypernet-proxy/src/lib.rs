//! HyPerNet 出口分流代理（库形态）。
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

pub mod egress;
pub mod scheduler;
pub mod http;
pub mod socks5;

use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub use egress::EgressPool;
pub use egress::{AutoWeighter, HealthProber};
pub use scheduler::{EgressHealth, Scheduler};

/// 最大并发代理连接数（审查 MN-10）：本地进程可建立大量静默连接
/// 长期占用线程与句柄，超过即拒绝。
pub const MAX_CONCURRENT_CONNS: usize = 64;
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

/// 按首字节识别协议并处理连接：`0x05` → SOCKS5，其余 → HTTP CONNECT。
///
/// 这样浏览器系统代理（HTTP）与 tun2socks（SOCKS5）可以共用同一个监听端口。
///
/// 接入防护（审查 MN-10）：并发上限 + 握手读超时。进入协议处理后
/// 各自负责在进入转发阶段前清除超时（长连接转发不能带读超时）。
pub fn detect_and_handle(client: TcpStream, pool: Arc<EgressPool>) {
    if ACTIVE_CONNS.load(Ordering::Relaxed) >= MAX_CONCURRENT_CONNS {
        let _ = client.shutdown(std::net::Shutdown::Both);
        return;
    }
    ACTIVE_CONNS.fetch_add(1, Ordering::Relaxed);
    let _guard = ConnGuard;

    let client = client;
    let _ = client.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let mut first = [0u8; 1];
    match client.peek(&mut first) {
        Ok(1) if first[0] == 0x05 => socks5::handle(client, pool),
        Ok(0) => {}
        _ => http::handle(client, pool),
    }
}
