//! 单文件下载基准：直接驱动 DownloadManager，便于对比浏览器 / curl / 不同参数。
//!
//! 用法：
//!   cargo run -p hypernet-downloader --release --example download_bench -- <url> [egress_ip[,egress_ip...]] [filename]
//!
//! 环境变量：
//!   HYPERNET_DL_WORKERS=8  **每个出口**的连接复用 worker 数（1..=32）
//!   HYPERNET_DL_POOLED=0   强制走 curl 分块路径
//!
//! 输出：每秒瞬时速率 + 结束时峰值/平均/出口贡献。

use std::time::{Duration, Instant};

use hypernet_downloader::engine::{DownloadManager, DownloadRequest, TaskState};

fn main() {
    let mut args = std::env::args().skip(1);
    let url = args
        .next()
        .expect("用法: download_bench <url> [egress_ip[,egress_ip...]] [filename]");
    // 逗号分隔的多个出口源 IP，模拟多网卡聚合（如 "192.168.1.2,10.0.0.5"）。
    let egress: Option<Vec<String>> = args.next().filter(|s| !s.trim().is_empty()).map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|ip| !ip.is_empty())
            .map(str::to_string)
            .collect()
    });
    let filename = args
        .next()
        .unwrap_or_else(|| format!("bench-{}.bin", std::process::id()));

    let dir = std::env::temp_dir().join(format!("hypernet-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("创建临时下载目录失败");

    let curl = hypernet_downloader::http::find_curl().expect("未找到 curl.exe");
    let request = DownloadRequest {
        url: url.clone(),
        filename: filename.clone(),
        target_dir: dir.clone(),
        egress,
        ..Default::default()
    };

    println!("url={url}");
    println!(
        "egress={:?} workers={:?} pooled={:?}",
        request.egress,
        std::env::var("HYPERNET_DL_WORKERS").ok(),
        std::env::var("HYPERNET_DL_POOLED").ok()
    );

    let mgr = DownloadManager::new();
    let task = match mgr.start(request, curl) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("启动失败: {e}");
            std::process::exit(1);
        }
    };

    let started = Instant::now();
    let mut last = Instant::now();
    let mut last_bytes = 0u64;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let st = task.status();
        let now = Instant::now();
        if now.duration_since(last) >= Duration::from_secs(1) {
            let dt = now.duration_since(last).as_secs_f64();
            let inst = (st.downloaded.saturating_sub(last_bytes)) as f64 / dt;
            println!(
                "t={:5.1}s state={:?} downloaded={:.1}MB inst={:.1}MB/s chunks={}/{}",
                started.elapsed().as_secs_f64(),
                st.state,
                st.downloaded as f64 / 1_048_576.0,
                inst / 1_048_576.0,
                st.chunks_done,
                st.chunks_total,
            );
            last = now;
            last_bytes = st.downloaded;
        }
        if matches!(
            st.state,
            TaskState::Completed | TaskState::Failed | TaskState::Canceled
        ) {
            let elapsed = started.elapsed().as_secs_f64();
            println!(
                "DONE state={:?} bytes={} elapsed={:.2}s peak={:.2}MB/s avg={:.2}MB/s",
                st.state,
                st.downloaded,
                elapsed,
                st.peak_speed_bps as f64 / 1_048_576.0,
                st.avg_speed_bps as f64 / 1_048_576.0,
            );
            for (ip, bytes, peak, avg) in &st.per_egress_perf {
                println!(
                    "  egress {ip:>16} bytes={:.1}MB peak={:.2}MB/s avg={:.2}MB/s",
                    *bytes as f64 / 1_048_576.0,
                    *peak as f64 / 1_048_576.0,
                    *avg as f64 / 1_048_576.0,
                );
            }
            if let Some(err) = st.error {
                println!("  error={err}");
            }
            let _ = std::fs::remove_dir_all(&dir);
            std::process::exit(if matches!(st.state, TaskState::Completed) {
                0
            } else {
                1
            });
        }
    }
}
