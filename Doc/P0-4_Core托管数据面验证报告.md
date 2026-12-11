# P0-4 Core 托管数据面验证报告

- 版本：v1.0
- 日期：2026-12-09
- 阶段：P0-4（验证代码 → 产品组件：Core 托管 tun2socks 生命周期）
- 结论：**实测闭环**——服务模式（LocalSystem）下，通过 RPC 启停数据面，DNS + TCP 经隧道工作，停止后无残留；崩溃自愈机制就位

---

## 1. 本阶段要回答的问题

P0-3 的端到端验证是**脚本编排**的：手动起代理、手动起 tun2socks、手动 attach。产品不能靠脚本。P0-4 要回答：

1. **Core（SYSTEM 服务）能否托管整个数据面生命周期**——从 RPC 一句话到"网通了"，停止时干净回滚？
2. **tun2socks 崩溃时会不会把用户断在网上**——自愈机制是否真实存在？
3. 验证代码如何收敛为产品组件而不重写？

---

## 2. 架构：验证代码的三步收敛

### 2.1 代理库化（`hypernet-proxy` crate）

P0-3 的代理逻辑（`EgressPool` / SOCKS5 / HTTP CONNECT）从 probe 二进制抽成库：

```
hypernet-proxy（库）
  ├─ egress.rs     EgressPool：轮询出口池，TCP/UDP 双层绑定（bind 源 IP + IP_UNICAST_IF）
  ├─ socks5.rs     RFC 1928：CONNECT + UDP ASSOCIATE
  └─ http.rs       HTTP CONNECT

hypernet-proxy-probe（薄封装）  ← 保留独立验证能力
hypernet-core（内嵌线程）       ← 产品形态，少一层 IPC
```

同一端口按首字节 `0x05` 自动识别协议——浏览器系统代理与 tun2socks 共用一个入口。

### 2.2 Core 内置代理

代理作为**线程**跑在 Core 进程内，`tunnel.start` 时启动（幂等：同端口已监听则复用），跨 start/stop 保留。这比独立代理进程少一层 IPC，且生命周期天然与 Core 一致。

### 2.3 `TunnelManager`（`hypernet-core/src/tunnel.rs`）

数据面生命周期的唯一入口：

```
start(cfg):
  1. 占位防并发（已在运行则拒绝）
  2. ensure_proxy（幂等）
  3. 启动 tun2socks 子进程（SYSTEM 权限），stderr 接进 Core 日志
  4. 轮询等适配器出现（60s，超时列出 Wintun 候选辅助排查）
  5. 配 IP → wait_ipv4_preferred（DAD）→ /1 路由
     任何一步失败：回收已完成步骤 + 杀子进程
  6. 启动监控线程

stop():
  1. stop_requested = true
  2. 回滚网络配置（此时适配器还活着，删得干净）
  3. kill tun2socks + wait
  4. 状态复位（代理保留复用）

watcher（监控线程）:
  每秒 try_wait；子进程意外退出（非 stop 触发）
  → 自动回滚网络 → 标记 error
```

**为什么 watcher 存在**：tun2socks 崩溃时适配器随之销毁——若 `/1` 路由还指着它，全机流量导向不存在的接口，**用户立刻断网**。回滚是幂等的，重复调用安全。

---

## 3. RPC 与 CLI

| 方法 | 说明 |
|---|---|
| `engine.tunnel.start` | 参数：tun_name / tun_ip / if_indices / proxy_port / tun2socks_path（可选） |
| `engine.tunnel.stop` | 无参数；返回停止后状态 |
| `engine.tunnel.status` | 无参数；只读快照 |

CLI：`--tunnel-start [tun2socks路径]`、`--tunnel-stop`、`--tunnel-status`（默认参数与 P0-3 验证一致，出口池可用 `HYPERNET_IF_INDEXES` 覆盖）。

`Capabilities` 更新：`udp / proxy_entry / tun_entry` 打开（均有实测依据）。

**一个环境事实**：服务以 LocalSystem 运行，`%USERPROFILE%` 指向 `systemprofile`——服务模式下必须显式传 tun2socks 路径。产品阶段由安装器把 `tun2socks.exe + wintun.dll` 固定到产品目录后自然解决。

---

## 4. 实测结果（服务模式，LocalSystem）

```
$ --tunnel-start "C:\Users\BlueSky\go\bin\tun2socks.exe"
[OK] { "running": true, "if_index": 53, "tun2socks_pid": 14624, "proxy_port": 8080 }

$ curl.exe --noproxy "*" http://ip.3322.net
223.160.134.103                       ← DNS 走隧道（UDP），TCP 走隧道

$ --tunnel-stop
[OK] { "running": false, "if_index": null, "tun2socks_pid": null }

$ route print -4 | findstr "128.0.0.0"    → 无残留
$ Get-NetAdapter | Where-Object Name -like "HyperNet*"  → 无残留
```

服务端日志（`%ProgramData%\HyperNet\logs\core.log`）记录了完整链路，**包括 tun2socks 自己的输出**（`[tun2socks]` 前缀）：

```
启动 tun2socks: C:\Users\BlueSky\go\bin\tun2socks.exe
[tun2socks] Using existing driver 0.14
[tun2socks] Creating adapter
适配器 HyperNet 已出现 IfIndex=53（等待 329ms）
IPv4 10.99.0.1 已就绪（DAD 完成）
路由 0.0.0.0/1 via 0.0.0.0 luid=0x0035008000000000 已添加
数据面已启动 tun=HyperNet IfIndex=53 tun2socks_pid=14624 代理=127.0.0.1:8080
```

值得注意：`Removed orphaned adapter "HyperNet 1"`——tun2socks 自动清理了此前异常退出遗留的孤儿适配器，TUN 生命周期在异常场景下也能自愈。

---

## 5. 两个实测才暴露的 bug

### 5.1 `--tunnel-start` 路径参数永远丢失

`main()` 的 `args` 是 `skip(1)` 后的，而新插的分支按"未 skip"的惯性写了 `args.get(2)`——显式路径永远是 `None`。

**为什么它没被立刻发现**：`--tunnel-stop` / `--tunnel-status` 不带参数，索引错误对它们无感，功能链路全部正常——只有带参数的分支悄悄丢数据。

**教训**：往已有 `match` 里插分支时，先确认该 `match` 的 `args` 约定；带参数的分支要用带参数的用例验一遍。

### 5.2 `stop()` 同线程自死锁（std::sync::Mutex 不可重入）

```
let mut g = self.inner.state.lock().unwrap();   // 拿锁
g.phase = Phase::Stopped;
...
logging::info("数据面已停止");
Ok(self.status())                               // ← status() 再拿同一把锁 → 永久自死锁
```

症状极具迷惑性：**服务端 1 秒内完成了全部停止动作**（IP 撤销、路由删除、进程终止、无残留），CLI 却永远收不到响应。诊断依赖三层日志交叉：客户端分步输出（卡在"已发送，等待响应…"）、服务端 `tunnel.stop: 执行完成` 缺席、日志尾部无"会话结束"——三者合围出死锁点。

`start()` 用了块作用域所以没触发——**同一模式一处对一处错**。修复后把警告写进了代码注释。

**附带教训**：诊断日志的 `replace` 锚点在 `smoke_test` 里也出现过，导致误插两处编译错误——脚本化修改代码后必须编译验证，不能只看脚本输出。

---

## 6. 遗留与下一步

| 项 | 状态 | 说明 |
|---|---|---|
| tun2socks 崩溃自愈 | 🟡 代码就绪未实测 | watcher 逻辑已实现，需人为 kill tun2socks 验证回滚 |
| Core 崩溃时的数据面清理 | ⬜ 未做 | Core 自己崩溃时 tun2socks 变孤儿（tun2socks 会清理适配器，但路由依赖系统自愈）|
| 出口池配置 | 🟡 CLI 参数 | UI 接入后改为持久化配置 |
| 调度策略 | ⬜ 轮询 | `(busy+1)/weight` 加权 + 饱和检测未接 |
| UI 接真实数据 | ⬜ IpcSource | UI 骨架已有 DataSource 接口 |
| 下载接管 / Steam | ⬜ P1 | E1/E2 入口已具备 |

---

## 7. 判定

**P0-4 通过。** "验证代码 → 产品组件"的收敛完成：

- 服务模式下 RPC 一句话启停数据面，实测无残留
- 代理从独立进程收敛为 Core 内嵌线程，tun2socks 保持独立进程（Go/Rust 边界清晰）
- 崩溃自愈机制就位
- 全部代码 workspace 零警告

**P0 全阶段（P0-0 ~ P0-4）至此完成。** 下一步进入 P1：产品功能实现（下载接管、Steam 加速、浏览器扩展、UI 接真实数据），地基已全部就位。
