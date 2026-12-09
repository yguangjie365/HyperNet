# HyPerNet 开发方案（需求基线 v1.0）

- 版本：v1.0 基线
- 日期：2026-12-09
- 状态：需求已澄清，技术栈待确认后进入编码阶段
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

### 2.2 浏览器场景的三段现实

Chromium 的 Parallel downloading 对约 ≥ 50 MB（阈值随版本可能变化）且服务器返回 `Accept-Ranges: bytes` 的文件才启用。结合 100 MB 分流阈值，实际形成三段：

| 区间 | 浏览器行为 | 本项目行为 |
|---|---|---|
| < 50 MB | 单连接 | 连接级调度基本无收益；界面应如实说明 |
| 50–100 MB | 浏览器自发多 Range 连接 | 连接级调度可将不同分块导向不同网卡 |
| ≥ 100 MB | 被取消 | 本项目接管，自有 Range 分块引擎 |

**产品含义**：引导开启 Parallel downloading 的实际价值集中在 50–100 MB 区间；≥ 100 MB 由接管引擎保障。界面需明示这一点，避免用户认为所有小文件都能加速。

---

## 3. 浏览器场景详细设计

### 3.1 分流决策时序（关键难点）

`chrome.downloads.onCreated` 触发时，`DownloadItem.totalBytes` 通常为 -1（未知）。因此不能在该事件里直接判断 100 MB 阈值。推荐方案：

1. `onCreated` 拿到 `url`、`filename`、`referrer`；
2. 扩展立即发起 `HEAD` 请求读取 `Content-Length`（需 `host_permissions`，可避开 CORS 限制）；
3. 若 `HEAD` 不可用（拒绝或无长度），降级为监听 `onChanged` 等待 `totalBytes > 0`；
4. 决策：
   - `< 100 MB`：`downloads.cancel()` 不调用，放行浏览器；同时确保 Parallel downloading 已开启；
   - `≥ 100 MB`：`downloads.cancel(id)` 取消原生下载，进入接管流程；
5. 若走降级路径且文件已开始下载，取消后从 0 重新下载，对 ≥100 MB 文件可接受。

### 3.2 扩展侧职责

- 权限声明：`downloads`、`cookies`、`nativeMessaging`、`host_permissions`。
- 监听 `downloads.onCreated` / `onChanged` / `onCompleted`。
- 通过 `chrome.cookies.getAll({url})` 获取认证 Cookie，随任务传给本地程序。
- 通过 `chrome.runtime.connectNative('com.hypernet.bridge')` 与本地桥接程序通信。
- 提供选项页：阈值配置（默认 100 MB）、接管开关、Parallel downloading 状态检测与一键跳转引导。

### 3.3 Native Messaging 桥接

- Chrome 注册位置：`HKCU\Software\Google\Chrome\NativeMessagingHosts\com.hypernet.bridge`
- Edge 注册位置：`HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.hypernet.bridge`
- Manifest 指定桥接可执行文件路径与 `allowed_origins`。
- 消息协议（JSON，stdin/stdout，UTF-8，4 字节小端长度前缀）：
  - `START_DOWNLOAD`：`{url, filename, totalBytes, cookies, headers, targetDir}`
  - `QUERY_STATUS`：`{taskId}`
  - `CANCEL_TASK`：`{taskId}`
- 桥接程序为薄层，仅做协议转换，把任务交给 Core 服务。

### 3.4 接管下载引擎（Plexo 式）

1. `HEAD` 探测 `Accept-Ranges` 与最终大小；不支持 Range 则降级为单流（如实提示）；
2. 文件切块：1–8 MB，小于 1 MB 不切块；
3. 每张网卡最多 8 条连接，全局最多 32 条；
4. 共享队列 + 工作窃取：空闲流领取下一块，快卡自然承担更多数据；
5. 尾块竞速：接近完成时空闲流下载同一慢块，先完成者胜出；
6. 磁盘预分配 + 按偏移写入，避免随机写放大；
7. 先写 `<target>.hypernet.part`，完成后原子重命名到浏览器默认下载目录，保持体验一致；
8. 断点续传：记录已完成任务状态，支持恢复。

### 3.5 与连接级调度的协同

接管引擎的每个 Range 请求是一个独立连接，由统一调度器按连接分配出口网卡，并做源地址绑定 + `IP_UNICAST_IF`。因此浏览器场景与游戏平台场景共用同一个调度核心，不重复造轮子。

---

## 4. 游戏平台加速设计（Steam / WeGame）

### 4.1 原则

只加速，不接管。不修改客户端下载逻辑、不替换其下载器、不触碰其文件校验。

### 4.2 实现路径

- 通过 WFP 按进程可执行文件路径标记流量，或利用这些客户端遵循系统代理的特性，配合进程规则；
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

### 5.2 技术栈（待确认）

项目路径含 `Rust` 目录名，推断可能为 Rust 技术栈。两种候选：

| 方案 | 后端 | 前端 | 优势 | 代价 |
|---|---|---|---|---|
| A（推荐，若确认 Rust） | Rust + Tauri 2 | React + Fluent UI | 内存占用低、性能强、Windows WebView2 原生、与路径命名一致 | Tauri 系统级 API 需自行封装 |
| B | Go + Wails v3 | React + Fluent UI | HypoMux 已验证的路径，系统 API 生态成熟 | 与目录名 Rust 不一致 |

（请在进入编码前确认采用哪一套。）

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
| **P0** | Windows 底座（UI 骨架 + Core 服务 + Wintun/WFP + 出口绑定）、基础轮询调度、**Steam/WeGame 进程规则模板**、**Parallel downloading 状态检测与引导**、状态面板初版 |
| **P1** | 吞吐权重与护栏回退、健康探测与冷却、代理/TUN 双入口、面板完整化、崩溃路由清理 |
| **P2** | 浏览器扩展 + Native Messaging 桥接 + Range 分块接管引擎（100 MB 阈值） |
| **P3** | CDN 节点探测、高级诊断、CLI/API、长稳优化 |

**建议切入点**：先做 P0 的 Steam 场景闭环。用有线 + Wi-Fi 两条链路跑一次 Steam 大更新，验证聚合效率；若低于 70%，先排查出口绑定是否生效，再调整调度策略。

---

## 7. 验证指标

| 指标 | 目标 |
|---|---|
| Steam/WeGame 聚合效率（8 流以上） | ≥ 80% 理论上限 |
| 浏览器 50–100 MB 区间聚合效率 | ≥ 70% 理论上限 |
| ≥100 MB 接管下载聚合效率 | ≥ 80% 理论上限 |
| 聚合效率基准线 | 若 P0 低于 70%，优先排查绑定而非调度 |
| 调度收敛 | 冷启动 15 s 均匀，60 s 内份额稳定 |
| CPU 开销 | ≤ 0.25 核 / 100 Mbps |
| 崩溃安全 | 强制杀进程后路由残留 0 条，恢复 < 1 s |
| 界面刷新 | 状态数据间隔 ≤ 1 s |
| 长稳 | 72 h 无内存持续增长、无路由泄漏 |

---

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| Parallel downloading 阈值随版本变化 | 启动时检测并提示，不硬编码 50 MB 保证 |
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
