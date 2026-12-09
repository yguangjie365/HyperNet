# HyPerNet 开发方案（需求基线 v1.4）

- 版本：v1.4（第四轮评审修订，技术栈已确认 Rust + Tauri 2）
- 日期：2026-12-09
- 状态：设计修订完成，待三项待确认事项收敛后进入编码
- 项目根目录：`D:\MyProject\Rust\HyPerNet`
- 参考源码：`SourceCode\`（HypoMux / net-merge / plexo，只读参考，不修改）

---

## 1. 需求基线

### 1.1 平台范围

仅 Windows 10 / 11。不考虑 macOS、Linux、Android。因此可深度绑定 Windows 特有原语：`Wintun`、`WFP`、`IP_UNICAST_IF`、`socket.bind()`、系统代理。

### 1.2 场景一：浏览器下载（Edge / Chrome 等 Chromium 内核）

由浏览器扩展监听下载事件，按文件大小分流：

| 文件大小 | 处理方式 | 聚合机制 |
|---|---|---|
| < 100 MB | 放行给浏览器自带下载管理器；引导用户开启 Parallel downloading 实验特性 | 本项目仅做连接级出口调度，不接管文件 |
| ≥ 100 MB | 取消浏览器原生下载，由本项目接管 | Range 分块 + 多网卡并行下载 |

### 1.3 场景二：游戏平台（Steam / WeGame 等）

仅提供连接级加速，**不接管下载、不改变客户端下载逻辑**。这些平台本身即支持多连接，天然适配按连接调度。通过进程级规则将其流量纳入聚合池。

### 1.4 界面

必须具备可操作、可显示实时状态的图形界面。

### 1.5 工程约定

- 所有开发文件置于 `D:\MyProject\Rust\HyPerNet` 下。
- `SourceCode\` 为三个参考项目源码，只读，不纳入本项目开发改动。
- 所有代码变更纳入本地 Git 记录，采用小粒度、语义化提交。

---

## 2. 核心约束与关键结论

### 2.1 不可突破的物理约束

标准 TCP 连接一旦建立便绑定单一源 IP 与单一路径。在无服务器/运营商配合时，**单条 TCP 连接无法拆分到多条物理链路**。所有收益均来自"多个独立连接的总吞吐叠加"。这一约束决定了：

- 浏览器 < 100 MB 的小文件若只有单连接，本项目的连接级调度无法加速它；
- Steam / WeGame 因本身即多连接，是天然受益场景；
- ≥ 100 MB 的大文件必须自行拆分为多个 Range 连接才能聚合。

### 2.2 浏览器场景：解耦"产品阈值"与"浏览器运行时事实"

**v1.1 事实修正**：v1.0 所称"Chromium 并行下载阈值约 50 MB"缺乏源码依据，已撤回。Chromium 的实际触发条件是多重判定：文件大小下限、strong validator（ETag 或 Last-Modified）、`Accept-Ranges`、已知 `Content-Length`、GET over HTTP/HTTPS（不走 HTTP/1.0 或 QUIC 路径）。源码中 `kMinFileSizeParallelDownload` 的默认值据评审为 2 MiB（2097152 字节），但此数值可能随版本与 Finch 实验变化；**本设计不硬编码任何浏览器侧阈值**。

**两个阈值必须解耦**：

- **100 MB 是本产品的接管阈值**（产品决策，固定且可配置）；
- **浏览器并行下载的启用阈值是运行时事实**（由浏览器版本、Finch 配置与服务器响应共同决定）。

因此不再划分"50 MB 以下无收益"的静态三段表，改为：

| 文件大小 | 本项目行为 | 并行下载是否生效 |
|---|---|---|
| < 100 MB | 放行给浏览器下载管理器，仅做连接级调度 | 由浏览器运行时判定，本项目不假设。v1.3 修正：`chrome.privacy` 不暴露并行下载实验标志，改为扩展侧观察 `downloads` 事件特征推断；若无法可靠推断，**仅展示实测连接数，不做启用/未启用的二元断言** |
| ≥ 100 MB | 取消原生下载，由本项目 Range 分块引擎接管 | 本项目自己决定分块，与浏览器无关 |

**产品含义**：界面不得宣称某个固定字节数以下"必然无收益"，只展示实测连接数与聚合速率。`Parallel downloading` 引导仍保留，但其价值区间由实测决定，不在文档中预设。

---

## 3. 浏览器场景详细设计

### 3.1 分流决策时序（关键难点）

`chrome.downloads.onCreated` 触发时，`DownloadItem.totalBytes` 通常为 -1（未知）。因此不能在该事件里直接判断 100 MB 阈值。推荐方案：

1. `onCreated` 拿到 `url`、`filename`、`referrer`；
2. 扩展发起 `HEAD` 请求读取 `Content-Length`（需 host 权限，可避开 CORS 限制）；**v1.4 关键修正**：`chrome.permissions.request()` 必须在用户手势上下文中调用（已核实官方文档），`downloads.onCreated` 是异步事件回调、无用户手势，动态申请会被拒绝且不弹提示。因此 host 权限的获取走"安装/首次启用引导页一次性请求"，**不能依赖 `onCreated` 回调内无感申请**；详见 §3.2；
3. 若 `HEAD` 不可用（无权限、拒绝或无长度），降级为监听 `onChanged` 等待 `totalBytes > 0`，并如实提示用户授权域名可获得更精确预探测；
4. 决策：
   - `< 100 MB`：`downloads.cancel()` 不调用，放行浏览器；引导 Parallel downloading；
   - `≥ 100 MB`：`downloads.cancel(id)` 取消原生下载，进入接管流程；
5. 若走降级路径且文件已开始下载，取消后从 0 重新下载，对 ≥100 MB 文件可接受。

**P2 真机验证项**：测试无用户手势的 `onCreated` 回调中调用 `chrome.permissions.request` 的实际表现。若确不可用，主路径固定为引导页一次性授权 + `onChanged` 降级。

### 3.2 扩展侧职责

**权限模型（v1.4 修正）**：由"静态全量申请"改为"引导页一次性申请 + 运行时降级"，核心约束是 **MV3 `chrome.permissions.request()` 必须有用户手势**。

- 静态权限仅声明 `downloads`、`nativeMessaging`。
- **主路径**：在安装/首次启用引导页（有用户点击手势）一次性请求常用下载域名与 `cookies` 权限，不再静态声明 `<all_urls>`。
- **不采用**"`onCreated` 回调内动态申请 host 权限"作为主路径——该异步回调无用户手势，请求会被拒绝且不弹提示（已核实官方文档）。保留为 P2 实验性分支，须真机验证。
- **降级路径**：HEAD 探测因权限不足失败时，回退到 `onChanged` 监听 `totalBytes`，并提示用户可在扩展选项页补充授权域名。
- 监听 `downloads.onCreated` / `onChanged` / `onCompleted`；仅在需要传认证态时读取该 URL 的 Cookie。
- 通过 `chrome.runtime.connectNative('com.hypernet.bridge')` 与本地桥接程序通信。
- `allowed_origins` 精确到扩展 ID，不使用通配。
- 提供选项页：阈值配置（默认 100 MB）、接管开关、Parallel downloading 引导（一键跳转 `chrome://flags`）。**不声明并行是否生效**——`chrome.privacy` 无此 API；通过 `downloads.onCreated` 并发项数量或 `onChanged` 的 `bytesReceived` 增速特征推断，无法可靠推断时仅展示实测连接数。

**理由**：HEAD 探测需要访问任意下载来源域名，声明 `<all_urls>` 会显著增加商店审核阻力与攻击面；动态申请把权限获取推迟到真实需求出现时。

### 3.3 Native Messaging 桥接

- Chrome 注册位置：`HKCU\Software\Google\Chrome\NativeMessagingHosts\com.hypernet.bridge`
- Edge 注册位置：`HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.hypernet.bridge`
- Manifest 指定桥接可执行文件路径与 `allowed_origins`。
- 消息协议（JSON，stdin/stdout，UTF-8，4 字节小端长度前缀）：
  - `START_DOWNLOAD`：`{url, filename, totalBytes, cookies, headers, targetDir}`
  - `QUERY_STATUS`：`{taskId}`
  - `CANCEL_TASK`：`{taskId}`
- 桥接程序为薄层，仅做协议转换，把任务交给 Core 服务。

### 3.4 接管下载引擎（Plexo 式 + 服务器感知退避）

**v1.1 加固**：固定的 8/32 连接数改为"硬上限 + 按主机动态窗口"，分块大小改为按文件大小反推。

1. `HEAD` 探测 `Accept-Ranges`、最终大小、ETag / Last-Modified；不支持 Range 则降级为单流（如实提示）；
2. **按主机动态并发窗口**：首次对某主机发起下载时从 2–4 并发起步，连续收到 `206 Partial Content` 且无 `429` / `503` / 连接重置时逐步提升；出现限流信号立即回退并进入冷却。每卡 8 连接、全局 32 连接为**硬上限**，非起始值；
3. **分块大小动态计算**：目标分块数 ≈ 并发上限 × 2–3（为工作窃取留余量），分块大小 = `Content-Length / 目标分块数`，再 clamp 到 [1 MB, 8 MB]；小于 1 MB 的文件不切块；
4. 共享队列 + 工作窃取：空闲流领取下一块，快卡自然承担更多数据；
5. 尾块竞速：接近完成时空闲流下载同一慢块，先完成者胜出；
6. 磁盘预分配 + 按偏移写入，避免随机写放大；
7. 先写 `<target>.hypernet.part`，完成后原子重命名到浏览器默认下载目录，保持体验一致；
8. **断点续传一致性校验**：`.hypernet.part` 旁车文件记录分块完成位图、每块的 `Content-Range` start/end，以及初次下载的 ETag / Last-Modified 绑定。续传时若服务器返回的校验器与记录不一致，作废已下载分块并重新验证，不盲目拼接；
9. **可充当探针流量**：接管下载的 Range 请求是本项目可控流量，可用于调度器的探索性分配采样（见《详细设计》§调度器）。

### 3.5 与连接级调度的协同

接管引擎的每个 Range 请求是一个独立连接，由统一调度器按连接分配出口网卡，并做源地址绑定 + `IP_UNICAST_IF`。因此浏览器场景与游戏平台场景共用同一个调度核心，不重复造轮子。

---

## 4. 游戏平台加速设计（Steam / WeGame）

### 4.1 原则

只加速，不接管。不修改客户端下载逻辑、不替换其下载器、不触碰其文件校验。

### 4.2 实现路径

**v1.1 事实修正**：撤回"利用客户端遵循系统代理特性"作为并列方案——公开资料无可靠证据表明 Steam 的内容下载（SteamPipe/CDN）稳定遵循 Windows 系统代理，且该行为可能随客户端版本变化。

- **首选路径**：WFP 按进程可执行文件路径标记流量。P0 闭环前先用 `netstat` / ETW 实测 Steam 下载进程的目标 IP、端口段与协议，再据此确定 WFP 过滤器匹配维度（进程路径 + 目标端口段 + 协议），不从假设出发。
- **系统代理降级为补充**：仅当实测确认有效时启用，不作为设计前提。
- 为 Steam / WeGame 提供一键规则模板：进程路径、下载域名、专用权重、链路偏好、连接数上限；
- 界面提供"Steam 加速" / "WeGame 加速"开关，并显示该进程的实时吞吐与连接数。

### 4.3 为何不自研下载器

Steam / WeGame 客户端自带清单解析、分块校验与文件完整性检查。另起一套下载器会与这些机制冲突，且违背"只提供加速"的需求边界。

---

## 5. 系统架构

```
浏览器扩展 ──Native Messaging──> 桥接程序 ──┐
                                            ├─> 连接级调度核心 ─> 出口绑定 ─> 多网卡
Steam / WeGame 进程规则 ────────────────────┘         │
                                                      └─> 状态面板（GUI）
```

### 5.1 逻辑模块划分

| 模块 | 职责 |
|---|---|
| 流量捕获 | Wintun TUN + 两条 /1 路由；系统代理（HTTP/HTTPS/SOCKS5）入口 |
| 用户态协议栈 | tun2socks + gVisor，连接终结与重新拨号；MTU 9000 |
| 出口绑定 | `socket.bind()` + `IP_UNICAST_IF`，强制指定物理网卡 |
| 链路探测 | 3 秒重扫，真实互联网可达性探测，跳过 VPN/隧道/虚拟交换机 |
| 调度器 | `(busy flows + 1) / weight`，权重来自平滑吞吐，IPv4/IPv6 独立 |
| 策略护栏 | 份额上下限、变化速率限制、吞吐回退、冷却期、重试排除 |
| 浏览器桥接 | Native Messaging host + 任务协议转换 |
| 接管下载引擎 | Range 分块、工作窃取、磁盘写入、断点续传 |
| 进程规则 | WFP 按进程标记，Steam/WeGame 模板 |
| 界面 | Fluent UI 状态面板，场景开关，诊断 |
| Core 服务 | 高权限操作（TUN/WFP/路由/DNS），与 UI 最小权限隔离 |

### 5.2 技术栈（已确认）

**用户已确认采用 Rust + Tauri 2 + React/Fluent UI**。选型依据：内存安全、与 Tauri 的原生集成、Windows WebView2 支持。v1.3 修正：原"与目录名 Rust 不一致才否决 Go 方案"的理由薄弱，已移除；Go Core 路径被 HypoMux 生产项目验证的事实，转化为一条**有条件的降级路径**登记在《详细设计》§7，而非维持为并列候选。

### 5.3 工程结构（逻辑层，物理结构随技术栈确定）

```
HyPerNet/
├── Doc/                     方案、调研、变更记录
├── SourceCode/              参考项目（只读，不纳入 Git）
├── crates/ 或 internal/     核心模块：scheduler / binder / probe / tunnel / downloader / bridge
├── app/ 或 desktop/         界面层
├── extension/               浏览器扩展（Manifest V3）
├── installer/               安装包与 Native Messaging 注册
└── tests/                   集成测试与基准
```

---

## 6. 实现优先级

| 阶段 | 交付内容 |
|---|---|
| **P0-A（内核与闭环基线，守 4 人周底线）** | Core SCM 服务注册与生命周期验收（含 `sc failure`）、命名管道安全底座（DACL + 双向认证 + 两阶段写盘连接）、Wintun + WFP（DOS→NT 转换 + 命中计数门禁）、出口绑定与环回校验、基础轮询调度、Steam 实测闭环 |
| **P0-B（可观测与引导）** | 状态面板初版、Parallel downloading 检测与引导 |
| **P1** | 吞吐权重与护栏回退（含探索性分配与饱和检测）、健康探测与冷却、代理/TUN 双入口、面板完整化、崩溃路由清理、DNS 泄漏防御 |
| **P2** | 浏览器扩展 + Native Messaging 桥接 + Range 分块接管引擎（100 MB 阈值） |
| **P3** | CDN 节点探测、高级诊断、CLI/API、长稳优化 |

**P0 拆分理由**（v1.4）：原 P0 条目偏多，UI 与浏览器引导易分散底层联调精力。P0-A 只保留决定架构成败的内核闭环，守住 4 人周止损底线；P0-B 为可观测增强，不阻塞内核验证。

**P0 前移项理由**（v1.1）：安全模型缺陷无法后期优雅修补；环回故障会被误诊为调度问题；服务生命周期若被 Tauri 依赖掩盖，集成阶段才暴露将造成返工。详见《评审处理清单》。

**建议切入点（v1.4 修正）**：先做 P0-A 的 Steam 场景闭环。用有线 + Wi-Fi 两条链路跑一次 Steam 大更新，验证**WFP 命中计数（门禁二）、出口 IfIndex 校验、双链路吞吐分配**；若聚合效率低于 70%，**先排查出口绑定是否真正生效（含环回校验），再调整调度策略**。

**协议栈对比基准修正（v1.4）**：gVisor TUN 路径 vs 直连绑定路径的吞吐对比，改在**可控基准流量或 P2 接管下载引擎**上做，不在 Steam 场景做——Steam 是外部客户端，并非 Core 直接发起 socket，其自身下载策略/限速会被误判为协议栈开销。Steam 场景只验证 WFP 命中、出口校验与实际吞吐分配。

---

## 7. 验证指标

| 指标 | 目标 |
|---|---|
| Steam/WeGame 聚合效率（8 流以上） | ≥ 80% 理论上限 |
| 浏览器连接级调度聚合效率 | **在 Parallel downloading 实际生效的文件上（由扩展检测确认）≥ 70%**；测试用例覆盖 2–100 MB 区间多个文件大小 × 有/无 strong validator 的服务器组合，不以 50 MB 为界二分 |
| ≥100 MB 接管下载聚合效率 | ≥ 80% 理论上限 |
| 聚合效率基准线 | 分母始终为"各链路单连接吞吐之和"；多源 IP 导致的服务器限流放宽仅作诊断记录，不纳入验收公式 |
| 调度收敛 | 冷启动 15 s 均匀，60 s 内份额稳定 |
| CPU 开销 | ≤ 0.25 核 / 100 Mbps |
| 崩溃安全 | 强制杀进程后路由残留 0 条，恢复 < 1 s |
| 界面刷新 | 状态数据间隔 ≤ 1 s |
| 长稳 | 72 h 无内存持续增长、无路由泄漏 |

---

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| Parallel downloading 触发条件由浏览器运行时决定 | 启动时检测并提示，不硬编码任何浏览器侧字节阈值；2 MiB 为源码默认值但受 Finch 影响 |
| 扩展在 `onCreated` 拿不到文件大小 | HEAD 请求为主，onChanged 等待为辅，降级路径可接受 |
| 扩展商店审核、cookies 权限敏感 | 提供手动安装模式；保留手动粘贴 URL 兜底 |
| Native Messaging 注册表部署复杂 | 安装程序统一注册 Chrome/Edge 两处 |
| Head 请求被服务器拒绝或无 Content-Length | 降级到 onChanged；再降级为不接管 |
| Range 并发触发服务器风控 | 单卡连接数上限 8，支持自动降速 |
| Steam/WeGame 更新导致进程名/域名变化 | 规则模板可配置，提供规则更新机制 |
| 用户对"小文件加速"预期错配 | 首次启动声明适用区间，界面明示 |
| 高权限 Core 服务安全面 | 最小权限拆分，仅本地 IPC |

---

## 9. Git 工作流约定

1. 仓库根目录：`D:\MyProject\Rust\HyPerNet`。
2. `SourceCode\` 为第三方参考源码，加入 `.gitignore`，不纳入版本控制。
3. 每次逻辑变更一次提交，提交信息采用语义化前缀：`feat:` / `fix:` / `docs:` / `refactor:` / `test:` / `chore:`。
4. 提交前确认构建通过；不提交构建产物、临时文件、密钥。
5. 维护 `Doc/CHANGELOG.md` 记录阶段性进展。
