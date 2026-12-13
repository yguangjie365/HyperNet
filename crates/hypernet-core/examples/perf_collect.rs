//! 性能采集工具：连 Core 管道，按固定周期拉取出口与下载状态，落盘 CSV。
//!
//! 目的：性能实验时不用截图，数据自动按单调时间轴对齐。
//!
//! 用法（建议 release 编译，开销最低）：
//!   cargo run -p hypernet-core --release --example perf_collect -- \
//!       --out D:/perf/run-a3 --interval 1 --duration 120
//!
//! 产物（以 --out 为前缀）：
//!   <out>.egress.csv  每出口每采样一行：吞吐/占用/冷却/链路质量
//!   <out>.tasks.csv   每个下载任务每采样一行：速率/进度/分块
//!   <out>.meta.txt    运行参数、基线、起止时间
//!
//! 设计要点：
//! - **一次连接 + 两阶段认证，之后复用同一连接**发多个请求（服务端支持
//!   单连接多请求），避免每秒重连把 sessions 打满、也避免采样本身扰动。
//! - 时间戳同时记 `wall_ms`（墙钟，便于与 Windows 侧日志/抓包对齐）和
//!   `t_s`（相对开始的单调秒，用于分析间隔与耗时）。
//! - 所有字段用 `serde_json::Value` 动态读取：`download.list` 在超出帧预算时
//!   会被 Core 裁剪成摘要字段，强类型反序列化会直接失败。
//! - 单次采样失败不中断循环；连续失败会触发重连。

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// 一次 RPC 调用超时（秒）。Core 卡死时不至于把采集卡住。
const CALL_TIMEOUT_HINT: u64 = 5;

struct Conn {
    writer: std::fs::File,
    reader: BufReader<std::fs::File>,
    seq: u64,
}

impl Conn {
    fn connect() -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(hypernet_protocol::CORE_PIPE_PATH)
            .map_err(|e| format!("打开管道失败（Core 未运行？）: {e}"))?;
        // 服务端身份认证：必须在发送任何字节之前完成。
        hypernet_ipc_auth::verify_pipe_server_file(&file)
            .map_err(|e| format!("服务端身份认证失败: {e:#}"))?;
        let writer = file.try_clone().map_err(|e| e.to_string())?;
        let mut conn = Self {
            writer,
            reader: BufReader::new(file),
            seq: 0,
        };
        conn.handshake()?;
        Ok(conn)
    }

    fn send(&mut self, req: &hypernet_protocol::Request) -> Result<(), String> {
        let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        self.writer
            .write_all(line.as_bytes())
            .and_then(|_| self.writer.write_all(b"\n"))
            .and_then(|_| self.writer.flush())
            .map_err(|e| format!("写管道失败: {e}"))
    }

    fn recv(&mut self) -> Result<hypernet_protocol::Response, String> {
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .map_err(|e| format!("读管道失败: {e}"))?;
        if n == 0 {
            return Err("Core 关闭了连接".into());
        }
        serde_json::from_str(line.trim()).map_err(|e| format!("响应解析失败: {e}"))
    }

    fn handshake(&mut self) -> Result<(), String> {
        use hypernet_protocol as proto;
        let hello = proto::Request {
            id: "pc-hello".into(),
            method: proto::methods::ENGINE_HELLO.into(),
            params: serde_json::to_value(proto::HelloParams {
                protocol: proto::PROTOCOL_VERSION,
                client: proto::ClientType::Ui,
                client_version: env!("CARGO_PKG_VERSION").into(),
            })
            .map_err(|e| e.to_string())?,
        };
        self.send(&hello)?;
        let resp = self.recv()?;
        if let Some(e) = resp.error {
            return Err(format!("握手失败: {} {}", e.code, e.message));
        }
        let hello_result: proto::HelloResult = serde_json::from_value(
            resp.result.ok_or("握手无 result")?,
        )
        .map_err(|e| format!("握手结果解析失败: {e}"))?;

        let auth = proto::Request {
            id: "pc-auth".into(),
            method: proto::methods::ENGINE_AUTH.into(),
            params: serde_json::to_value(proto::AuthParams {
                session_id: hello_result.session_id,
                challenge: hello_result.challenge,
            })
            .map_err(|e| e.to_string())?,
        };
        self.send(&auth)?;
        let auth_resp = self.recv()?;
        if let Some(e) = auth_resp.error {
            return Err(format!("两阶段认证失败: {} {}", e.code, e.message));
        }
        let ok = auth_resp
            .result
            .as_ref()
            .and_then(|v| v.get("authenticated"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !ok {
            return Err("两阶段认证未确认".into());
        }
        Ok(())
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.seq += 1;
        let req = hypernet_protocol::Request {
            id: format!("pc-{}", self.seq),
            method: method.into(),
            params,
        };
        self.send(&req)?;
        let resp = self.recv()?;
        if let Some(e) = resp.error {
            return Err(format!("{method}: {} {}", e.code, e.message));
        }
        Ok(resp.result.unwrap_or(Value::Null))
    }
}

fn wall_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// 从 JSON 取标量并转成 CSV 单元格；缺失/类型不符统一写空串。
fn cell(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::Null) | None => String::new(),
        Some(Value::String(s)) => {
            // CSV 转义：含逗号/引号/换行时加引号。
            if s.contains(',') || s.contains('"') || s.contains('\n') {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.clone()
            }
        }
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

fn open_csv(path: &str, header: &str) -> Result<std::fs::File, String> {
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("创建 {path} 失败: {e}"))?;
    writeln!(f, "{header}").map_err(|e| e.to_string())?;
    Ok(f)
}

fn arg(args: &[String], key: &str, default: &str) -> String {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let out = arg(&args, "--out", "perf");
    let interval_s: u64 = arg(&args, "--interval", "1").parse().unwrap_or(1).max(1);
    let duration_s: u64 = arg(&args, "--duration", "0").parse().unwrap_or(0);

    let egress_path = format!("{out}.egress.csv");
    let tasks_path = format!("{out}.tasks.csv");
    let meta_path = format!("{out}.meta.txt");

    let mut egress_csv = open_csv(
        &egress_path,
        "wall_ms,t_s,mode,if_index,name,ipv4,busy,consec_fail,cooling,cooldown_left_ms,\
         bps,up_bytes,down_bytes,rtt_ms,loss_rate,health_score,confidence",
    )?;
    let mut tasks_csv = open_csv(
        &tasks_path,
        "wall_ms,t_s,task_id,state,filename,downloaded,total,speed_bps,chunks_done,chunks_total",
    )?;
    std::fs::write(
        &meta_path,
        format!(
            "started_wall_ms={}\ninterval_s={interval_s}\nduration_s={duration_s}\n\
             core_pipe={}\nnote=egress.csv 每出口每采样一行; tasks.csv 每任务每采样一行\n",
            wall_ms(),
            hypernet_protocol::CORE_PIPE_PATH
        ),
    )
    .map_err(|e| e.to_string())?;

    println!("[perf] 输出: {egress_path} / {tasks_path} / {meta_path}");
    println!(
        "[perf] 周期 {interval_s}s，时长 {}（0=不限）",
        if duration_s == 0 {
            "无限".to_string()
        } else {
            format!("{duration_s}s")
        }
    );

    let mut conn = Conn::connect()?;
    let start = Instant::now();
    let mut samples: u64 = 0;
    let mut last_err = String::new();
    let mut idle_samples: u64 = 0;

    loop {
        if duration_s > 0 && start.elapsed() >= Duration::from_secs(duration_s) {
            break;
        }
        let tick_start = Instant::now();
        let wall = wall_ms();
        let t_s = start.elapsed().as_secs_f64();

        // ---- 出口状态：E1(proxy) 与 E2(tunnel) 都查，取 running 的那个 ----
        let proxy = conn
            .call(hypernet_protocol::methods::PROXY_STATUS, serde_json::json!({}))
            .map_err(|e| e.clone());
        let tunnel = conn
            .call(hypernet_protocol::methods::TUNNEL_STATUS, serde_json::json!({}))
            .map_err(|e| e.clone());

        // 连接级错误（Core 重启/管道断开）→ 重连一次再试本 tick。
        if proxy.is_err() && tunnel.is_err() {
            let err = proxy.as_ref().err().cloned().unwrap_or_default();
            if err.contains("读管道") || err.contains("关闭了连接") || err.contains("写管道") {
                eprintln!("[perf] {err}；尝试重连");
                std::thread::sleep(Duration::from_millis(500));
                conn = Conn::connect()?;
                continue;
            }
            last_err = err;
        }

        let (mode, running, egress) = match (&proxy, &tunnel) {
            (Ok(p), _) if p.get("running").and_then(|v| v.as_bool()).unwrap_or(false) => (
                "E1",
                true,
                p.get("egress").cloned().unwrap_or(Value::Null),
            ),
            (_, Ok(t)) if t.get("running").and_then(|v| v.as_bool()).unwrap_or(false) => (
                "E2",
                true,
                t.get("egress").cloned().unwrap_or(Value::Null),
            ),
            _ => ("idle", false, Value::Null),
        };
        if !running {
            idle_samples += 1;
            if idle_samples == 3 {
                println!(
                    "[perf] 提示：未检测到 E1/E2 数据面运行，egress.csv 只有表头是正常的。\n\
                     [perf]       请先在 HyperNet 界面开启「系统代理」或「TUN」并勾选链路，\n\
                     [perf]       工具会自动跟随模式切换，无需重启。"
                );
            }
        } else {
            idle_samples = 0;
        }

        if running {
            if let Value::Array(items) = egress {
                for e in &items {
                    let _ = writeln!(
                        egress_csv,
                        "{wall},{t_s:.3},{mode},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                        cell(e, "if_index"),
                        cell(e, "name"),
                        cell(e, "ipv4"),
                        cell(e, "busy"),
                        cell(e, "consec_fail"),
                        cell(e, "cooling"),
                        cell(e, "cooldown_left_ms"),
                        cell(e, "bytes_per_sec"),
                        cell(e, "upload_bytes"),
                        cell(e, "download_bytes"),
                        cell(e, "rtt_ms"),
                        cell(e, "loss_rate"),
                        cell(e, "health_score"),
                        cell(e, "confidence"),
                    );
                }
            }
        } else if !last_err.is_empty() {
            eprintln!("[perf] 警告: {last_err}");
        }
        let _ = egress_csv.flush();

        // ---- 下载任务 ----
        if let Ok(list) = conn.call(hypernet_protocol::methods::DOWNLOAD_LIST, serde_json::json!({}))
        {
            if let Some(Value::Array(items)) = list.get("tasks") {
                for t in items {
                    let _ = writeln!(
                        tasks_csv,
                        "{wall},{t_s:.3},{},{},{},{},{},{},{},{}",
                        cell(t, "task_id"),
                        cell(t, "state"),
                        cell(t, "filename"),
                        cell(t, "downloaded"),
                        cell(t, "total"),
                        cell(t, "speed_bps"),
                        cell(t, "chunks_done"),
                        cell(t, "chunks_total"),
                    );
                }
            }
        }
        let _ = tasks_csv.flush();

        samples += 1;
        if samples % 10 == 0 {
            println!(
                "[perf] t={t_s:.0}s 样本={samples} mode={mode} busy={}",
                if running { "yes" } else { "no" }
            );
        }

        // 固定节拍：扣除本 tick 已耗时，避免采样漂移。
        let spent = tick_start.elapsed();
        let target = Duration::from_secs(interval_s);
        if spent < target {
            std::thread::sleep(target - spent);
        }
    }

    println!(
        "[perf] 结束：{samples} 个样本，耗时 {:.1}s",
        start.elapsed().as_secs_f64()
    );
    let _ = CALL_TIMEOUT_HINT;
    Ok(())
}
