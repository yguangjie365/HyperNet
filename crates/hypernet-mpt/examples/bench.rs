//! E3 原型本地基准：真实 QUIC 单路径 vs 双路径吞吐。
//!
//! 目的：判断「每路径一条 QUIC 连接 + 服务端重组」模型本身是否逼近上限——
//! 即协议/调度/重组开销是否成为瓶颈。
//!
//! 计时方法：主函数统一计时，从客户端开始发送到服务端收满目标字节为止；
//! 收不齐判失败（不产出虚高数字）；3 次迭代取中位数。
//!
//! 局限：单机 loopback 共享 CPU 与回环带宽，双路径吞吐不代表真实双 ISP 聚合收益；
//! 真实 η 仍需 scripts/performance-benchmark.ps1 + 自建 VPS + 管理员权限。
//!
//! 运行：cargo run --release --manifest-path crates/hypernet-mpt/Cargo.toml --example bench

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use hypernet_mpt::codec::JsonFrameCodec;
use hypernet_mpt::frame::{DataPayload, FrameHeader, FrameKind, MptFrame};
use hypernet_mpt::quic::{client_endpoint, recv_frame, send_frame, server_endpoint};

fn addr(port: u16) -> SocketAddr {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into()
}

/// 跑一轮，返回 (实际收到字节, 目标字节, 墙钟耗时)。
async fn run_once(n_paths: usize, frames: usize, frame_size: usize) -> Result<(usize, usize, Duration)> {
    let (ep, cert) = server_endpoint(addr(0))?;
    let srv_addr = ep.local_addr()?;
    let total = Arc::new(Mutex::new(0usize));
    let target = n_paths * frames * frame_size;

    let acceptor = {
        let total = total.clone();
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            while let Ok(Some(incoming)) = tokio::time::timeout_at(deadline, ep.accept()).await {
                let total = total.clone();
                tokio::spawn(async move {
                    let conn = match incoming.await { Ok(c) => c, Err(_) => return };
                    let codec = JsonFrameCodec;
                    for _ in 0..frames {
                        if let Ok(stream) = conn.accept_uni().await {
                            let mut stream = stream;
                            if let Ok(MptFrame::Data { payload, .. }) = recv_frame(&mut stream, &codec).await {
                                *total.lock().unwrap() += payload.data.len();
                            }
                        }
                    }
                });
            }
        })
    };

    // 主函数统一计时：客户端开始发 → 服务端收满目标字节。
    let t0 = Instant::now();
    let cert = Arc::new(cert);
    let mut jobs = Vec::new();
    for p in 0..n_paths {
        let cert = cert.clone();
        jobs.push(tokio::spawn(async move {
            let ep = client_endpoint(addr(0), &cert)?;
            let conn = ep.connect(srv_addr, "localhost")?.await?;
            let codec = JsonFrameCodec;
            let data = vec![p as u8; frame_size];
            for seq in 0..frames {
                let frame = MptFrame::Data {
                    header: FrameHeader { session: 1, path: p as u32, kind: FrameKind::StreamData },
                    payload: DataPayload { stream: 1, seq: seq as u64, fin: false, data: data.clone() },
                };
                send_frame(&conn, &codec, &frame).await?;
            }
            // write_all 只保证写入本地缓冲，立即 close 会掐断在途尾帧。
            // 给 grace period 让 QUIC 把在途 stream 冲刷到对端。
            tokio::time::sleep(Duration::from_millis(300)).await;
            conn.close(0u32.into(), b"done");
            Ok::<(), anyhow::Error>(())
        }));
    }

    // 等服务端收满（超时 10s）。
    let wait_until = Instant::now() + Duration::from_secs(10);
    while *total.lock().unwrap() < target && Instant::now() < wait_until {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let elapsed = t0.elapsed();
    for j in jobs { let _ = j.await; }
    acceptor.abort();
    let bytes = *total.lock().unwrap();
    Ok((bytes, target, elapsed))
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = v.len() / 2;
    if v.len() % 2 == 0 { (v[mid - 1] + v[mid]) / 2.0 } else { v[mid] }
}

async fn measure(n_paths: usize, frames: usize, frame_size: usize, label: &str) -> Result<f64> {
    let mut rates = Vec::new();
    for i in 0..3 {
        let (bytes, target, elapsed) = run_once(n_paths, frames, frame_size).await?;
        if bytes < target {
            println!("  {label} 迭代{} 失败: 收到 {bytes}/{target} bytes（丢帧），跳过", i + 1);
            continue;
        }
        let rate = bytes as f64 / 1024.0 / 1024.0 / elapsed.as_secs_f64();
        println!("  {label} 迭代{}: {bytes} bytes / {:.3}s = {rate:.1} MiB/s", i + 1, elapsed.as_secs_f64());
        rates.push(rate);
    }
    if rates.is_empty() { anyhow::bail!("{label} 三次全部丢帧，基准不可信") }
    Ok(median(rates))
}

#[tokio::main]
async fn main() -> Result<()> {
    // JSON 把字节数组编码为数字序列（~4x 膨胀），4KiB 编码后 ~16KiB，远低于 64KiB 上限。
    const FRAME_SIZE: usize = 4 * 1024;
    const FRAMES_PER_PATH: usize = 512;

    println!("E3 原型本地基准（真实 QUIC，3 次取中位）");
    println!("每路径 {FRAMES_PER_PATH} 帧 × {} KiB，目标 {:.1} MiB/路径\n",
        FRAME_SIZE / 1024, FRAMES_PER_PATH as f64 * FRAME_SIZE as f64 / 1024.0 / 1024.0);

    let s1 = measure(1, FRAMES_PER_PATH, FRAME_SIZE, "单路径").await?;
    let s2 = measure(2, FRAMES_PER_PATH, FRAME_SIZE, "双路径").await?;

    let eff = s2 / s1 * 100.0;
    println!("\n中位吞吐: 单 {s1:.1} MiB/s · 双 {s2:.1} MiB/s");
    println!("相对吞吐比（双/单）: {eff:.0}%");
    println!("注: 单机 loopback 共享 CPU/回环带宽，此值仅反映模型开销上界，非真实双 ISP 聚合效率。");
    Ok(())
}
