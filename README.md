# HyperNet

**Windows 多网卡带宽聚合加速工具** —— 把有线 LAN、Wi-Fi、手机热点等多条物理链路的带宽叠加起来，为浏览器大文件下载与 Steam / WeGame 游戏更新提速。

> 平台：Windows 10 / 11 · 当前版本：v4.82 · 许可：Apache-2.0
>
> 一句话理解：当你的电脑同时连着网线和 Wi-Fi 时，HyperNet 让这两条链路**一起**为同一个下载/更新干活，而不是只走其中一条。

---

## 目录

- [它能做什么](#它能做什么)
- [快速开始](#快速开始)
- [工作原理概览](#工作原理概览)
- [两种加速入口](#两种加速入口)
- [核心特性](#核心特性)
- [系统架构](#系统架构)
- [核心技术原理](#核心技术原理)
- [从源码构建](#从源码构建)
- [项目结构](#项目结构)
- [配置说明](#配置说明)
- [已知边界](#已知边界)
- [术语表](#术语表)
- [源码导航](#源码导航)
- [许可](#许可)

---

## 它能做什么

单条宽带的带宽有限。HyperNet 让你同时接入多条物理链路，把它们的可用带宽叠加，从而获得高于单卡的速度。

- **浏览器大文件下载**：Chrome / Edge 安装扩展后，超过阈值（默认 100 MiB）的下载由 HyperNet 接管，自动切块并分发到多条链路并行下载。
- **游戏平台更新**：通过 TUN 全局分流，让 Steam / WeGame 等不走浏览器下载通道的程序也享受多链路聚合。
- **应用级流量统计**：在界面上查看每个进程的连接数、加速状态和实时速率，知道谁在用加速。

典型收益场景：LAN + 手机热点聚合、双网卡环境、下载站单连接限速但多连接可叠加的站点。

### 能力边界（先说清楚）

- 仅支持 **Windows 10 / 11**，且为 IPv4 聚合。
- 已实现：TCP + UDP 转发、Range 分块下载、系统代理入口、TUN 全局分流、应用级统计、链路健康管理与自动权重。
- 未实现：IPv6 聚合、ICMP 聚合、代理侧认证/连接池/缓存（设计为受系统权限保护的本地可信通道）。

---

## 快速开始

### 1. 安装

运行安装包 `HyperNet-0.1.0-v4.82-setup.exe`（Inno Setup 制作）。安装过程会依次：

1. 注册并启动 `HyperNetCore` Windows 服务；
2. 注册浏览器原生消息主机（Native Messaging host），并自动发现 Chrome / Edge 中已加载扩展的 ID；
3. 在开始菜单和桌面创建快捷方式。

> 安装会以管理员权限注册系统服务。E2（TUN 全局分流）模式运行时也需要管理员权限；E1（系统代理）模式和链路开关则不需要。

### 2. 给浏览器安装扩展

1. 打开 `chrome://extensions`（Edge 为 `edge://extensions`），开启「开发者模式」；
2. 选择「加载已解压的扩展程序」，指向安装目录下的 `extension` 文件夹；
3. 扩展名为「HyperNet 下载接管」。安装程序已同步好原生消息主机，扩展即可与本地 Core 通信。

> 未打包扩展的 ID 由扩展所在目录的绝对路径决定。如果你移动了扩展目录，重新运行安装程序（或 `register-native-host.ps1 -SyncPath`）即可自动同步新 ID。

### 3. 使用

1. 打开 HyperNet 桌面程序，在「设置」里确认要参与的链路（网卡）已勾选；
2. 选择加速入口：
   - 只想加速浏览器下载：用**链路开关**准备好出口池即可，或启用 E1 系统代理；
   - 想让游戏平台等所有程序都走聚合：启用 **E2 TUN**（管理员权限）；
3. 在浏览器里正常下载文件。超过阈值的下载会被自动接管，在「下载接管」页可以看到每个任务的速度、进度以及各链路的贡献；
4. 在「总览」页查看实时聚合速率与今日流量，在「应用加速」页查看各进程的加速状态。

> 如果某次下载显示为「**直连未加速**」，说明当时没有可用的链路出口（例如数据面未启动，或所选链路都不健康）。此时文件仍会正常下载，只是没有走聚合，也不会计入加速统计。

---

## 工作原理概览

HyperNet 由四个可执行体协作完成，核心是运行在系统服务中的 **Core**：

```
                       ┌──────────────────────────────────────────┐
                       │  桌面 UI  (Tauri 2 + WebView2, Rust/TS)  │
                       │  crates/hypernet-app  +  ui/             │
                       └───────────────┬──────────────────────────┘
                                       │ Tauri command
                                       ▼
   ┌──────────────────────────────────────────────────────────────────────────┐
   │  Core 服务 (hypernet-core.exe, Windows Service / 提权控制台)            │
   │  · 命名管道 RPC  \\.\pipe\hypernet-core  (两阶段认证 + DACL)            │
   │  · 内置出口分流代理 (SOCKS5 + HTTP 同端口, SWRR 调度)                   │
   │  · 下载引擎 (Range 分块; 每出口 reqwest 连接池, 多链路聚合)             │
   │  · 数据面入口: E1 系统代理 / E2 TUN(tun2socks + Wintun + /1 路由)       │
   └────▲───────────────────────────▲────────────────────────────────────────┘
        │ 命名管道 (download.* RPC) │ 命名管道 (任务/状态查询)
        │                          │
   ┌────┴──────────────┐     ┌──────┴────────────────────────────┐
   │ Bridge           │     │ MV3 浏览器扩展 (Chrome / Edge)     │
   │ hypernet-bridge  │◄───►│ extension/                        │
   │ Native Messaging │stdio│ 两阶段接管: probeSize → takeOver   │
   └──────────────────┘     └───────────────────────────────────┘
```

**三条可并存的数据通路**（理解界面统计口径的关键）：

1. **代理吞吐**：普通应用流量经内置 SOCKS5/HTTP 代理转发 —— 「应用加速」页的数据源。
2. **接管下载**：扩展接管的 HTTP 下载，每块绑定不同出口 IP 直连（优先 reqwest 连接池，失败回退 curl），**不经过代理** —— 「下载接管」页的数据源。
3. **TUN 全局分流**：tun2socks 把整机流量交给代理 —— 记在 TUN / tun2socks 名下。

这三条通路相互独立，界面上的统计也分别来源，不要混为一谈。

---

## 两种加速入口

两种入口**共用同一个内置代理池与调度器**，差别只在「流量怎么进来」：

| 入口 | 做法 | 是否需要管理员 | 适用场景 |
|---|---|---|---|
| **E1 系统代理** | 启动内置代理监听本地端口；由 UI 决定是否写入系统代理设置。不改路由 | 否 | 只加速走系统代理的程序 / 浏览器 |
| **E2 TUN** | 启动 tun2socks + Wintun 虚拟网卡，配 `/1` 路由把整机流量导向代理 | 是 | 游戏平台等所有程序的全局加速 |

**E2 的安全设计**：装 `/1` 路由前必须先做一次真实的 SOCKS5 CONNECT 健康检查，确认代理确实能把流量送出去，否则拒绝装路由以免断网。停止时严格「先回滚路由/IP，再结束 tun2socks」，避免留下指向已消失适配器的路由。

---

## 核心特性

- **双层出口绑定**：每个连接既 `bind(网卡 IPv4)` 又设置 `IP_UNICAST_IF`，确保流量真正从指定物理网卡出去，即使在 TUN `/1` 路由存在时也不会形成环路。
- **平滑加权轮转（SWRR）**：按链路权重与繁忙度分配连接，随机起点打破平局，避免多条链路同时涌向同一出口。
- **链路健康冷却 + 主动探测**：只有链路级失败（超时、网络不可达等）才计入，连续失败后临时冷却并用轻量探测探活，恢复后自动回归。
- **自动权重**：根据滑动窗口吞吐估算每条链路容量，动态调整权重；吞吐异常时回退到均分。
- **Range 分块下载**：把大文件切成多个块并行下载，支持工作窃取与尾块竞速，按出口绑定，失败自动换链路重试。
- **多链路连接复用**：每个出口一个 reqwest Client（keep-alive 复用 TCP/TLS），各出口独立从 4 条连接起步、按实测增益爬升到 8，吞吐塌陷或 CDN 惩罚多连接时单独回退；分块从共享队列竞争领取并为每条链路预分配首块，带完整 Referer / Cookie / UA 上下文。
- **两阶段接管**：扩展先探测确认 Core 能接住下载，才取消浏览器原生副本；任一步失败都会交回浏览器原生下载，**文件不会丢**。
- **进程级权限隔离**：下载 RPC 以调用者身份解析其下载目录，保证只能写入用户自己的目录，防止任意目录写入。

---

## 系统架构

### 四个可执行体

| 可执行体 | 角色 | 权限 |
|---|---|---|
| `hypernet-app.exe` | Tauri 桌面 UI，纯客户端 | 普通用户；关闭它不影响 Core |
| `hypernet-core.exe` | 核心服务，持有代理池/下载引擎/数据面 | Windows 服务（SYSTEM）或提权控制台 |
| `hypernet-bridge.exe` | Native Messaging host，扩展 ↔ Core 的翻译层 | 普通用户（浏览器启动） |
| `tun2socks.exe` | E2 数据面子进程，读写 TUN 适配器 | 由 Core 提权启动 |

### 技术栈

| 层次 | 技术 |
|---|---|
| 桌面 UI | Tauri 2 + WebView2，前端 TypeScript + Vite，原生 DOM |
| 服务 / Core | Rust（edition 2021）、Windows Service、手写 Win32 FFI |
| IPC | Windows 命名管道，JSONL 一帧一行，两阶段认证 + DACL |
| 协议 | Rust serde 定义的唯一真源（SSOT） |
| 网络数据面 | 自研 SOCKS5（RFC 1928）+ HTTP CONNECT 代理，同端口 |
| 下载 | 每出口 reqwest 连接池（多链路聚合，失败回退 curl），Range 分块 + 工作窃取 + 尾块竞速 |
| 浏览器扩展 | MV3 Service Worker（TS 编译为 JS） |
| 扩展 ↔ 本地 | Chrome Native Messaging（4 字节小端长度前缀 + JSON） |
| 安装 / 运维 | Inno Setup 6 + PowerShell 5.1 脚本 |

### 工作台（Workspace）各 crate 职责

仓库是一个包含 12 个成员的 Rust workspace：

| crate | 职责 |
|---|---|
| `hypernet-protocol` | 协议唯一真源：方法名、载荷、错误码、能力、帧大小 |
| `hypernet-config` | 配置加载（文件 + 环境变量覆盖） |
| `hypernet-nics` | 网卡枚举、IPv4 路由表、`IP_UNICAST_IF`、Wintun、GUID |
| `hypernet-proxy` | 出口池 + SOCKS5/HTTP 代理 + 调度器 + 记账 |
| `hypernet-downloader` | Range 分块、连接复用 fastpath、curl 回退、完整性校验、窗口、尾块竞速 |
| `hypernet-core` | 服务主体：IPC server、数据面、下载编排、应用统计、策略 |
| `hypernet-bridge` | Native Messaging host：扩展消息 ↔ Core RPC 映射 |
| `hypernet-ipc-auth` | 客户端侧服务端身份认证（管道服务端 PID/映像/哈希校验） |
| `hypernet-app` | Tauri 桌面桥 + WebView UI |
| `hypernet-probe-*` / `hypernet-proxy-probe` | 早期验证用独立探针进程（保留） |

---

## 核心技术原理

### 协议：唯一真源与 additive 演进

`hypernet-protocol` 是所有跨进程契约的唯一定义处，遵循 **additive 演进纪律**：已有字段永不改名、改类型或改语义，只增不改。

- **方法名**：`engine.{hello,auth,ping,status,shutdown}`、`engine.tunnel.{start,stop,status}`、`engine.proxy.{start,stop,status}`、`download.{probe,start,cancel,status,list}`、`app.stats`、`diagnostic.run`。
- **扩展消息**：扩展 → Bridge 为 `probeSize / takeOver / queryStatus / cancel`；Bridge → 扩展为 `size / accepted / rejected / progress / completed / failed`。
- **错误码**：`invalid_request`、`unauthorized`、`security_policy_rejected`、`handoff_expired`、`start_failed`、`no_healthy_egress` 等。

### IPC 安全模型

- **管道**：`\\.\pipe\hypernet-core`，拒绝远端客户端，一连接一线程，握手与会话都有超时。
- **DACL**：安装时把安装者 SID 写入 `install.sid`，服务模式只授予该系统用户；SID 缺失时不放宽到所有交互用户（fail-closed）。
- **两阶段认证**：连接后必须先 `engine.hello`（拿到 session_id 与一次性 challenge）→ `engine.auth`（回传 challenge），才允许调用其他方法，并用客户端 PID 做身份校验。
- **身份模拟**：下载 RPC 以调用者身份（impersonation）解析其下载目录，作为写盘边界。
- **帧长上限**：Core 侧 64 KiB，Bridge / Native Messaging 侧 1 MiB。

### 出口分流代理

这是整个项目的网络核心（`hypernet-proxy`）：

- **同端口协议识别**：首字节 peek，`0x05` 判为 SOCKS5，其余判为 HTTP CONNECT。
- **SWRR 调度**：`effective = weight / (1 + busy)`，累加后取最大者，随机起点打破平局；健康出口优先于冷却出口，冷却恢复时计数归零防突发。
- **健康冷却**：只有链路级失败（超时、`10051` 网络不可达、`10065` 主机不可达、`10049` 地址不可用）才计入；连接被拒绝/重置视为目标服务器问题，不误伤链路。连续失败后指数退避冷却。
- **主动探测**：冷却中的出口用绑定源 IP 的轻量 TCP 连接探公共 DNS（3s 超时），成功即提前解除冷却，把恢复试探成本从用户流量转移到空转探测。
- **自动权重**：每 5s 用滑动窗口吞吐估容量，按「一半均分保底 + 一半按速率」混合算目标权重，单步封顶，吞吐异常回退均分。
- **应用记账**：按 `(PID, 进程创建时间)` 记账防止 PID 复用错归属。口径是「走了代理 = 被加速，没走 = 直连」。

### 下载引擎

`hypernet-downloader` 负责接管后的实际传输：

- **探测**：Core 先发 `GET Range 0-1023` 用真实 206 验证 Range 能力（部分服务器只在 GET 上返回 `Accept-Ranges`），失败回退 HEAD；探测结果含最终 URL、大小、校验器与一次性 `handoffToken`。
- **分块计划**：目标块数约等于并发上限 × 2，块大小限制在 1–16 MiB；无 Content-Length、不支持 Range、文件过小等情况降级单流。
- **并发与绑定**：每出口并发上限 8，**总并发 = 每出口 × 出口数**（否则多出口只是重排固定连接，吞吐不变）。每块通过 reqwest `local_address`（等价 curl `--interface <出口IP>`）绑定出口；多出口时每个 IP 一个 Client 连接池，块从共享队列竞争领取。连接级失败连续 3 次的出口被剔除，未完成块转交健康链路；整条连接复用路径异常时回退 curl。
- **进度与收尾**：按 `(出口IP, 块字节)` 实时写入每出口贡献字节，作为聚合加速的直接证据；完成走尾块竞速与原子发布，避免半成品被当作成品。
- **curl 细节**：强制 `Accept-Encoding: identity`（否则自动解压会让 Range 字节偏移错位）、按上下文带 Referer、Cookie 按域名过滤、使用通用浏览器 UA。

### 浏览器扩展两阶段接管

借鉴同类工具的接管思想，但使用 **Native Messaging 而非本地 HTTP 桥**（因为 HyperNet 要求 `allowed_origins` 精确匹配）：

1. `onDeterminingFilename` 挂起另存为对话框；
2. 先探测大小 + 拿到 `handoffToken`（Core 不可用时降级浏览器 HEAD，都拿不到则放行）；
3. 阈值判定（默认 100 MiB）；
4. **安全闸**：拿不到令牌时绝不取消浏览器副本，直接放行，防止「取消后没人接、文件丢失」；
5. 拿到令牌才取消浏览器副本 → 确认未完成 → 清除 → 带令牌接管；
6. 被拒绝（含所选链路不健康）或发送失败时回退浏览器原生下载，并带标记防死循环。

每个下载项有唯一 `requestId`，重入与重试复用同一 ID，Core 侧保证只建一个任务（幂等）。

### 链路健康与"拒绝静默降级"

如果数据面正在运行，但用户所选链路全部处于冷却状态，`download.start` 会直接返回 `no_healthy_egress` 拒绝接管，把下载交回浏览器——而不是静默回落到默认路由（那会让「只勾选了 WLAN」的用户其实偷偷走 LAN）。链路偏好用网卡 **GUID** 持久化，热点重连换 IP 后仍能保留用户的选择与颜色标识。

---

## 从源码构建

### 前置条件

- Rust 工具链（edition 2021）、Node.js + npm
- Windows 10/11 SDK（编译 Win32 FFI）
- Inno Setup 6（仅打包安装包时需要）
- `tun2socks.exe` 与 `wintun.dll`：由 `scripts/fetch-tun2socks.ps1` 拉取，不随源码入库

### 构建步骤

```powershell
# 1. 构建前端（产物内嵌到 Tauri 应用）
#    必须先进入 ui 目录再执行；从仓库根用 npm --prefix 调用会因
#    Windows 盘符大小写不一致触发 Vite html-inline-proxy 报错。
cd crates/hypernet-app/ui
npm run build
cd ../../..

# 2. 构建三个核心可执行体（release）
cargo build --release -p hypernet-app -p hypernet-core -p hypernet-bridge

# 3.（可选）拉取 tun2socks 与 wintun 到目标目录
powershell -File scripts/fetch-tun2socks.ps1

# 4.（可选）用 Inno Setup 打包安装包
#    SourceDir 指向上一步的 release 输出目录
iscc installer/hypernet.iss /DAppVersion=0.1.0-v4.82 /DSourceDir=<release 目录>
```

### 测试

```powershell
cargo test --workspace
```

当前 237 个测试用例通过。前端校验类型与打包时请 `cd crates/hypernet-app/ui && npm run build`（不要从仓库根用 `npm --prefix`，原因见上方构建步骤）。

> 注意：UI 以内嵌 `dist` 发布。修改 TypeScript 源码后必须重新构建前端再重新编译 exe，否则会出现「功能已更新、界面仍是旧数据」的情况。

---

## 项目结构

```
HyperNet/
├── crates/                    # Rust workspace（12 个成员）
│   ├── hypernet-protocol/     # 协议唯一真源
│   ├── hypernet-config/       # 配置加载
│   ├── hypernet-nics/         # 网卡/路由/Wintun
│   ├── hypernet-proxy/        # 出口池 + 代理 + 调度
│   ├── hypernet-downloader/   # 分块下载引擎
│   ├── hypernet-core/         # 服务主体
│   ├── hypernet-app/          # Tauri UI（含 ui/ 前端）
│   ├── hypernet-bridge/       # Native Messaging host
│   └── hypernet-probe-*       # 验证用探针
├── extension/                 # MV3 浏览器扩展（TS 源码 + js/ 产物）
├── installer/                 # Inno Setup 脚本
├── scripts/                   # PowerShell 运维/验证脚本
├── Design/                    # 字体与 UI 预览
└── build/                     # 本地构建/安装包输出（不入库）
```

---

## 配置说明

配置优先级从低到高：内置默认值 < 配置文件 < 环境变量。

- 配置文件：`%ProgramData%\HyperNet\config.json` 或 `%LOCALAPPDATA%\HyperNet\config.json`
- 环境变量：`HYPERNET_TUN_NAME` / `HYPERNET_TUN_IP` / `HYPERNET_PROXY_PORT` / `HYPERNET_IF_INDEXES`

默认值：TUN 名 `HyperNet`、TUN IP `10.99.0.1`、代理端口 `8080`。配置解析错误会记录并写日志，不会静默忽略。

---

## 已知边界

- **链路"假在线"**：某些手机热点已连接、有 IP 与默认路由，但 TCP 数据通道实际不通。HyperNet 的健康探测会正确识别并冷却这类链路，不会把它计入聚合——这属于链路本身的问题，不是程序缺陷。
- **IPv4 only**：不支持 IPv6 聚合；UDP 路径下带域名目标会被显式拒绝（DNS 解析本身走 UDP，会绕回自身）。
- **Windows only**：大量 Win32 FFI 手写绑定，仅支持 Windows 10/11。
- **虚拟网卡不计数**：虚拟 TUN 适配器不是物理链路，不计入聚合路数；速率按真实来源相加。

---

## 术语表

| 术语 | 含义 |
|---|---|
| 出口 / Egress | 一条可作为流量源地址的物理网卡 |
| 出口池 EgressPool | 由若干启用网卡组成、带调度与健康管理的选择器 |
| SWRR | Smooth Weighted Round-Robin，平滑加权轮转 |
| busy | 出口当前活跃连接数，用于软抑制 |
| 冷却 cooldown | 出口连续链路级失败后被临时排除的状态 |
| handoffToken | Core 探测签发、短时间有效、绑定 URL 的一次性接管令牌 |
| 两阶段接管 | 先探测确认 Core 能接住，再取消浏览器副本 |
| E1 / E2 | 系统代理入口 / TUN 全局分流入口 |
| `/1` 路由 | 覆盖 `0.0.0.0/128.0.0.0` 的"近乎默认"路由，让整机流量进 TUN |
| tun2socks | 把 TUN 收到的 IP 包转成 SOCKS5 连接的独立进程 |
| 直连未加速 | 走系统默认路由、无链路归属证据的任务，不计入加速统计 |

---

## 源码导航

| 想理解什么 | 直接读 |
|---|---|
| 协议契约全貌 | `crates/hypernet-protocol/src/lib.rs` |
| 两阶段认证与 DACL | `crates/hypernet-core/src/ipc/{pipe,server}.rs` |
| 下载 RPC 完整校验链 | `crates/hypernet-core/src/ipc/server.rs` 中 `DOWNLOAD_START` |
| 出口双层绑定与健康判定 | `crates/hypernet-proxy/src/egress.rs` |
| 调度算法 | `crates/hypernet-proxy/src/scheduler.rs` |
| TUN 启停与回滚 | `crates/hypernet-core/src/tunnel.rs` |
| 下载任务引擎 | `crates/hypernet-downloader/src/engine.rs` |
| 扩展接管决策 | `extension/src/service_worker.ts` |
| 扩展 ↔ Core 映射 | `crates/hypernet-bridge/src/` |
| 扩展 ID 发现 | `scripts/register-native-host.ps1` |
| UI 数据源与入口状态 | `crates/hypernet-app/ui/src/lib/datasource.ts`、`entry.ts` |
| 安装包顺序 | `installer/hypernet.iss` 的 `[Run]` / `[UninstallRun]` |

---

## 许可

本项目采用 **Apache License 2.0** 开源，可自由使用、修改与商用分发。完整条款见仓库根目录 [`LICENSE`](LICENSE)。

要点：

- **宽松**：允许商业使用、修改、闭源二次分发与再授权，只需保留版权与许可声明、对修改文件标注变更；
- **专利授权**：第 3 条提供明确的专利授予与专利报复条款——对本项目涉及的 QUIC 传输、路径调度、网络过滤与安全机制等专利密集领域，比 MIT 多一层防御；
- **商标**：许可不授予使用 HyperNet 名称与商标的权利（第 6 条）；
- **无担保**：按 "AS IS" 提供，无明示或默示担保（第 7、8 条）。

第三方依赖的许可证（tokio / serde / quinn / tauri 等）各自遵循其原始许可，绝大多数为 MIT / Apache-2.0 / ISC；项目未引入任何 GPL / AGPL 组件。`crates/hypernet-mpt` 为独立原型 crate，同样适用本许可。

---

*HyperNet —— 让每一条链路都为你的下载出力。*
