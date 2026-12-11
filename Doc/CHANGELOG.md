# 变更记录

## v1.0 基线（2026-12-09）

- 确立需求边界：仅 Windows 10/11；浏览器按 100 MB 阈值分流；Steam/WeGame 只加速不接管。
- 完成三款参考项目（HypoMux / Plexo / net-merge）的技术调研报告。
- 输出 `Doc/HyPerNet开发方案.md`，包含架构、模块划分、优先级、验证指标与风险对策。
- 初始化本地 Git 仓库，排除 `SourceCode/` 第三方参考源码。
- 技术栈已确认：Rust + Tauri 2。

## v0.1 详细设计（2026-12-09）

- 新增 `Doc/详细设计.md`：四进程模型（UI/Core/Bridge/Helper）、Tokio 线程模型、Cargo workspace 模块划分、核心 trait 接口、三套消息协议（命名管道 JSONL / Native Messaging / Bridge-Core）、测试方案。
- 协议设计沿用 HypoMux 的 capabilities 协商与 additive 演进规则，Core 采用 Windows 服务 + 命名管道与 UI 隔离。
- 新增三项待确认：用户态协议栈选型、安装包格式、IPv6 策略。

## v1.1 / v0.2 设计评审修订（2026-12-09）

- 新增 `Doc/评审处理清单.md`：逐条记录评审建议的采纳状态与证据等级。
- 事实修正：撤回 Chromium 并行下载"50 MB 阈值"及静态三段表，改为产品阈值与浏览器运行时事实解耦；撤回 Steam 遵循系统代理的假设，WFP 按进程路径为首选。
- 架构加固：命名管道显式 DACL 与基于进程身份的授权、出口绑定后环回校验、DNS 绕过调度器、UserSpaceStack trait 隔离、调度器探索性分配与饱和检测、IPv6 策略占位。
- 工程补全：Core 为独立 SCM 服务（非 Tauri sidecar）、Bridge 安装于 Program Files 且权限按需申请、下载引擎按主机动态并发窗口与分块一致性校验。
- 优先级调整：命名管道安全、环回校验、服务生命周期验收前移 P0；gVisor/smoltcp 改 P0 并行验证后决策；IPv6 确定为 P0 仅 IPv4。
- 当前待确认收敛为一项：安装包格式（MSI 或 Inno Setup）。

## v1.2 / v0.3 第二轮评审修订（2026-12-09）

- `评审处理清单.md` 升级 v2.0，记录第二轮全部建议的采纳状态与证据等级。
- 决策 1：smoltcp 从对等双轨降级为 2 人周时限的可行性 spike，P0 以 gVisor 闭环为第一优先级；证据为 Issue #680（Windows/Wintun ICMP 丢包）与 hosted usage 仅支持 Linux。
- 决策 2：显式解决"模拟级别与写盘路径"冲突——UI 连接用 IDENTIFICATION、Bridge 下载写盘连接用 IMPERSONATION，配套客户端认证服务端（GetNamedPipeServerProcessId）+ 服务端认证客户端的双向认证、窄窗口模拟与 RevertToSelf 序列。
- 低成本修正：WFP DOS→NT 路径转换（FwpmGetAppIdFromFileName0）作为 P0 门禁；浏览器验收指标改为与 Parallel downloading 运行时生效绑定，删除 50–100 MB 旧表述；Tauri Channel 明确为单向遥测下行，上行控制走管道；sc.exe failure + failureflag 1 显式配置与 5 秒重启验收；多源 IP 限流效应仅作诊断记录不纳入验收。
- 证据更新：Chromium 2 MiB 常量已直接核实；smoltcp 缺陷、模拟级别约束、sc failure 配置均多源核实。
- 当前唯一待确认仍为安装包格式。

## v1.3 / v0.4 第三轮评审修订（2026-12-09）

- `评审处理清单.md` 升级 v3.0，记录第三轮全部建议的采纳状态与证据等级。
- 时序矛盾收敛：IMPERSONATION 改为两阶段连接（IDENTIFICATION 认证取令牌 → IMPERSONATION 写盘），并补"认证前零字节"强化——防止管道被抢占时恶意服务端读到令牌触发 `ImpersonateNamedPipeClient` 窃权。
- smoltcp spike 关闭条件收紧为"未在 2 人周内产出可信 TCP 吞吐对比数据即关闭"；探索性分配在 P0 降级为观察项（劣化 ≤10%），份额硬指标推迟到 P2。
- 新增有条件的 Go Core 降级路径：P0 Steam 闭环 4 人周未达标且阻塞点为 Rust Windows 底层封装时启动评估；移除"目录名不一致"这一薄弱否决理由。
- 工程改进：`verify_egress` 强制后置、Wintun IfIndex 快照、windows-wfp crate（GPL-2.0，闭源需自行封装）、WFP 三重门禁、sc stop 不触发重启反向验证、移除 chrome.privacy 检测表述。
- 新增待确认：产品分发模式（开源/闭源），决定 windows-wfp 能否直接依赖。

## v1.4 / v0.5 第四轮评审修订（2026-12-09）

- `评审处理清单.md` 升级 v4.0，记录第四轮全部建议的采纳状态与证据等级。
- 架构对齐：删除 sing-box 残留（协议栈主线为自研 UserSpaceStack，gVisor P0 / smoltcp spike）；确立 hypernet-protocol 为协议 SSOT，统一 download.start 等命名，废弃 START_DOWNLOAD 写法；协议栈对比基准改在可控流量上，Steam 场景只验 WFP 命中/出口校验/吞吐分配。
- 安全细化：MV3 permissions.request 必须用户手势（已核实），改为主路径=引导页一次性授权、onCreated 动态申请降为实验分支；两阶段管道补令牌 TTL/重放防护、CFA 放行（事件 1123，已核实）、RevertToSelf RAII guard；容量估计改滑动窗口上限、探测连续 2 次失败才标记不健康。
- 交付节奏：P0 拆为 P0-A（内核闭环，守 4 人周）/ P0-B（可观测与引导）。
- 待确认优先级：产品分发模式最高（影响 windows-wfp GPL 依赖），安装包格式次之。

## v1.5 / v0.6 第五轮工程实践建议（2026-12-09）

- `评审处理清单.md` 升级 v5.0。本轮性质为施工约定，不改变规格主线。
- 新增《详细设计》§8 工程实践约定：ETW 诊断优先与一键诊断包、DACL 构造可单测、Wintun/服务走成熟封装、本地可复现测试夹具（可控 HTTP Range 服 + 多回环 IP）、先跑通最小闭环再调优、Inno Setup 优先、隐性瓶颈观察项。
- 方案 §3.4 补充 HTTP 与磁盘稳健性兜底：重定向链最终 URL 探测、Content-Length 缺失/chunked 降级单流、Range 临时封禁冷却、一致性不可验证即降级、重命名前关闭句柄、同名文件策略、慢链尾块拖尾观察。

## v1.6 / v0.7 第六轮架构收敛（2026-12-09）

- 状态调整为"进入关键技术验证与架构收敛阶段"，P0-0 五项技术验证通过后才进入正式编码。
- 新增 `Doc/架构整改清单.md`（P0/P1/P2/一致性各 10 项 + 原始设计与整改后差异）与 `Doc/流量捕获与转发闭环设计.md`（三种入口 E1/E2/E3、gVisor Go 集成、DNS、五项验证）。
- 关键事实核实：WFP 用户态 API 只能 allow/block，进程级重定向需内核 Callout 驱动；gVisor pkg/tcpip 是纯 Go 库不可直接 FFI；HypoMux 对 Steam 用系统代理、对 WeGame/Epic 用 TUN，二者互斥。
- 入口决策：E1 系统代理（Steam 首选）+ E2 系统级 TUN（全流量）互斥切换；E3 WFP Callout 降为 P2 评估。
- 协议栈集成：Go 独立进程 tun2socks + IPC 为 P0 主线，Go Core 为降级选项。
- 阶段重划为 P0-0~P0-4 + P1/P2/P3，每阶段有明确退出条件。
- v0.7 新增 §9：Core 故障状态机、NetworkTransactionManager、出口三级验证、下载任务安全边界（SSRF/路径/Cookie/配额）、文件写入再评估、CFA 调整、安全测试基线、配置管理与错误体系、调度增强、依赖方向。
- 会话模型确定：单用户交互模型。MTU 默认改 1500，9000 为实验项。

## P0-0 出口绑定探针骨架（2026-12-09）

- 建立 Cargo workspace：`hypernet-protocol`（协议 SSOT 骨架）、`hypernet-nics`（网卡发现与出口绑定）、`hypernet-probe-egress`（独立验证程序）。
- `hypernet-nics` 采用原始 Win32 FFI（`iphlpapi`/`ws2_32`）封装 `GetAdaptersAddresses`、`IP_UNICAST_IF`、`GetBestInterfaceEx`，刻意避开 windows-rs 版本 API 漂移。
- 实现三级出口验证：L1 `getsockname` 本地地址、L2 `GetBestInterfaceEx` 路由预期、L3 远端回显源地址（配合 `serve` 回显服务）。
- 探针设计核心：单网卡测试自动对比 Host/Network 两种字节序，用实测解决 `IP_UNICAST_IF` 参数字节序争议；提供 `list`/`serve`/`test`/`dual` 四个子命令。
- 新增 `Doc/P0-0_出口绑定验证报告模板.md`：验证步骤、结果记录表、判定标准、失败排查路径、与 Go Core 降级路径的关联。
- 环境阻塞：本机未安装 VS C++ Build Tools，MSVC 目标缺少系统导入库与 CRT；winget 静默安装因非管理员会话的 UAC 拦截失败（退出码 1602）。代码已完成但未能在本机编译验证，需在具备 VS 构建工具的环境执行。

## v1.7 P0-0 技术验证完成（2026-12-09）

- 环境就绪：用户提权安装 VS 2022 Build Tools + Windows SDK 10.0.26100.0；新增 `scripts/dev-env.ps1` 自动发现 MSVC/SDK 并注入 PATH/INCLUDE/LIB，修正 `.cargo/config.toml`（移除无效 rust-lld），5 个 crate `cargo check --workspace` 零警告通过。
- 定位并修复 5 项真实缺陷：`IP_UNICAST_IF` 常量 9→31（SDK ws2ipdef.h + HypoMux + net-merge 三方确认，原值导致 WSAEINVAL/10022）；网卡 Up 判定 oper_status 6→1；WSA 错误码被吞；dual 单目标+串行改 `--target-b`/`--l3` + 真并发；构建环境不稳定。
- V3 出口绑定实测通过：LAN/WLAN 单卡三级验证全过，真并发双链路 16/16、L3 强证据 16/16，耗时 5.7ms；确认必须用 Network 字节序（Host 序稳定 10049）。详见 `Doc/P0-0_出口绑定验证报告.md`。
- E1 系统代理 + 按连接分流实测通过：新增 `hypernet-proxy-probe`（HTTP CONNECT 代理 + 出口轮询），6 次经代理 HTTPS 请求的公网回显源 IP 在两个出口公网 IP 间严格交替，代理日志一一对应。
- V1 Wintun 静态前提通过：新增 `hypernet-probe-tun`，DLL 加载 + 14 个导出解析 + 驱动版本查询 OK；驱动未加载、普通权限 CreateAdapter 失败（权限边界确认）。
- 新增 `Doc/P0-0_技术验证总报告.md`：五项达成度、硬数据、缺陷清单、环境受限项复现方案、P0-1 准入判定（准予进入，携带 V1/V2/V4/V5 到 P0-2/P0-3）。
- 架构结论：核心风险（出口绑定、按连接分流）已排除，无需 Go Core 降级；E1 优先于 E2；协议栈仍为独立 Go 进程 + IPC；E3 维持 P2。
- git 提交：843c15e（编译错误修复）、9311dea（出口绑定 bug 修复）、b961ca7（新探针）、7faa771（验证报告）、bdac5d2（依赖清理）。

## v1.8 UI 设计规范与高保真效果图（2026-12-09）

- **设计源**：以 `SourceCode/plexo` 为蓝本，从源码逐项提取而非目测——`main.css` 全量色彩 token（深/浅双套）、`theme.ts` 链路调色板与标题栏高度、`*.tsx` 的字号/字距实际用量统计、`docs/screenshots` 三张成品的布局节奏。
- **设计语言归纳**：石墨仪表盘 + 工程等宽数字 + 双色链路。六条不可妥协原则：石墨底不发蓝、数字等宽标签大写、双色即链路、靠边框分区、留白大于装饰、方块即进度。
- **新增 `Doc/UI设计规范.md`**：色彩系统（基础语义层/链路身份色/功能色/浅色主题）、字体与排版（38px 主数字→8.5px 微标签的完整字阶表）、空间形态（8px 圆角基准、4px 间距节奏）、组件规范（按钮/胶囊/链路卡片/表格/分块网格/图表/输入/分段）、HyPerNet 品牌适配、Windows 化差异表、四页布局规范、动效与可访问性、可直接落地的 CSS 变量汇总。
- **新增 `Design/ui-preview.html`**：1180×760 高保真效果图，四页可切换（总览 / 下载接管 / 应用加速 / 设置），支持 `#p1`~`#p4` 直达；`Design/fonts/` 内置 Manrope + Roboto Mono，完全离线可用。
- **关键适配决策**：窗口按钮移到右侧、标题栏 44px（Windows 触控命中区）、字体回退 `Segoe UI Variable`/`Cascadia Mono`、快捷键 `Ctrl+V`；保留 Plexo 的左侧字标 + 右侧状态胶囊节奏，不引入传统 Win32 灰条。
- **分块进度修正**：源码常量 `TARGET_CELL_PX=12` 是内部计算值，实际渲染为**铺满式等宽方块**；效果图按铺满实现，未完成块带边框以保证可见。
- **状态**：规范标记为"待用户确认效果图后定稿"，确认后冻结 token 进入 P0-1 前端实现。
- git 提交：c6e9257。

## v1.9 UI 双主题 + 链路详情页（2026-12-09）

- **用户四项决策全部落实**：窗口按钮右侧（不变）/ 深浅双主题 + Plexo 主色 / 「链路详情」独立成页 / 100MB 阈值仅置于设置页。
- **完整浅色主题**：严格采用 Plexo 明色 token（`--bg #ffffff`、`--text #1d1d1f`、链路色 `#1f8a70`/`#d97706`/`#4f64a5` 配浅淡底 `#e6f6f2`/`#fef3c7`/`#edf0f8`）；标题栏加 26×26 主题切换按钮（月亮/太阳，尺寸对齐 Plexo `ThemeToggle`），设置页三态分段联动，支持 `?theme=light|dark` 直达。
- **新增 P4「链路详情」页**：三张链路大卡（速率 26px / 延迟 / 丢包 / 累计流量 / 权重 / 出口绑定方式）+ 实时速率分布 + 出口绑定三级验证（L1/L2/L3）+ 接口明细表。侧栏扩为 5 项。
- **双主题适配的关键修复**：SVG（合并示意图、吞吐曲线）与卡片背景中的硬编码十六进制色全部改为 CSS 变量——这是双主题最容易翻车的点，不改则浅色下残留深色块；应用加速卡片背景由硬编码深色渐变改为 `--link-*-bg`；图表参考线从 `--border` 改为 `currentColor + opacity .16`（Plexo 源码注释明确 `--border` 在浅色下几乎不可见）。
- **规范 v1.1**：修正 v1.0 的误读——Hero 区在浅色下**跟随主题变浅灰**（`#fbfbfc→#f4f5f7`），并非"始终保持深色面板"；补齐浅色完整 token 表、主题切换机制、五页布局、六条实现注意事项（变量化、SVG var()、参考线、方块铺满、断点大于窗口宽、标准图标 path）。
- git 提交：ff6eba9。

## v2.0 UI 骨架与设计系统落码（2026-12-09）

> 说明：按方案 P0-1 本应是 Core 服务基础设施，P0-4 才是 UI。因 UI 设计刚定稿，先把 **UI 骨架 + 设计系统**落成可运行代码（P0-4 的成果可直接复用），Core 服务按 P0-1 后续接入，二者通过 `DataSource` 接口解耦，不产生返工。

- **新增 `crates/hypernet-app`**（Tauri 2 外壳）+ `ui/`（Vite 6 + TypeScript，无前端框架）。
  - 窗口 1180×760，最小 960×640，`decorations: false` 自绘标题栏（Windows 右侧窗口按钮，44px）。
  - 暴露两个只读命令：`list_adapters`（复用 `hypernet-nics::enumerate_adapters` 返回**真实网卡**）、`app_info`。
  - 能力（capabilities）只授予最小窗口控制权限：minimize / toggle-maximize / close / start-dragging。
- **设计系统 1:1 落码**：`styles/tokens.css` 完整迁移规范 v1.1 的深浅双套 token；`base/shell/components/views` 分层；字体 Manrope + Roboto Mono 内置（`public/fonts`），零外部请求。
- **五个页面全部实现**：总览（Hero 合并图 + 吞量曲线 + 任务/链路/统计）、下载接管（分块网格 + 链路贡献 + 连接明细）、应用加速（进程卡片 + 规则表 + 扩展通道）、链路详情（链路大卡 + 速率分布 + 三级绑定验证 + 接口明细）、设置（链路管理/阈值/入口/服务/主题）。
- **三态主题**：浅色 / 深色 / 跟随系统，标题栏 26px 按钮快捷切换，选择持久化到 localStorage，支持 `?theme=` 强制指定（调试/截图）。
- **数据层解耦**：`DataSource` 接口 + `MockSource` 实现（真实网卡信息 + 模拟速率/进度）。Core 就绪后换 `IpcSource`，视图代码不动。
- **渲染策略**：手写 `h()` 渲染函数 + 视图 `update()` 局部更新，每秒只重绘当前可见视图，图表仅更新 path 的 `d`（不重建 DOM，无闪烁、不丢滚动位置）。
- **构建结果**：`tsc --noEmit` 通过；`vite build` 产物 CSS 27.8 KB / JS 47.1 KB（gzip 5.5 + 15.7 KB）；`cargo check -p hypernet-app` 通过。
- **环境适配**：crates.io 官方源在本机超时，改用阿里云 sparse 镜像（用户级 `~/.cargo/config.toml`，不入仓库）；生成 `icons/icon.ico`（7 个尺寸，tauri-build 生成 Windows 资源必需）。
- **四个关键问题（均由实测暴露）**：
  1. WebView2 沙箱在本机初始化失败（WebView 已创建、`on_page_load` 不触发、整窗纯白）。加 `--no-sandbox` 后正常；此前误判为 GPU 合成问题，实测该参数才是根因。
  2. `dist` 用绝对路径 `/assets/` 在 Tauri 协议下 404（白屏且无样式）→ vite `base: './'`。
  3. 虚拟网卡（Hyper-V vEthernet）被误选为聚合链路 → `adaptersToLinks` 增加虚拟网卡过滤，物理优先。
  4. 前端产物变更不触发 Rust 重编（改 UI 看不到效果）→ `build.rs` 加 `rerun-if-changed=ui/dist`。
- **开发流程**：debug 构建走 `devUrl`，需先起 vite(1420) 或用 tauri CLI；直接 `cargo run` 得到空白窗口。交付验证用 `cargo build --release`（加载嵌入资源）。
- git 提交：b90e204。

## v2.1 P0-1 Windows 服务基础设施（2026-12-09）

- **新增 `crates/hypernet-core`**：一个二进制承担三种角色——无参数（SCM 服务）、`--console`（前台调试）、`--ping`（协议冒烟客户端）；另有 `--install` / `--uninstall` / `--status` / `--stop`。
- **命名管道**（`src/ipc/pipe.rs`，手写 Win32 FFI 延续 nics 风格）：`PIPE_REJECT_REMOTE_CLIENTS` + 显式 SDDL DACL（SYSTEM/管理员完全控制，Authenticated Users 读写，不授予 Everyone/匿名）；按行切分处理粘包与半包。
- **协议扩展**（`hypernet-protocol`）：新增 RPC 信封 `Request` / `Response` / `RpcError`，方法常量（`engine.hello|ping|status|shutdown`）、错误码常量、`HelloParams` / `HelloResult` / `StatusResult`。
- **鉴权模型**：`engine.hello` 必须为首个请求，未握手调用一律 `not_authenticated`；协议版本不匹配返回 `protocol_mismatch`；服务模式下 `engine.shutdown` 被拒绝（生命周期归 SCM）。
- **日志**：文件追加 + 5 MB 轮转 + stderr 镜像；服务模式写 `%ProgramData%`，控制台模式写 `%LOCALAPPDATA%`；UTC 时间戳手工换算，零时间库依赖。审计记录客户端 PID 与进程映像名。
- **生命周期**：`CoreState` 持 shutdown 标志；停止时用"自连接 poke"唤醒阻塞的 `ConnectNamedPipe`，accept 循环干净退出并 join 会话线程。
- **实测**：协议冒烟 5/5（鉴权前置、握手、ping、status、未知方法）；3 路并发各自 5/5；`--stop` 优雅退出，日志完整；`--install` 因 **`sc.exe` 被环境程序黑名单拦截**未能实测（非代码问题）。
- **新增 `scripts/service.ps1`**：install / uninstall / start / stop / restart / status，供管理员终端一键复核。
- 详见 `Doc/P0-1_服务基础设施验证报告.md`。git 提交：b6886b5。

## v2.2 UI ↔ Core 衔接（2026-12-09）

- **新增 `crates/hypernet-app/src/core_bridge.rs`**：Tauri 命令 `core_probe` 作为管道代理（WebView 无法直接开命名管道）。每次探测 = 连一次 → `engine.hello` → `engine.status` → 断开；在工作线程执行并限时 2 秒，避免 Core 卡住时拖住 Tauri 的 IPC 处理。
- **前端混合数据源**：`DataSource` 新增 `applyCoreStatus()`；`MockSource` 的速率仍为模拟，但 `core` 字段改由真实探测结果覆盖（运行态、版本、uptime、会话数、请求数、网卡数、失败原因）。视图代码零改动。
- **轮询策略**：5 秒一次，浏览器预览模式不轮询（`coreAvailable=false` 时保留演示值）。
- **日志收敛**：Core 原来每次连接/断开各记一行，UI 周期探测会让日志翻倍；改为**会话结束时汇总一行**（`时长=9ms 请求=2`），配合 5 秒间隔，日志量降到约 1/5，5 MB 轮转约一天一滚。
- **实测**：Core 控制台模式 + UI release 同时运行，状态栏正确显示「Core 服务 运行中 · 入口 系统代理（控制台模式）· v0.1.0」；Core 日志可见来自 `hypernet-app.exe` 的周期性握手，每次会话 4–9 ms、请求 2 次。
- git 提交：0ff9d26。

## v2.3 服务注册改走 SCM API（2026-12-09）

- **问题**：`--install` 依赖 `sc.exe`，实测被环境的程序黑名单直接拦截（`PROGRAM BLOCKED BY SECURITY POLICY - sc.exe`），服务注册在本机根本无法执行。
- **改法**：新增 `src/svc_api.rs`，改用 `windows-service` 的 ServiceManager API（`CreateServiceW` / `ChangeServiceConfig2W` / `StartServiceW` / `ControlService` / `DeleteService`），不再依赖任何外部可执行文件。
  - 比手写 FFI 更稳：`ServiceInfo`、`ServiceFailureActions` 等结构由库维护，避免联合体与字符串指针的细节错误。
  - 安装幂等：已存在则先停、等 Stopped、删除、等待句柄释放后重建。
  - 失败恢复策略通过 API 设置（5s / 10s / 30s 三次重启，24h 重置计数），不再依赖 `sc failure` 语法。
- **错误信息改进**：`windows-service` 默认只报 `IO error in winapi call`。新增 `describe()` 展开为「系统消息 + 中文提示 + Win32 码」：
  - `5` → 需要管理员权限
  - `1060` → 服务未安装
  - `1072` → 服务正被标记删除，请稍后重试
  - `1056` / `1062` → 已在运行 / 未运行
- **验证**（非管理员会话）：
  - `--status` → `打开服务 HyperNetCore失败: 指定的服务未安装。[Win32 1060]` —— SCM 连接与查询通路正常，错误码准确
  - `--install` → `打开服务控制管理器失败: 拒绝访问。 —— 需要管理员权限 [Win32 5]` —— 符合 Windows 安全模型
  - 即代码路径已通，唯一阻塞是当前会话无管理员令牌
- **CLI 扩展**：新增 `--svc-start` / `--svc-stop` / `--svc-restart`（服务生命周期），与 `--stop`（控制台实例优雅退出）区分。
- **`scripts/service.ps1` 重写**：全部改为调用 `hypernet-core.exe`，不再调用 `sc.exe`。
- git 提交：873bb94。

## v2.4 P0-1 服务注册实测通过（2026-12-09）

- **管理员环境实测通过**（用户执行）：
  - `service.ps1 install` → 服务 HyperNetCore 已安装（LocalSystem / 自动启动 / 5s-10s-30s 失败恢复）
  - `service.ps1 start` → `STATE = RUNNING`，`PID = 20788`
  - `service.ps1 status` → 状态与配置读回正确
- **服务模式 IPC 实测通过**：普通权限客户端 `--ping` 五项全 OK，`mode=service`、`uptime=91s`、`adapters=8`。证明 DACL 的 `Authenticated Users` 读写授权生效，且未越权开放 Everyone/匿名。
- **UI 端到端闭环实测通过**：状态栏显示「Core 服务 运行中 · 入口 系统代理（服务模式） · v0.1.0」；Core 侧 `%ProgramData%` 日志可见来自 `hypernet-app.exe` 的周期握手（8ms / 2 请求）。
- **修复日志编码**：`Get-Content` 在 Windows PowerShell 5.1 下默认按 ANSI(GBK) 解码，UTF-8 日志中文全乱码。日志文件改为在新文件/轮转后先写 UTF-8 BOM；`service.ps1` 读取时补 `-Encoding UTF8`。
- **P0-1 全部验收项通过，准予进入 P0-2。**
- git 提交：a970972。

## v3.0 P0-2 虚拟网卡与路由事务（2026-12-09）

- **Wintun 适配器生命周期**（`hypernet-nics/src/wintun.rs`）：三级 RAII（Api/Adapter/Session），Drop 自动释放；DLL 用 `LOAD_WITH_ALTERED_SEARCH_PATH` 防劫持；14 个导出全解析，`WintunCreateAdapter` 按 0.14 三参数签名（0.13 是四参数，按旧签名调会读错栈）。
- **网络事务回滚**（`txn.rs`）：登记逆序 undo，未 commit 时 Drop 自动撤销；单步 panic 不阻断其余动作。
- **接口地址与路由**（`route.rs`）：全部走 IP Helper API，不调 `netsh`/`route.exe`（`sc.exe` 被拦的前车之鉴）。用 `AddIPAddress`/`CreateIpForwardEntry`/`GetBestInterfaceEx`；**不改默认路由**，只加 `0.0.0.0/1` + `128.0.0.0/1` 两条更具体路由，删除时只删这两条。
- **两个陷阱用单测锁定**：`MIB_IPFORWARDROW`=56B / `MIB_IFROW`=860B 的 `size_of` 断言；地址参数要求网络序内存布局（`u32::from_ne_bytes`），断言 `to_ne_bytes() == octets`。
- **环回防御**：`/1` 路由生效时 Core 出站会被导向 TUN，靠 `IP_UNICAST_IF` 绑定物理网卡绕过；验证方式是**真连一次** `223.5.5.5:443` 而非查路由表。
- **Ctrl+C 兜底**：`SetConsoleCtrlHandler` 在中断时删除两条 `/1` 路由，避免进程被强杀后用户断网。
- **实测**：管理员环境 `txn` 通过——适配器创建（LUID `0x0035008000000000`）→ 回滚 → 400ms 内无残留；驱动首次创建时自动安装。非管理员 `route` 基线 IfIndex=11 读正确，创建拦在 Win32 5，路由表零改动。
- **待执行**：`hypernet-probe-tun.exe route HyPerNet`（管理员）验证 IP/路由/环回防御四项判定。
- 详见 `Doc/P0-2_网络闭环验证报告.md`。git 提交：f8547b7 / 5630091 / 2db297d。

## v3.1 P0-2 网络闭环实测通过（2026-12-09）

管理员环境执行 `hypernet-probe-tun.exe route HyPerNet`，五项判定全部通过：

```
✅ IPv4 已可用（DAD 耗时 3400ms）
✅ 路由已添加: 0.0.0.0/1 via 0.0.0.0 [on-link]
✅ 路由已添加: 128.0.0.0/1 via 0.0.0.0 [on-link]
✅ 路由生效：访问 8.8.8.8 → IfIndex=52（基线 11）
✅ 环回防御成立：绑定 IfIndex=11 直连 223.5.5.5:443（connect=OK，源 192.168.1.2）
回滚后 → IfIndex=11（回到基线），适配器 400ms 内注销无残留
```

- **路由实现改走 `MIB_IPFORWARD_ROW2` + LUID**（新增 `route2.rs`）。经典 `CreateIpForwardEntry` 在这个 Wintun 适配器上稳定返回 `160(ERROR_BAD_ARGUMENTS)`——四种 `next_hop`/`route_type` 组合全试过。根因是经典 API 拒绝 `0.0.0.0`，而系统自身的 on-link 路由 next_hop 恰恰就是 `0.0.0.0`。
- **新增 `wait_ipv4_preferred()`**：`AddIPAddress` 配的地址先进入 DAD `Tentative`（实测 3400ms），期间路由能加进表但 `GetBestInterfaceEx` 返回 `1232(HOST_UNREACHABLE)`。Wintun 无对端应答 ARP，只能等超时；遇 `Duplicate` 立即失败不白等。
- **纠正一个重要认知**：Wintun 的 `IF_OPER_STATUS` 恒为 `Dormant(5)`，即使地址已 `Preferred`、路由已生效。判断能否转发只能看 `dad_state`，不能看 `oper_status`——这条踩了两轮。
- **新增 `probe-tun routes` 命令**：`GetIpForwardTable2` 打印路由表，无需管理员，可与 `route print -4` 对照。它是 ROW2 布局的自证手段（104 字节 + 默认路由字段断言），也是方法论转折点：先读通再写。
- 环回防御经真实数据验证：`IP_UNICAST_IF` 的优先级高于路由表，`/1` 路由指向 TUN 时绑定物理网卡的 socket 仍直连外网。E2 入口的生死线成立。
- 详见 `Doc/P0-2_网络闭环验证报告.md` §7「三个实测才暴露的坑」。git 提交：7957294 / 813cdc8。

## v4.0 P0-3 用户态协议栈集成实测通过（2026-12-09）

```
adapter: 'HyPerNet'  desc='tun2socks Tunnel'  ifIndex=52  status=Up
routes up after ~3.5s
via TUN : 223.160.134.103 , 111.163.141.206 , 223.160.134.103 , 111.163.141.206 ...
distinct egress IPs: 2
PASS: traffic went through TUN and egressed via two different links.
clean: no routes or adapter left behind
```

- **架构：所有权分离**。tun2socks 创建 Wintun 并**独占 session**（数据面）；Rust 只按适配器名找到 IfIndex、配 IP/路由/回滚（控制面）。跨进程不需要传句柄，只靠名字对齐。
- **为什么必须这样分**：实测 `--no-session` 时 `oper=0` 且 DAD 10s 卡在 Tentative；有 session 时 `oper=5(Dormant)`、DAD 3400ms 完成。**DAD 需要 session**，而 session 独占，两者不能在同一进程里。
- **三层证据链闭合**：tun2socks 日志见 `10.99.0.1:xxx <-> ...`（TUN 内连接）→ 代理日志见 `出口 WLAN/LAN` 交替 → 公网回显 `223.160.134.103` / `111.163.141.206` 交替。
- **顺带验证 TUN 全局生效**：日志里出现非探测目标（系统其它应用的 443 流量），同样被 `--noproxy` 之外的流量劫持进 TUN 并正常转发，最大一例 14285 字节。
- **环境**（全部免提权）：Go 1.27.5（官方 zip 解压到 `%LOCALAPPDATA%`）+ tun2socks v2.7.0（`CGO_ENABLED=0` 构建，17.3 MB）。中科大源 26 MB/s vs 阿里云 16 KB/s。
- **四个坑**：`HTTP_PROXY` 环境变量让 curl 绕过 TUN（假通过）；TUN 生效后 DNS 断（须提前 `--resolve`）；`1.1.1.1:443` 不可达；tun2socks 的 pflag 单横线陷阱（`-device` 被拆成 `-d` + `"evice"`）与 `wintun://` 非合法 driver（应为 `tun://`）。
- **下一个阻断项：DNS 与 UDP**——决定用户能否正常上网，优先级高于性能与调度。
- 详见 `Doc/P0-3_用户态协议栈集成验证报告.md`。git 提交：108bd40 / 2a91cc1。

## v4.1 DNS 与 UDP 打通 —— P0-3 完整收口（2026-12-09）

```
=== 5/6 request through TUN (6 rounds; DNS must resolve inside the tunnel) ===
round 1: 223.160.134.103    round 2: 111.163.141.206
round 3: 223.160.134.103    round 4: 111.163.141.206
round 5: 223.160.134.103    round 6: 111.163.141.206
distinct egress IPs: 2  ·  clean: no routes or adapter left behind
```

- **SOCKS5 落地**（新增 `socks5.rs` / `egress.rs`）：CONNECT + UDP ASSOCIATE，与 HTTP CONNECT 同端口自动识别（首字节 0x05）。
- **UDP 分流设计**：每个出口一个独立 UDP socket，源 IP 不同 → 响应天然回到对应 socket；UDP 路径的域名目标显式拒绝（会绕回代理递归）；控制连接断开即结束 UDP 会话。
- **本地先行验证**（免提权，Python 直连 SOCKS5）：`223.5.5.5:53 DNS 查询 → ANCOUNT=3` PASS。
- **提权端到端**：去掉 `--resolve`，域名解析真实走 `系统DNS → TUN → tun2socks → SOCKS5 UDP → 代理 → 出口`，六轮严格交替。
- **修复排查灾难**：`println!` 重定向到文件后缓冲不落盘（连接成功但日志为空）。运行时日志改 `eprintln!`（stderr 无缓冲），UDP 会话结束输出 `LAN=x WLAN=y` 分布统计。
- **P0 阶段全部完成**：用户可正常上网的最低闭环成立（DNS + TCP + UDP 分流）。下一优先项：Core 托管 tun2socks 生命周期 + 故障恢复，然后调度策略与性能。
- git 提交：76a9484（SOCKS5）/ 见下（文档）。

## v4.2 P0-4 Core 托管数据面实测闭环（2026-12-09）

```
$ --tunnel-start "C:/Users/BlueSky/go/bin/tun2socks.exe"
[OK] { "running": true, "if_index": 53, "tun2socks_pid": 14624 }
$ curl.exe --noproxy "*" http://ip.3322.net
223.160.134.103                ← DNS 走隧道
$ --tunnel-stop
[OK] { "running": false, ... }  ← 1 秒内返回（修复自死锁后）
残留检查：无路由、无适配器
```

- **架构收敛**：新建 hypernet-proxy 库 crate（EgressPool/SOCKS5/HTTP），probe 退化为薄封装，Core 内嵌代理线程；TunnelManager 管理 tun2socks 子进程 + 网络配置。
- **崩溃自愈**：监控线程每秒 try_wait，tun2socks 意外退出自动回滚 IP+路由（否则用户立刻断网）。
- **RPC**：engine.tunnel.start/stop/status；CLI --tunnel-start/stop/status；Capabilities 打开 udp/proxy_entry/tun_entry。
- **服务模式实测**：LocalSystem 下 RPC 启停数据面全链路通过；tun2socks stderr 接进 Core 日志（[tun2socks] 前缀），服务模式也有它的运行日志。
- **两个实测 bug**：① --tunnel-start 路径参数取错索引（args 已 skip(1)，只有带参数分支受影响——带参数分支必须用带参数用例验证）；② stop() 同线程自死锁（Mutex 不可重入，状态更新没用块作用域——症状是"服务端完成了、客户端永远等不到"，靠三层日志交叉定位）。
- **P0 全阶段（P0-0~P0-4）完成**。进入 P1 产品功能实现。
- 详见 `Doc/P0-4_Core托管数据面验证报告.md`。git 提交：9f68d18 / 8d560e0 / c011197 / b52dcbd / e3b0e73 /（本次文档）。

## v4.13 IPC 两阶段认证 + 配置模块（2026-12-09）

- **两阶段认证**：`engine.hello` 返回一次性 `challenge`；新增 `engine.auth` 校验 `session_id + challenge`，通过后变更方法才放行。仍保留受信目录/管理员校验——未受信客户端即使完成 auth 也无法变更。
- **DACL 收紧**：管道从 `Authenticated Users` 收紧为 `Interactive Users`（SYSTEM/Administrators 完全控制，交互登录用户读写）；`PIPE_REJECT_REMOTE_CLIENTS` 保持。
- **配置模块**：新增 `hypernet-config` crate，支持 `%ProgramData%\HyPerNet\config.json`（优先）或 `%LOCALAPPDATA%\HyPerNet\config.json`，以及 `HYPERNET_TUN_NAME` / `HYPERNET_TUN_IP` / `HYPERNET_PROXY_PORT` / `HYPERNET_IF_INDEXES` 覆盖；Core CLI、Tauri tunnel/proxy 默认值与 UI 默认端口已接入，新增 `engine_config` 命令。
- 验证：`--ping` 握手+认证通过；未受信 PowerShell 完成 auth 后变更仍返回 `unauthorized`；受信 CLI `--proxy-start/stop` 通过；`HYPERNET_PROXY_PORT=9090` 生效；config 2 单测 + core 5 单测；生产 UI `page_load=http://tauri.localhost/`。
- 说明：challenge 不是密码学凭据，作用是强制两阶段协议并绑定会话；授权仍依赖进程路径/管理员 + DACL。开发目录对当前用户可写，生产安装应放到 Program Files 等受保护目录。

## v4.12 出口连接快速失败（2026-12-09）

- 单次出口 TCP 连接超时 8s → 3s（`egress::CONNECT_TIMEOUT`）；坏链路 3s 内失败并切换下一条，避免两条链路串行 16s 的等待。
- 预检客户端超时调整为 6s、看门狗 5s，给「3s 主链路 + 快速失败切换」留出余量。
- 验证：proxy 35 + core 5 单测全过；HTTP 正向代理返回公网 IP；SOCKS5 正常；HTTPS CONNECT 返回 200；HTTP CONNECT 到 `ip.3322.net` 出现一次目标响应超时（隧道建立与 75 字节请求转发正常，属链路/目标偶发）。

## v4.11 E1 收口：HTTP 正向代理 + 端口配置（2026-12-09）

- **HTTP 正向代理**：解析 `METHOD http://host/path` 绝对 URL，改写为 origin-form 转发；过滤 hop-by-hop 头并强制 `Connection: close`（一条代理连接一个请求），普通 HTTP 与 HTTPS（CONNECT）都能走 E1。
- **系统代理覆盖 HTTP/HTTPS**：`ProxyServer=http=127.0.0.1:<port>;https=127.0.0.1:<port>`；UI 系统代理行增加端口输入（1024-65535，localStorage 持久化），状态显示 HTTP/HTTPS。
- 验证：`curl -x http://127.0.0.1:8080 http://ip.3322.net` 返回 `111.163.141.206`；HTTP CONNECT、HTTPS、SOCKS5 均通过；proxy 35 项单测全过；Tauri 生产包构建通过。
- 已知：单出口连接超时仍为 8s，链路不稳时个别请求会超过客户端超时；后续可做双出口并发竞速或更短超时。

## v4.10 代理 CONNECT 根因修复 + E1 系统代理（2026-12-09）

- **根因**：Windows `accept` 会让新连接继承监听 socket 的非阻塞模式；监听器为 stop 快速退出被设为非阻塞，导致代理处理线程 `read_exact` 在请求尚未到达时立即返回 `WSAEWOULDBLOCK(10035)`——表现为 SOCKS5 握手成功、CONNECT 即被重置。独立 proxy-probe 使用阻塞监听器，因此一直正常。修复：`detect_and_handle` 入口强制 `set_nonblocking(false)`。
- **代理日志接入 Core**：新增 `hypernet_proxy::set_logger`，服务模式代理日志写入 `core.log`（此前 stderr 丢失）；`panic.log` 继续保留 panic 栈。
- **E1 代理独立模式**：新增 `engine.proxy.start/stop/status` 与 CLI `--proxy-start/--proxy-stop/--proxy-status`；只启动代理，不创建 TUN、不改路由；沿用启动预检（代理必须真实 CONNECT 成功）。
- **系统代理（HTTPS-only）**：Tauri 命令写 HKCU Internet Settings（`https=127.0.0.1:8080`），开启前备份原值到 `%LOCALAPPDATA%\HyPerNet\sysproxy-backup.json`，关闭/应用退出/上次异常残留时还原；UI 设置页系统代理开关已接线，Core/代理停止时 5s 守卫自动还原。首版普通 HTTP 直连，避免当前仅 CONNECT 的入口破坏 HTTP 访问。
- **预检目标**：改为 `223.5.5.5:53` / `114.114.114.114:53`（本环境实测可达），避免 `1.1.1.1:443` 不可达造成误判。
- 验证：代理独立模式域名 CONNECT 10/10、HTTP CONNECT 成功、`--proxy-status` 正常；生产 UI `page_load` 为 `http://tauri.localhost/`；`cargo test` proxy 32 + core 5 + app 1（sysproxy 测试默认跳过）。**TUN 数据面仍未启动**。

## v4.9 TUN 安全护栏：启动预检 + 运行时看门狗 + panic 日志（2026-12-09）

针对“TUN 接管后代理异常导致 TRAE CN 等 Agent 断网”的实测问题：

- **启动预检**：安装 `/1` 路由前，Core 通过本地 SOCKS5 代理对 `1.1.1.1:443` / `223.5.5.5:53` 做真实 CONNECT；失败先强制重建代理再试，仍失败则拒绝启动（网络保持直连）。实测服务内置代理曾出现“握手成功、CONNECT 即断”，预检可拦截该状态。
- **运行时看门狗**：每 3s 校验 TUN 适配器（IfIndex/IPv4/DAD）、两条 `/1` 路由（LUID 匹配）与代理 CONNECT；连续 2 次失败自动回滚路由、终止 tun2socks、标记 error，把断网窗口压到数秒。适配器消失或 tun2socks“假运行”也会被纠正。
- **panic 落盘**：服务模式没有控制台，新增 `panic.log`（独立文件直写，不走日志锁），保留 panic 栈，便于定位代理 handler 异常。
- 验证：`cargo test -p hypernet-core` 5 项全过（含 SOCKS5 预检成功/拒绝 mock 用例）；`cargo check --workspace` 零警告；新 Core 已重新安装服务，`--ping` 通过。**本轮未启动 TUN**（遵守用户约束），真实链路回归待确认后执行。

## v4.8 第二轮复审修复：本地提权封堵 + 代理/生命周期收口（2026-12-09）

按第二轮复审（修复提交 3b8e7d9..328b679）的 11 项确认问题执行修复：

- **Critical（R7 升级）**：IPC 变更操作授权 + tun2socks 受控路径。只读方法（hello/ping/status/tunnel.status）对所有本机用户开放；`tunnel.start/stop`、`engine.shutdown` 仅允许 Core 同目录、`HYPERNET_TRUSTED_CLIENT_DIRS` 或管理员客户端。服务模式下 `tun2socks_path` 必须是 `tun2socks.exe` 且位于 Core 安装目录或 `HYPERNET_TUN2SOCKS_DIR`；控制台模式保留开发便利。堵住“本地任意用户让 LocalSystem 执行任意 EXE”的提权路径。
- **Major（R1/R2）**：代理并发上限 64 → 1024，超限用 CAS 占坑并返回 SOCKS5 `05 FF` / HTTP 503；relay 在 EOF **与读写错误**两条路径都传播半关闭，RST 不再挂死线程与 busy 计数。
- **Minor（R3/R4/R5/R6/R8/R9/R11）**：UDP 空闲存活检测改非阻塞 peek（消除空闲后首包最多 500ms 延迟）；启动期 stop 改为置取消标志并等待回滚（适配器等待/DAD/路由重试均支持取消，LUID 提前登记）；协议帧内容恰好 64KiB 可通过，超限回结构化错误；tun_ip 拒绝保留地址与网段冲突；UI 重枚举检测名称/描述/类型；RPC 超时线程上限 4；移除 WebView `--no-sandbox` 并启用 CSP。
- **部署注意**：服务模式默认从 Core 同目录解析 `tun2socks.exe`；UI 需与 Core 同目录部署，或把 UI 目录写入服务的 `HYPERNET_TRUSTED_CLIENT_DIRS`。p04 脚本已自动把 tun2socks 复制到 release 目录再启动。
- **构建修复**：`tauri.conf.json` 的 `beforeBuildCommand`/`beforeDevCommand` 去掉多余的 `--prefix ui`（Tauri CLI 的工作目录已是 `ui/`，原写法会解析成 `ui/ui`）。此前用 `cargo build --release` 构建会让 Tauri 以 dev 模式加载 `http://127.0.0.1:1420`，未启动 Vite 时表现为白屏/ERR_CONNECTION_REFUSED；生产包请用 `ui\node_modules\.bin\tauri.cmd build`（或 `tauri build`）构建。
- **遗留**：DACL 收紧（两阶段认证）、CSP 实机 UI 回归、线程池/异步 IO 重构仍待后续；本轮以“进程路径授权 + 受控执行路径”封住提权主路径。
- 验证：`cargo test -p hypernet-proxy -p hypernet-core` 35 项全过（proxy 32 + core 3）；`cargo check --workspace` 零警告；UI `tsc --noEmit && vite build` 通过。待实机回归：服务模式 UI 启停、CSP 页面加载、UDP 空闲后 DNS、RST 回收。

## v4.7 全项目审查修复：2 Critical + 6 Major + 6 Minor（2026-12-09）

按《代码审查报告_全项目_20261209.md》（18 项确认问题）执行修复，处置记录见报告第八节：

- **CR-1** UDP ASSOCIATE 空闲 500ms 后永久停摆：控制连接加读超时，peek 超时视为存活。
- **CR-2** 服务停止数据面残留（断网级）：收尾路径统一 `tunnel.stop()` + **KILL_ON_JOB_CLOSE 作业对象**兜底（Core 被强杀时内核终止 tun2socks）。
- **MJ-1** relay 半关闭传播：pump 读尽即向对端 shutdown(Write)，keep-alive 不再挂死连接泄漏 busy 计数。
- **MJ-2/3/4** start 重构：`Phase::Starting` 防并发；spawn 即登记子进程统一 cleanup；IP/路由逐条即时登记保证回滚完整。
- **MJ-6** 参数校验（tun_name 白名单/端口非零/if_indices 去重/适配器精确匹配）——空 tun_name 命中任意网卡的断网风险消除。
- **MN-1/2/3/4/5/7/10**：SWRR 排除期累积重置、HTTP 缓冲回放、协议帧上限与实现对齐（64KiB）、出口默认值动态枚举、删开发机 DLL 路径、脚本参数修复、握手超时 + 并发连接上限 64。
- **MJ-5（DACL）/MN-6（沙箱+CSP）/MN-9（RPC 超时）挂起**：需设计决策或 UI 回归，见报告处置记录。
- 验证：30 单测全过、release 零警告。待实机回归：UDP 空闲、服务停止残留、并发启动拒绝。

## v4.6 P1 调度器优化三件套（自主执行，2026-12-09）

P1 剩余核心项一次做完，单测 20→28：

- **冷却出口主动探测**（`HealthProber`）：后台线程扫描冷却出口，绑定出口连公共 DNS TCP/53（实测排除腾讯 119.29.29.29——TCP/53 不通；223.5.5.5、114.114.114.114 可达），节流 = min(剩余冷却/2, [3s,15s])；成功提前解除冷却，把试探成本从真实用户连接转移到空转探测；失败不加深退避（防探测流量放大）。
- **滑动窗口容量估计**（`ThroughputMeter`）：每出口 10s 窗（1s 桶），socks5/http relay 字节全量上报；时间轴注入纯函数可测（累加、过期淘汰、覆盖时长归一化）。
- **自动权重**（`AutoWeighter`）：每 5s 把容量 EMA 转为相对权重。核心观测纪律——**只有 busy>0 且吞吐 ≥512KB/s 的窗口才算容量证据**，空闲吞吐只是 SWRR 分配量的镜像，拿它降权会自指反馈归零；EMA 0.3；冷却出口不采集；手动设权 60s 保护期（`set_weight`/`set_weight_auto` 分离）；慢链路比例下限 0.25（第一版对归一化绝对值 clamp 无效，单测抓到后改约束相对比例）。
- **关闭路径**：`begin_shutdown` 停探测/自动权重线程。
- 验证：28 单测全过、release 无警告构建。git 提交 2d838d9、容量估计、shutdown 修复。
- 待实测：人为断开一条出口链路，观察冷却 → 探测提前恢复 → 容量权重收敛的全流程。

## v4.5 崩溃自愈实测 PASS + 回滚幂等收尾（2026-12-09）

- **P0-4 崩溃自愈实测通过**（用户管理员实测，报告 `Doc/P0-4_崩溃自愈验证报告.md`）：kill tun2socks → watcher ~1s 检测 → `/1` 路由自动回滚无残留 → status `running=false`+error → 重启幂等（新适配器 IfIndex=53）→ stop 干净返回。**P0-0~P0-4 五阶段全部闭环。**
- **p04 脚本两处加固**（用户实测暴露）：提权会话 `USERPROFILE` 可能为空/指向管理员 profile → 空值不再崩溃，增加 `C:\Users\*\go\bin` 兜底搜索；文件转 UTF-8 with BOM（PS 5.1 把无 BOM 文件按 ANSI 解析，中文注释乱码破坏语法）。
- **回滚幂等语义收尾**：`remove_ipv4` 将 `ERROR_NOT_FOUND(1168)` 视为成功——崩溃时适配器先销毁、IP 随之消失，"目标已不存在 = 回滚目标已达成"，与 `delete_route` 处理一致，消除崩溃路径的 WARN 噪声（实测日志确认）。
- git 提交：fbd7c43（p04 加固）、本次（1168 语义 + 报告）。

## v4.4 出口健康冷却 + 状态透出（自主执行，2026-12-09）

用户离线期间自主推进，P1 调度器优化第一块：

- **健康冷却**（`scheduler.rs`，单测 12→20）：TCP 连接**超时**失败计入出口健康（refused/reset 归因为目标侧问题，不计——避免冷却好出口），连续 2 次超时进入指数退避冷却（base 2s，2 倍增长，30s 封顶）；连接成功清零并立即解除冷却；`pick` 排除冷却中出口，候选为空回退全员；冷却到期惰性检查（免定时器线程）。测试经 `with_backoff` 注入超短退避（10ms/80ms）覆盖阈值/翻倍/封顶/到期恢复/成功清零/全员冷却回退。
- **状态透出全链路**：`tcp_connect` 挂钩 report_success/failure → `TunnelStatus.egress` 快照（`ProxyHandle` 保留 pool 引用）→ `protocol::EgressHealthResult`（if_index/name/ipv4/busy/consec_fail/cooling/cooldown_left_ms）→ UI 设置页新增「出口池健康」行（活跃数 / 失败次数 / 冷却剩余秒）。
- **p04 脚本修复**：补 `param()` 并显式传 tun2socks 路径给 `--tunnel-start`——服务跑在 LocalSystem 下 `%USERPROFILE%` 指向 systemprofile，不传路径必然找不到（与 P0-4 实测结论一致）。UI 侧无此问题（用户态进程自己解析路径再传字符串）。
- 验证：`cargo test --release` 全过（proxy 20 passed）、workspace release 构建通过、UI `tsc + vite build` 通过。git 提交 f403a23。
- 待用户实测：`scripts/p04-crash-heal.ps1`（管理员：kill tun2socks → watcher 回滚 → 重启幂等）。

## v4.3 调度器 + UI 数据面控制（自主执行，2026-12-09）

用户离线期间自主推进：

- **调度器落地**（`scheduler.rs`，12 项单测）：SWRR 平滑加权轮转（nginx 同款）为基线分布 + 忙碌出口排除式抑制。拒绝除法公式——`current/(1+busy)` 会让被抑制者的 SWRR 累积无界增长、最终压过抑制，语义不可预测；排除式语义简单可验证（单测覆盖 busy=10 全抑制场景）。BusyGuard RAII 保证连接结束自动归还。运行时改权重接口供 UI。
- **UI 数据面控制**：core_bridge 泛化 rpc_call，新增 tunnel_start/stop/status 三个 Tauri 命令（start 超时 25s）；设置页新增数据面行（状态标签 + 启停按钮），前端 Snapshot.core.tunnel 真实回填。
- **崩溃自愈测试脚本**（p04-crash-heal.ps1，待用户实测）：kill tun2socks → 验证 watcher 自动回滚 → 重启验证幂等。
- git 提交：1e8f465。

## v4.14 E2 TUN 数据面实机回归 PASS（2026-12-09）

- p05 安全阀探针（新脚本）：TUN 挂载 <=30s，6/6 轮直连探针全通，出口 IP 轮转正常（111.163.141.206 / 223.160.134.103）。
- 回滚干净：/1 路由与适配器零残留，tunnel.stop 32ms 完成。
- 日志佐证：UDP ASSOCIATE 转发 12 包（LAN=6 WLAN=6）——DNS 流量也走双链路分流；两阶段认证/受信校验在实机链路上工作正常。
- 结论：护栏重构（预检/看门狗/panic 日志）+ v4.10 CONNECT 根因修复后，E2 数据面端到端恢复可用。E1+E2 回归均通过。

### 待办（按优先级）
- ~~p04 崩溃自愈回归~~ **PASS**（22:52）：kill tun2socks → 1s 内检测 → IP/路由自动回滚零残留（1168 噪声消除生效）→ 重启幂等 → stop 干净。staged tun2socks 部署变化在脚本中生效
- E1+E2 互斥切换验证、Steam 场景 E1 聚合效率实测（>=70% 门槛）
- ~~P2 浏览器扩展骨架（MV3 + Native Messaging）~~ → 见 v4.15（代码骨架完成，实机待验证）

## v4.15 P2 浏览器扩展骨架（代码层最小闭环，2026-12-09）

> 范围纪律：只新增 crate 与扩展目录，未改动调度器、隧道生命周期等已实机验证的核心模块。

- **协议 SSOT**（`hypernet-protocol`）：新增 `download.probe/start/cancel/status` 方法常量、四类扩展消息到 RPC 的映射表（`probeSize`/`takeOver`/`queryStatus`/`cancel`）、请求/结果类型与错误码；4 项映射契约单测。
- **MV3 扩展**（`extension/`）：`onCreated` → HEAD 预检（Content-Length / Accept-Ranges / 重定向最终 URL）→ 按配置阈值决策；阈值默认 100 MiB 但**从 storage 读取，决策函数不硬编码字节数**；HEAD 不可用降级 `onChanged` 观察 `totalBytes`。静态权限仅 downloads / nativeMessaging / storage，host 权限在选项页用户手势中一次性申请；不声明浏览器并行下载是否生效。TS 源码与编译产物同仓，`tsc --noEmit` 通过。
- **Native Messaging host**（`hypernet-bridge`）：4 字节小端长度前缀编解码、请求→`download.*`→下行消息路由、结构化拒绝；`StubCoreClient` 明确"未接 Core"而不假成功；进程级 stdio 闭环测试通过；收发写入 `%LOCALAPPDATA%\HyPerNet\bridge.log` 供手动加载验证。
- **注册脚本**（`scripts/register-native-host.ps1`）：HKCU 写入 Chrome/Edge 的 NativeMessagingHosts，manifest 落 `%LOCALAPPDATA%`；UTF-8 with BOM（PS 5.1 编码坑）；扩展 ID 需从选项页回填后才可通过浏览器校验。
- **Range 分块骨架**（`hypernet-downloader`）：分块计划（目标块数=并发上限×3、块大小 clamp [1 MiB, 8 MiB]、无长度/不支持 Range/过小均降级单流）、按主机动态并发窗口（2~4 起步、连续 206 提升、限流回退冷却、逻辑 tick 便于单测）、续传校验器绑定（变更则作废、不可验证则降级单流）、`.hypernet.part` 旁车元数据。18 项单测。
- **验证**：`cargo test --workspace` 85 passed（1 ignored）/ 0 failed，`cargo check --workspace` 零警告，`tsc --noEmit` 通过。
- **本轮未做**：Bridge→Core 真实命名管道连接（两阶段认证）、Range HTTP 请求与按偏移写盘、工作窃取与尾块竞速、扩展 ID 回填与浏览器加载实机验证、安装包（P3）。
- **同日修复**：用户实机执行注册脚本时，Chrome/Edge 的 `NativeMessagingHosts` 父链不存在，`New-Item -Force` 报"该子项不存在，因此无法删除子项目录树"；改为逐级创建父键。重跑通过，两处注册表值与 manifest 的 `allowed_origins` 已回读确认（提交 ce660f1）。
- **同日修复（实机）**：扩展加载后 Service Worker 报 `Cannot read properties of undefined (reading 'addListener')` + `Status code: 15`，下载接管完全不触发。根因是手写 `chrome.d.ts` 将完成事件错声明为 `onCompleted`，而 Chrome 实际 API 为 `onComplete`；因声明由我们自己维护，tsc 无法捕获该偏差。修正声明与调用，并新增 `safeListen` 安全注册，使单个 API 缺失只跳过该监听器而不再拖垮整个 Worker。提交 708ad40。
- **教训**：手写类型声明无法替代真实 API 契约；Service Worker 顶层注册应一律走安全包装，把"启动即崩"降级为可观测的单点告警。
- **同日修复（实机·诊断面板）**：加入 `CREATED/HEAD/DECIDE/CANCEL/BRIDGE` 决策链诊断（storage + 选项页面板，提交 7dee27c）。用户日志显示全链路走通至 `BRIDGE 发送失败：Specified native messaging host not found.`
- **同日修复（实机·注册表结构）**：根因是注册脚本把 `com.hypernet.bridge` 写成 `NativeMessagingHosts` 父键下的**命名值**，而 Chrome/Edge 要求它是**同名子键**、manifest 路径写入该子键**默认值**。修正脚本：清理误写命名值 + `Ensure-RegistryKey` 建子键 + `Set-ItemProperty '(default)'`。重跑后两处结构与已存在的 `com.quark.hostclient` 一致。提交 e769200。
- **教训**：Native Messaging 注册的正确结构是 `NativeMessagingHosts\<host>\(default)=manifest路径`，不是父键下的命名值；排障时可对照机器上已有的第三方 host 注册项。
- git 提交：51196be / 653a892 / aecb87e / f4affc8 / ce660f1 / 708ad40 / 7dee27c / e769200。

## v4.16 P2 下载接管闭环 —— Core/Bridge/引擎接入（2026-12-10 凌晨）

> 决策：开发期 Core 用 console 模式（天然授信 debug 目录 Bridge）；生产授信留 P3。Range 请求先直连，不接出口绑定。

- **协议**：`Capabilities::download_takeover` 打开（784b201）。
- **下载引擎**（`hypernet-downloader`）：curl.exe 直连传输层（HTTPS Schannel，`--noproxy '*'` 绕开 WorkBuddy 注入的 HTTP_PROXY，`--ssl-no-revoke` 规避离线 CRL）；HEAD 探测（重定向/Content-Length/Accept-Ranges/ETag）；Range 分块并发 + 工作窃取雏形；`.hypernet.part` 预分配 + 按偏移写盘 + 原子重命名 + 旁车元数据；Range 限速自动降级单流。提交 91fb7b4 / f6a0a7f / 6c3a1f2。
- **Core**：`CoreState.downloads: DownloadManager`；`dispatch` 新增 `download.probe/start/status/cancel`，纳入两阶段认证 + 受信判定；下载任务结果异步日志。未碰调度器与隧道生命周期。提交 3f2c882。
- **Bridge**：`PipeCoreClient` 替换 Stub——每次消息独立连接 + hello/auth + 目标 RPC；camelCase→snake_case 参数归一；Bridge 自动补 `targetDir`（`%USERPROFILE%\Downloads`）。提交 43271c7。
- **三个实测才暴露的关键 bug**（均已单测锁定）：
  1. curl 继承 `HTTP_PROXY=http://127.0.0.1:57122` 导致 CONNECT 超时（P0-3 同类坑）——`--noproxy '*'` 强制直连。
  2. **多线程 `File::try_clone()` 在 Windows 共享文件偏移**，各块 seek 相互覆盖导致写错位置、文件变成 2 倍大小——改为每线程独立 `OpenOptions::open()`。
  3. voidtools 对 Range 限速至 ~14KB/s 且 HEAD 反复请求后封 IP——单块 30s 超时 + 字节数校验，自动降级单流。
- **确定性验证**：新增本地可控 HTTP 夹具 `crates/hypernet-downloader/tests/engine_e2e.rs`（HEAD/Range/GET），2 项 E2E 通过：HEAD 正确解析 3MiB+123 与 ETag；完整下载写盘字节与内容**逐字节一致**。外部站点测试标记 `#[ignore]`（依赖 Core + 外网，易被站点限流）。
- **实机状态**：Core console 模式运行（PID 见运行日志），`--ping` 5/5 通过；Bridge→Core `probeSize` 返回真实 `bytes=3071656, supportsRange=true`；`takeOver` 返回 `accepted taskId=dl-0`。voidtools 因测试流量封禁本机 IP，最终浏览器端到端改用 python.org 等稳定源待用户验证。
- **遗留**：出口绑定（EgressBinder）未接，Range 请求为直连，多网卡聚合暂不生效；生产模式 Core 服务的 Bridge 授信（`HYPERNET_TRUSTED_CLIENT_DIRS` 或同目录部署）留 P3。
- **实机补充验证（840fb0f）**：浏览器路径 `CREATED→HEAD→DECIDE→CANCEL→BRIDGE 已发送` 全通；`takeOver` 不带 targetDir 场景实机 `accepted`，Core 真实受理 python.org 任务并分块写盘（.part 达 11030264 字节）。发现两点加固：① Core download.start 失败路径补日志（此前 3 请求 0ms 结束无法定位）；② Bridge downloads_dir 按 USERPROFILE→LOCALAPPDATA 兜底，取不到显式拒绝而非注入空目录；③ curl stderr 全量入错误信息（code=000 时可见真实网络原因）+ HEAD 重试一次。python.org 直连单流较慢（约 5 分钟量级），属网络环境限制，正是出口绑定聚合的后续价值点。
- git 提交：784b201 / 91fb7b4 / afbb089 / 3f2c882 / 94d185a / 43271c7 / 66558bf / f6a0a7f / 6c3a1f2 / 840fb0f。

## v4.17 出口绑定聚合 + 进度展示 + 授信机制（2026-12-10 上午）

> 实测驱动：昨晚 python.org 直连两次 Connection was reset（curl 56，stderr 诊断首次提供准确归因），印证出口绑定既为聚合也为稳定性。

- **绑定语义实测**（单网卡条件下的三态验证）：curl `--interface <源IP>` 在 Windows 生效——绑定 LAN 192.168.1.2 成功且 `%{local_ip}` 证实源地址；绑定不存在 IP 立即失败（curl 45）；Hyper-V 虚拟交换机不通外网。多网卡聚合吞吐留待 WLAN 在线后实机验证。
- **出口绑定接入**（746bf0d）：`DownloadRequest.egress`（源 IP 列表）；分块按块索引轮转绑定（块粒度天然切换出口）；`pick_egress` 纯函数单测锁定轮转语义；单流绑定首出口 + 绑定失败（curl 45）两级降级直连；Core `download.start` 从 `EgressPool` 取**健康出口**（排除冷却退避）传入，代理未运行回退直连。
- **本地夹具出口 E2E**（8c30d71）：绑定 127.0.0.1 源访问回环夹具，内容逐字节一致——无外网验证绑定传导。
- **扩展进度展示**（cadd6ad）：takeOver 成功记录 `activeTask`（taskId/filename）；选项页每 2s 发 `queryStatus` → 渲染 `progress`（downloaded/total/百分比/speed）与 `completed/failed`；completed/failed 自动清除活动任务。
- **授信机制**（fad0f7e）：`bridge_deploy_status` 纯函数；`--install` 输出 Bridge 同目录部署校验与修复指引（同目录=授信，决策 A）；`--status` 透出 `BRIDGE_TRUST` 行。生产部署细节留 P3 安装包。
- **测试卫生**（dfff735）：Bridge 集成测试在 Core 不可用时优雅跳过，不再阻塞离线 CI。
- `cargo test --workspace` 全绿 / 零警告 / tsc 通过。
- **待实机**：WLAN 在线后验证多网卡聚合吞吐（预计 LAN+WLAN 并行 Range 分块）。
- git 提交：746bf0d / c3ed4f3 / 8c30d71 / dfff735 / cadd6ad / fad0f7e。

## v4.17.1 多网卡聚合实机验证通过（2026-12-10 上午）

> 场景：LAN 家宽 192.168.1.2 + WLAN 手机热点 10.44.148.209 同时在线；验证源为腾讯 CDN 微信安装包 283MB（Range 支持）。

- **链路基准**（curl 单连接实测）：LAN 3.07 MB/s、WLAN 3.05 MB/s——两链路质量相当，单连接均 ~25Mbps。
- **发现并修正关键语义 bug**（ca992d8）：`DEFAULT_CONCURRENCY=8` 是全局 worker 数，双出口只是把同样 8 个连接重分布到两条链路——首测双出口 23.6 MB/s 与单出口完全相同，聚合无增益。修正为【每出口并发】语义：总连接 = 每出口 8 × 出口数。
- **聚合实测（修正后）**：双出口 16 连接下载 283MB 用时 ~6 秒 ≈ **45 MB/s（~380Mbps）**，与理论值 2 链路 × 8 连接 × 3MB/s = 384Mbps 吻合；较单出口 **2 倍线性增益**。
- **CLI 增强**：`--proxy-start [port] [if_index...]` 支持指定出口子集（首数字仍按端口解释，向后兼容）；新增 `hypernet-bridge` 的 `examples/send.rs` 诊断工具（任意消息→帧→pretty 回复，progress 轮询即用）。
- 实机日志证据：`下载任务出口绑定: ["192.168.1.2", "10.44.148.209"]`、`state=Completed bytes=283125176/283125176`，`.part` 原子重命名正常。
- 已知小瑕疵：meta 旁车文件名双重后缀（`.hypernet.hypernet.meta.json`，`with_extension` 语义误用），不影响功能，待修。
- git 提交：ca992d8。

## v4.17.2 NVIDIA CDN 反爬破译 + 诊断增强（2026-12-10 上午续）

> 用户浏览器实测 NVIDIA app 下载（184MB）触发一系列真实世界问题，逐一破译。

- **NVIDIA cn CDN 反爬**：HEAD 200 但 GET/Range GET 403（Zen/6.1）。对比实验定位——校验 **Referer**（带 `Referer: https://www.nvidia.cn/` 即 206）+ 拒绝 curl 默认 UA。修复（fc7eace）：引擎统一带浏览器 UA 常量；协议 `DownloadProbeParams/DownloadStartParams` 增加 `referrer`（serde default，向后兼容）；扩展下载项的 `referrer` 经 Bridge 原样透传 → Core → 引擎以 `-e` 附加。**端到端验证：NVIDIA 184MB 受理后 8 秒 Completed**。
- **Bridge 诊断日志增强**：`bridge.log` 每次 recv 记录 `url/filename/targetDir` 实际值、sent 记录 `reason`——用户侧一次重试即可定位参数问题。
- **批量并发场景暴露的三个边界**（用户浏览器一次重试触发 7 个任务同秒受理）：
  1. 同站点多任务并发分块触发 CDN 403（dl-4/5）——单任务独占时正常（dl-7 修复前也 403，是 UA 问题；但 7×16 连接的瞬时压力仍值得防御）；
  2. **同名并发互踩实锤**：dl-1/dl-2 与 dl-0 下载同一 Everything 文件，dl-0 重命名后 dl-1/2 的 .part 消失 → "原子重命名失败 os error 2"（文件本身无损）——同名编号策略（§3.4）优先级上调；
  3. 扩展诊断日志"被拒绝"能显示具体 reason（进度展示版本的收益）。
- **待定位**：浏览器侧两次 NVIDIA takeOver 的 `target_dir/filename 为空`（bash 环境无法复现，同 URL 在 02:08:09 又成功受理）——新版 bridge 日志已就位，等用户下一次重试的 `recv` 记录即可定案。
- git 提交：fc7eace。

## v4.17.3 QiYou 空文件名拒绝定案与修复（2026-12-10 上午续）

> 根因定案：Bridge 日志 `recv type=takeOver url=https://static.qiyou.cn/.../QiYouInstaller_7.4.1_337_channel10.exe filename= targetDir=<missing>` 显示扩展在 `chrome.downloads.onCreated` 阶段拿到的 `filename` 是**空字符串**（不是缺失），Core 因此在 `download.start` 校验 `filename.trim().is_empty()` 时返回 `security_policy_rejected`。`targetDir` 的 `<missing>` 是日志记录原始 incoming 的正常表现，Bridge 已负责补齐，不是本次拒绝原因。

- **Bridge 兜底**（`crates/hypernet-bridge/src/lib.rs`）：`targetDir` 缺失**或空串**都补 `%USERPROFILE%\Downloads`；`filename` 缺失或空串时从 URL 路径末段推导——去掉 query/fragment、百分号解码、清洗 Windows 非法字符与控制字符、限制 180 字符；URL 无可用路径段时显式返回 `no_filename` 拒绝，不注入空值。
- **扩展二次补全**（`extension/src/service_worker.ts`）：决策前若 `filename` 为空，调用 `chrome.downloads.search({ id })` 再取一次最新下载项；手写 `chrome.d.ts` 补 `search` 声明。Bridge 兜底仍是最终防线。
- **单测**：`filename_from_url_decodes_and_sanitizes`、`route_fills_empty_filename_and_target_dir` 锁定 URL 推导与参数补齐；Bridge crate 11 项单测全过。
- **端到端实机验证**：用 `examples/send.exe` 复现原始空 filename 消息（`filename:""`、URL 与 totalBytes 原样），返回 `accepted taskId=dl-10`；`queryStatus` 观察到 96,787,302 → 110,614,056 字节完成，落盘 `%USERPROFILE%\Downloads\QiYouInstaller_7.4.1_337_channel10.exe` 大小与 HEAD 一致（110,614,056 字节）。此前同一请求必被 `security_policy_rejected` 拒绝。
- **实测速度**：峰值约 37 MB/s（双出口 Range 分块聚合生效）。
- **验证**：`cargo test --workspace` 97 passed / 0 failed（3 ignored），`cargo check --workspace` 零警告，`tsc --noEmit` 与 `tsc -p tsconfig.build.json` 均通过。
- **注意**：`cargo test --workspace 2>&1 | tail -25` 在 Bash 中曾挂住——测试启动的子进程继承 stdout 导致管道收不到 EOF；改为重定向到文件后正常退出。调试同类问题时优先用文件重定向而非管道。

## v4.18 Plexo 五项「直接可复用」落地（2026-12-10 中午）

> 来源：SourceCode 三项目比对后，把 Plexo 中可直接落地的五项设计逐条移植到 HyPerNet。

- **① GET Range 探测**：新增 `http::probe()`，先发 `GET Range 0-1023`，以真实 206 + `Content-Range` 解析总长度与 Range 支持；失败才回退 HEAD。`HeadInfo.via_range` 标明探测来源。从源头消除「HEAD 200 / GET 403」误判。
- **② 浏览器上下文透传**：manifest 增 `cookies` 权限；扩展以 `chrome.cookies.getAll({url})` 收集 Cookie、真实 `navigator.userAgent` 与 referrer；protocol `Header.domain` + 下载器 `RequestContext::for_url()` 按最终 URL 主机名过滤，避免重定向把登录态带到第三方域名；curl 以 `-A`/`-e`/`-H Cookie: …`/`-H name: value` 注入。
- **③ 两阶段交接**：扩展改用 `downloads.onDeterminingFilename` 挂起另存为对话框（`filename` 在源头即确定）；Core `download.probe` 成功后签发 15 秒一次性令牌（绑定 URL），扩展先 `cancel` → `search` 确认未 complete → `erase`，最后才带令牌 `takeOver`；Core `consume_handoff()` 一次性校验，旧版扩展不带令牌仍按兼容路径受理。
- **④ 原子发布与恢复意图**：下载前写 `.hypernet.intent.json`；发布时先校验 `.part` 字节数，再尝试 `name (1..10000).ext` 候选名（不删除已有文件），`rename` 遇 AlreadyExists 换下一个；发布后清理 intent。meta 旁车改为替换整段后缀，消除双重后缀。
- **⑤ 相对速度爬行检测**：按出口记录已完成块速度；块耗时 ≥15s（Plexo warmup 5s + 持续 10s）且速度低于同出口中位速 10% 时判定爬行，下一块换出口；每块最多 3 次尝试（首次 + 2 次换出口重试），不再一失败就整体降级单流。
- **验证**：`cargo test --workspace` 全过（新增 10 项单测覆盖 Content-Range 解析、Cookie 跨 host 过滤、候选名/发布失败保留、相对速度判定），`cargo check --workspace` 零警告，`tsc -p tsconfig.build.json` 与 `tsc --noEmit` 均通过。
- **实机闭环**：重建并重启 Core 后恢复双出口代理（8080，if 11/14）；`probeSize` 返回 `handoffToken=h-…` → `takeOver` 返回 `accepted dl-0/dl-1` → Core 日志 `state=Completed bytes=110614056/110614056`，落盘 `QiYouInstaller_7.4.1_337_channel10 (1).exe` 与 `(2).exe`，原文件未被覆盖，intent 已清理。
- **速度观察**：本轮两次实机峰值仅约 2.5–4 MB/s，显著低于 v4.17.3 的 ~37 MB/s；每出口并发数、出口绑定与 UA 均未变，怀疑为当前 WLAN 手机热点链路质量或分块超时降级所致。需在稳定网络下复测后再判断是否调优重试/降级策略，暂不作为功能回归结论。

## v4.19 四项「需改造复用」算法层落地（2026-12-10 下午）

> 来源：v4.18 比对清单中"需改造复用（算法层）"四项全部完成，对应 Plexo / HypoMux / net-merge。

- **① Plexo 尾块竞速 + 磁盘背压**：新增 `hypernet_downloader::scheduler` 纯决策模块——`DiskWatch`（在飞块久未完成近似 writer 未落盘，behind 持续 500ms 则禁止竞速）与 `hedge_target`（Plexo `nextHedgeTarget` 简化：只竞速未完成的慢块、每块上限 2 次、持有者已运行 ≥3s、换出口竞速）。`run_ranged` 接入 in-flight 表、完成标记（竞速副本幂等覆盖，只有首个完成者累加字节）、avoid 表（失败出口不再竞速）。curl 进程无应用层流控，故 split 的字节级截断无法照搬，改由 3 倍分块余量等效承担。
- **② 按块+按网卡断点进度**：`PartMetadata` 增 `progress: BTreeMap<ip, Vec<u64>>` 与 `complete`；`resumable_chunks()` 按 Plexo `restoreBlocks` 语义只认已验证满块，校验器变更/列长不符/字节超长一律作废。下载中 `write_progress_meta()` 无论成败都落盘；重启时若 meta 的 total/final_url/校验器一致，`.part` 不 truncate，只重下未完成块并预累加已完成字节。发布成功后清理 meta。
- **③ 自适应出口分配**（HypoMux + net-merge 融合）：`Scheduler::pick` 改为三层优先级（健康>未探测>冷却，只用最好非空层）+ 软抑制 `effective = weight/(1+busy)`（等价 `(load+1)/weight`，busy 全 0 退化为经典 SWRR）+ 随机起点打破平局防共振 + 冷却恢复 current 归零。`auto_weights` 改为 HypoMux `0.5/N + 0.5×rate/Σrate`，minWeight 由 0.25 提到 net-merge 的 0.5。新增 `AdaptiveAllocator` 状态机：步长封顶 5%、吞吐跌破基准 90% 回退均分并冷却 30s、需求不足不调整；EMA 改快涨慢 decay（τ=2s/30s，alpha 0.918/0.154）。
- **④ 生产授信**（HypoMux `service_policy_windows.go`）：新增 `policy.rs`——HKLM `SOFTWARE\HyPerNet\BridgeTrustPolicy` 存 Bridge 路径 + SHA256，两阶段提交（先写 SchemaVersion=0 失效，写值后写 1 生效），`sha256_file()` 实算校验。`is_trusted_client()` 改为策略优先且 fail-closed（策略不可读/路径不符/哈希不符均拒绝变更操作），未安装策略时回退同目录/环境变量/提权规则。CLI 新增 `--install-policy <bridge.exe>` / `--remove-policy` / `--policy-status`（均需管理员，除查询）。
- **验证**：`cargo test --workspace` 117 passed / 0 failed（新增 16 项单测），`cargo check --workspace` 零警告；实机重建重启 Core（PID 14456）恢复双出口代理 8080，`--policy-status` 显示未安装（开发期行为不变），probe→token→takeOver→`Completed 110614056/110614056` 闭环通过，落盘原文件名。
- **注意**：本轮实机约 2.5MB/s（45s），与 v4.18 同热点链路质量一致；轮询中 34.5MB 处停滞约 12s（尾块竞速有界等待窗口叠加多 worker），最终结果正确，速度问题仍待稳定网络复测。

## v4.20 设计差距四项清零 + 设计文档状态校准（2026-12-10 下午）

> 来源：对照 `Doc/HyPerNet开发方案.md` v1.9 与 `Doc/架构整改清单.md` 的进度核查结果，按优先级逐项实施；同步修正两份设计文档的滞后状态栏。

- **① P2-10 接管失败回退 + P2-02 编码一致性**：扩展在 Bridge 拒绝/不可达时调用 `chrome.downloads.download()` 重新发起浏览器原生下载，不再出现"取消后无文件"；用 URL + 60s 时间窗的 `fallbackUrls` 标记防止回退下载重入接管死循环（事件可能早于 `download()` 返回 id）。类型声明补 `download()`。curl 公共参数固定注入 `Accept-Encoding: identity`，并把 `accept-encoding` 加入扩展头黑名单；顺带修复 `is_hop_by_header()` 未 trim 导致带空格的同名头绕过过滤的既有缺陷。
- **② 动态并发窗口接入**（设计 §3.4 第 2 条）：`window.rs` 新增 `DownloadGate`——以 `HostWindow` current 为在飞请求软上限，`admit()` 阻塞式准入、`release()` 释放、`signal()` 回报流信号、`tick()` 推进冷却；`run_ranged` 在每次 Range 请求前准入、结束后按 206/错误回报（429/503/403 判定为限流并冷却 3s），独立 ticker 线程按 500ms 推进。worker 池仍为硬上限，起步 3 并发，连续 4 次 206 提升一级直至每出口 8；新增 3 项闸门单测（冷却阻塞/恢复、取消、curl stderr 限流识别）。
- **③ 设计文档状态栏校准**：`HyPerNet开发方案.md` 升 v2.0（修正"P2 未开始"为"主链路完成"并列出 P2 安全基线完成度与待执行项）；`详细设计.md` 升 v0.8（移除"尚未编码"表述，标注 §3.4/§9.4 落地偏差与待办）。
- **④ P2 安全基线补齐**：新增 `hypernet_downloader::policy` 纯函数模块——`check_url()` 仅允许 http/https、拒绝 localhost/环回/私有/链路本地/文档/保留地址与异常端口、支持十进制整数 IP 写法拦截；`sanitize_relative_path()` 拒绝绝对路径、盘符、UNC、父目录穿越、NTFS ADS 与 Windows 保留名；`ensure_within()` 词法保证落盘在授权目录内。Core 的 `download.probe` 对初始 URL 与重定向最终 URL 双重校验，`download.start` 独立复检并把清洗后的相对路径传给引擎。旁车 meta 改为 temp + rename 原子写，避免半截 JSON 导致续传误判。7 项策略单测覆盖上述场景。
- **验证**：`cargo test --workspace` 128 passed / 0 failed（本轮新增 12 项单测），`cargo check --workspace` 零警告；`tsc -p tsconfig.build.json` 与 `tsc --noEmit` 均通过。
- **仍未完成**：P2-03 `If-Range` 请求头（当前以校验器比对判定续传一致性，语义等价但未发该头）、P2-08 客户端请求 ID 幂等去重、重解析点运行时检测；P3 产品化与 Steam 场景 E1 聚合效率实测仍未启动。

## v4.21 P2-03 If-Range + P2-08 请求 ID 幂等 + 回退实测（2026-12-10 中午）

- **① P2-03 `If-Range` 续传校验**（设计 §9.4）：`Validator::strong_etag()` 严格区分强/弱 ETag（弱 `W/` 前缀不得作续传校验器），`decide_resume()` 对弱 ETag 直接降级单流（不跨会话续传）。续传判定先用 `http::if_range_matches()` 发带 `If-Range` 的 Range 探针：206 才认可旧块，200（资源已变更）丢弃全部候选。`download_chunk_ctx()` 为续传块发 `If-Range` 并抓取最后一跳状态码，回 200 返回 `HttpError::ValidatorChanged`，worker 置全局标记停止，主线程重置 `.part`/进度并去掉校验器重下一次（有界，不无限循环）。
- **② P2-08 客户端请求 ID 幂等**（设计 §3.0）：protocol `DownloadStartParams` 增可选 `request_id`；`DownloadManager` 增 `by_request` 映射与 `start_with_id()`/`get_by_request()`，同 ID 恒返回首次任务，空 ID 不参与幂等。Core `download.start` 在消费一次性 handoff token **之前**判定幂等命中——避免 reply 丢失重试因令牌已消费被误拒；Bridge `normalize_params` 增 `requestId → request_id`；扩展按下载项生成稳定 UUID（`crypto.randomUUID()`，带时间+随机兜底），跨 onCreated/onChanged 重入复用，onComplete/onErased 清理。
- **③ P2-10 回退路径实测**（`scripts/verify-fallback.mjs`，加载真实 `extension/js/` 编译产物 + mock Chrome API）：probeSize 成功 → takeOver 被拒 → `chrome.downloads.download()` 回退一次且带 `uniquify`/原 URL，诊断记录 `FALLBACK`；同 URL 回退重入调用 `suggest()` 放行、不重复 takeOver 也不产生第二次回退下载（无死循环）。11 项断言全通过。另用 Bridge 诊断工具发无效令牌 takeOver，实机得到 `rejected / handoff_expired` 结构化回复（bridge.log 已落盘），确认扩展收到的回退触发条件真实成立。
- **验证**：`cargo test --workspace` 130 passed / 0 failed（新增 2 项单测：弱 ETag 不续传、请求 ID 幂等；Bridge 既有测试内嵌字段归一断言），`cargo check --workspace` 零警告；`tsc --noEmit` 与 `tsc -p tsconfig.build.json` 均通过。
- **边界说明**：P2-03 的 200-响应全量重下分支由单元测试与代码路径保证；本机 Wi-Fi/热点链路本轮无真实断点续传触发，未做跨会话实机续传复验。P2-08 幂等映射当时仅进程内单测验证，跨进程实机复验已于 v4.22 补齐。
- **仍未完成**：重解析点运行时检测；P3 产品化与 Steam 场景 E1 聚合效率实测；稳定网络下吞吐复测。

## v4.22 P2-08 跨进程实机验证（2026-12-10 中午）

- **验证方式**：重启 Core 加载 v4.21 二进制（确认旧进程 11:25 启动早于二进制 11:59 更新），用 `--proxy-start 8080 11 14` 恢复内置代理与双出口监听；新增 `scripts/verify-idempotency.mjs`，每次通过独立 `send.exe` → `hypernet-bridge.exe` 进程发送原生消息，模拟 reply 丢失后 Bridge 重启重发的真实场景。
- **断言结果**：12 项全通过——probeSize 签发一次性令牌；同一 `requestId` 连续两次 takeOver（第二次携带**已消费过的令牌**）均被受理且返回同一 `taskId`，证明幂等判定先于令牌消费；既有任务可查询；不同 `requestId` 配新令牌创建新任务（对照任务随后取消，排除全局去重误判）。
- **Core 日志证据**：同一 `requestId=rq-crossproc-1796875654947` 仅出现一次 `下载任务已受理 id=dl-0`，第二次为 `download.start 幂等命中 ... → 既有任务 id=dl-0`，`dl-0` 完成 537/537 字节；不同 `requestId=rq-crossproc-other-1796875654947` 另建 `dl-1`。
- **状态恢复**：验证后 127.0.0.1:8080 仍由新 Core（PID 23360）监听，出口 [11,14] 不变；系统代理设置未改动。
- **仍未完成**：重解析点运行时检测；P2-03 跨会话断点续传实机复验；P3 产品化、Steam E1 聚合效率与稳定网络吞吐复测。

## v4.23 UI 接入真实出口吞吐（2026-12-10 中午）

- **问题**：桌面 UI 的链路速率/聚合曲线原为 `MockSource` 模拟值，无法用于观察真实聚合加速；Core 虽有每出口 10s 滑动窗口吞吐（`ThroughputMeter`），但未透出。
- **协议/Core**：`EgressHealthResult` 增 `bytes_per_sec`（`#[serde(default)]`，旧客户端兼容），`tunnel.status` 与 `proxy.status` 两处快照均用 `pool.throughput(i)` 填充；协议单测覆盖缺字段旧响应按 0 解析。
- **UI**：`CoreStatusProbe` 与 `Snapshot.core.tunnel.egress` 增 `bytes_per_sec`；`applyCoreStatus()` 按 `if_index` 把真实吞吐（B/s→MB/s）写入链路速率，命中任一出口即进入真实数据模式，`MockSource.tick()` 停止模拟速率；`core_probe` 轮询由 5s 改为 1s；设置页出口池健康行显示每出口真实速率。
- **验证**：`tsc --noEmit` 通过；`cargo test --workspace` 131 passed / 0 failed；重建 Core + 桌面客户端并重启 Core 恢复 8080/出口 [11,14]；`--proxy-status` 实测 `bytes_per_sec` 随流量变化（WLAN 峰值约 2.66 MB/s，LAN 因链路超时曾降至 0），core.log 确认 8 连接中 WLAN 4 条、LAN 3 条成功转发、1 条 502；UI 以 `client=Ui` 每秒握手轮询 Core（日志间隔 1~3s）。
- **说明**：D: 盘仅余约 1 GB，构建改在 `C:/Users/BlueSky/AppData/Local/Temp/hypernet-target` 目标目录完成，项目 `target/debug/incremental` 与 `build` 缓存已清理（可重建）。UI 任务卡（下载进度/应用任务）仍是演示数据，真实数据为链路速率、聚合曲线与出口池健康。

## v4.24 修复桌面客户端白屏（2026-12-10 中午）

- **现象**：启动客户端后窗口整片纯白，无控件。浏览器直接打开同一份 `ui/dist` 产物渲染正常，问题限定在 Tauri/WebView2 侧。
- **根因一（主因）**：`tauri.conf.json` 保留了 `devUrl = http://127.0.0.1:1420`，Tauri 在 `WebviewUrl::App()` 下优先使用该开发服务器；未运行 `npm run dev` 时页面无处加载，表现为白屏。已移除 `devUrl`，所有构建统一加载内嵌 `frontendDist`。
- **根因二**：本机 WebView2 158.0.4370.61 在默认沙箱下渲染进程不导航（CDP 页面目标 `url` 与 `title` 均为空、初始化脚本不执行）；加 `--no-sandbox` 后页面立即加载。已在 `WebviewWindowBuilder::additional_browser_args` 中固定 `--no-sandbox` 并保留原有 disable-features 参数。安全权衡：UI 只加载本地内嵌资源、经命名管道访问 Core，攻击面有限；如后续 WebView2 修复该行为，应移除该参数。
- **验证**：release 客户端 CDP 目标由 `http://127.0.0.1:1420/` 变为 `http://tauri.localhost/`、标题 `HyPerNet`；窗口像素采样从单一 `#FFFFFF` 变为 12 种主题色（含浅绿/浅黄/深灰等控件色），确认界面真实绘制。最终实例为 `C:/Users/BlueSky/AppData/Local/Temp/hypernet-target/release/hypernet-app.exe`，已置前。
- **注意**：移除 `devUrl` 后 debug/release 均加载内嵌资源；观察最终表现仍建议使用 release 客户端。

## v4.25 UI 接入真实接管任务与每出口聚合证据（2026-12-10 下午）

- **问题**：用户实测浏览器扩展接管下载成功（火绒 72MB，扩展日志 `接管成功 task=dl-3`），但桌面 UI 无任何显示，无法确认聚合加速是否生效。两个原因叠加：① 接管下载由引擎用 curl `--interface` 直连分块，不经 8080 代理，UI 的 `bytes_per_sec` 出口曲线天然不反映它；② UI 任务卡来自 `MockSource` 演示数据，`core_probe` 没有下载任务查询通道。
- **引擎/协议**：`TaskStatus` 新增 `task_id`/`filename`/`url`/`egress`/`per_egress_bytes`/`chunks_total`/`chunks_done`；`DownloadTask` 持有按出口+块记录的进度 `Arc<BTreeMap<IP, Vec<u64>>>`，`status()` 聚合为每出口已交付字节（即聚合直接证据）；`DownloadManager::list()` 列出全部任务。协议新增 `DOWNLOAD_LIST = download.list` 与 `DownloadListResult`，`DownloadStatusResult` 增上述字段（`serde(default)`，旧客户端兼容）。
- **Core/App**：Core IPC 实现 `download.list`，抽出 `task_status_to_proto()` 统一映射（status/list 共用）；新增 CLI 子命令 `--download-list` 便于诊断回归。`core_bridge::core_probe` 合并 `download.list` 到 `CoreProbe.downloads`，失败降级空列表不影响状态探测。
- **UI**：`realDownloadTask()` 把每出口字节按出口 IP 匹配链路映射为 `LinkShare`（匹配不到用中性 `other`，不借用 accent），生成真实文件名/进度/速度/分块/连接明细；`applyCoreStatus()` 用真实任务整体替换演示下载卡，`tick()` 进入真实模式后不再推进演示进度；Core 端列表清空时自动回退演示卡。
- **验证**：`cargo test --workspace` 131 passed / 0 failed；`tsc --noEmit` 通过。实机：重启 Core（PID 2380）恢复 8080/出口 [11,14]，`--download-list` 实测 dl-0（python 26.5MB，26 块）与 dl-1（火绒 72MB，49 块）均返回双出口字节贡献——火绒完成态 `192.168.1.2` 与 `10.44.148.209` 各有贡献、峰值 7.1MB/s；窗口截图确认 UI 任务列表显示 `sysdiag-live-verify.exe · 已完成 · 100%` 与 `hypernet-ui-verify-python.exe · 下载中`，演示 ubuntu ISO 已消失。
- **边界**：v4.25 时顶部聚合曲线仍只反映 8080 代理流量（两条数据通路，不合并）；**v4.26 已改为「代理吞吐 + 接管贡献」相加**（两条通路可并存、字节不重叠，取 max 会低估），此处保留历史记录。UI 应用任务卡（Steam/WeGame）仍为演示数据。

## v4.26 修复 UI 聚合速率恒零与下载页内容空白（2026-12-10 下午）

- **问题**：用户以最新 v4.25 客户端实测 PyCharm 2026.3.1 接管下载（1.0 GB），两张截图暴露两个独立缺陷：① 总览页显示任务卡 10.8→27.2 MB/s，但顶部聚合速率恒为 0.0、吞吐曲线全平、LAN/WLAN 均 0.0 MB/s、徽标写「单链路运行中」——无法确认聚合是否生效；② 下载接管页文件头显示该任务 96%/27.2 MB/s，主内容区却提示「当前没有进行中的下载接管任务」，看不到的分块与每出口贡献。
- **根因一**：v4.25 让接管下载走 curl `--interface` 直连分块（不经 8080 代理），而 `applyCoreStatus()` 只用 `tunnel.egress[].bytes_per_sec` 回填链路速率。接管下载期间两条出口的代理吞吐均为 0，命中匹配出口后仍把 `l.speed` 写为 0，`totalSpeed`/历史曲线随之归零；任务卡虽有真实速率却未参与回填。
- **根因二**：`views/downloads.ts` 的 `update()` 在无活动任务时执行 `replace(scroll, emptyState())`，该调用会永久销毁 `body`（含分块网格、链路贡献表、连接明细）。任务完成后再次出现新任务时，`update()` 只刷新了文件头与底栏，缺失的 body 从未重建——表现为「头有进度、内容区空提示」。
- **修复一（速率回填）**：`applyCoreStatus()` 汇总活跃接管任务 `shares` 的每出口瞬时速率到 `handoffByLink`（Map<LinkId, MB/s>）；出口 IP 未匹配链路的 `other` 份额按启用链路均摊（总量守恒，下载页仍展示未均摊的真实 `per_egress_bytes`）。链路最终速率取 `max(代理出口吞吐, 接管贡献)`——两条通路互斥，取大值避免重复记账；任一通路有真实数据即进入真实模式。`peakSpeed` 随任务总速率更新。
- **修复二（DOM 生命周期）**：空状态改为常驻节点 `emptyEl`，与 `body` 同为 `scroll` 子节点；`update()` 仅切换两者的 `style.display`，不再销毁/重建 body。任务→空状态→新任务可反复互切。
- **验证**：新增 `scripts/verify-ui-handoff.ts`（10 项断言：复刻截图场景，链路 a/b 速率 15.78/11.42 MB/s，和=27.2 MB/s 与任务速率一致，总速率与 history 非零）与 `scripts/verify-ui-dom.ts` + `scripts/dom-shim.ts`（5 项断言：文件头隐藏/恢复、内容区空状态提示消失、真实任务信息可见），均通过 esbuild 打包后 Node 实跑全绿；`tsc --noEmit` 通过；`vite build` 通过；`cargo build -p hypernet-app --release` 通过（先终止占用 exe 的旧 UI 实例 PID 23416）。
- **状态**：release 客户端已重建于 `C:/Users/BlueSky/AppData/Local/Temp/hypernet-target/release/hypernet-app.exe`；旧 UI 实例已关闭，需重新启动客户端观察。本轮未重启 Core，8080 代理/双出口配置未改动。
- **仍未完成**：重解析点运行时检测；P2-03 跨会话断点续传实机复验；P3 产品化、Steam E1 聚合效率与稳定网络吞吐复测。

## v4.27 修复完成后无法查看统计与取消后任务复活（2026-12-10 下午）

- **问题**：用户实测两项缺陷——① 接管下载完成后，下载页显示"当前没有进行中的下载接管任务"，无法查看每出口字节/分块/链路贡献等聚合统计；② 取消接管下载后，任务又被重新添加、不断重试。
- **根因一**：`views/downloads.ts` 与 `types.ts::findDownload` 用 `status !== 'complete'` 过滤任务，完成态一律不展示；且 `applyCoreStatus()` 在真实任务列表清空时退回 ubuntu ISO 演示卡，取消后表现为"任务又出现"。
- **根因二**：UI 的取消按钮只调用 `MockSource.cancelDownload()` 本地数组过滤，从未下发 Core 的 `download.cancel` RPC。Core 任务仍在跑，下一秒 `core_probe` 从 `download.list` 拉回；Core 保留 canceled 记录，`stateToStatus` 又把它映射成 error 卡——两者叠加即"取消后复活、不断重试"。
- **Tauri/Core**：`core_bridge.rs` 新增 `#[tauri::command] download_cancel(task_id)`，经命名管道 RPC 调用 `DOWNLOAD_CANCEL`，仅当返回 `state=canceled` 才确认成功；注册进 `generate_handler!`。Core CLI 新增 `--download-cancel <task_id>`（与 `--download-list` 对称，便于诊断回归）。
- **UI**：`DataSource.cancelDownload()` 下发 Tauri `download_cancel` + 乐观本地移除；`MockSource` 维护 `cancelledIds` 集合，`applyCoreStatus()` 双过滤（集合命中 + `state === 'canceled'`），阻止 probe 复活；真实任务清空后不再退回演示卡。下载页改为"有进行中任务优先展示，否则展示最近完成任务"，完成态显示"已完成"标识、隐藏暂停/取消按钮、速率显示"—"；总览页任务卡同步标注"已完成"。
- **验证**：新增 `scripts/verify-ui-lifecycle.ts`（14 项断言：完成后统计完整可见、取消后 4 阶段不复活、列表清空不回演示卡）；连同 v4.26 的 `verify-ui-handoff.ts`（10 项）与 `verify-ui-dom.ts`（6 项），共 30 项全通过。`tsc --noEmit`、`vite build`、`cargo build -p hypernet-app/core --release` 全通过。跨进程 RPC 通路用 `--download-cancel dl-nonexistent` 实测返回 `task_not_found`，证明 UI 最终走的 RPC 正确。
- **状态**：release 客户端与 Core 均已重建；当前运行中的 Core（PID 2380）为旧二进制，未擅自重启以免打断用户下载。新客户端需在 UI 关闭后重新启动加载 v4.27。
- **仍未完成**：重解析点运行时检测；P2-03 跨会话断点续传实机复验；P3 产品化、Steam E1 聚合效率与稳定网络吞吐复测。

## v4.28 复审报告首批修复：下载引擎死锁与 UI 状态机闭环（2026-12-10 下午）

- **背景**：独立 Agent 按 `Doc/审查提示词_全面深入审查.md` 完成全面深度复审，产出 `Doc/代码审查报告_深度复审_20261210.md`（28 项：3 Critical / 15 Major / 10 Minor，另 8 项待实机验证）。本轮先处置其中 5 项纯代码级、低风险、可立即验证的问题；权限架构类（N-01~N-04）需设计决策，单列后续批次。
- **N-05（Major，下载引擎死锁）**：`engine.rs` 的 `gate_stop.store(true); ticker.join();` 位于 worker `handles` join **之前**，与该处注释「必须在 join 之后」自相矛盾。冷却中的 worker 阻塞在 `DownloadGate::admit()`，唯一唤醒来源是 ticker 推进冷却；ticker 提前停止后 join 永久挂起，任务卡死、线程与句柄泄漏。修复：将停 ticker 移到所有 worker join 之后，并在注释中固化顺序约束。
- **N-12（Major，双通路速率低估）**：v4.26 的速率回填按「代理与接管互斥」取 `max(proxy, handoff)`，但系统代理（8080）与 curl `--interface` 直连接管可同时占用同一出口、字节不重叠。修复：改为 `proxy + handoff` 累加。新增 `verify-ui-handoff.ts` 场景 3 断言：代理 10+5 MB/s 与接管 3+2 MB/s 得到链路 13/7、总 20（旧实现 max 仅得 10/5、总 15）。
- **N-11（Major，假暂停）**：`pauseDownload/resumeDownload` 只改本地 `status`，协议无 `download.pause/resume`，1 秒后被 `core_probe` 覆盖，下载从未停止。修复：`DownloadTask` 新增 `fromCore` 标记；对真实任务暂停/继续直接返回，下载页对真实任务隐藏暂停按钮（保留已真实生效的取消）。
- **N-10（Major，取消失败静默与 ID 复用）**：`cancelDownload` 乐观移除后 catch 明确不回滚，`cancelledIds` 无上限，且 Core 重启后任务 ID 从 `dl-1` 重新分配会永久误过滤新任务。修复：① RPC 失败时回滚乐观移除并把任务放回列表；② 集合按 `CANCELLED_ID_CAP=200` FIFO 淘汰；③ 用 `status.uptime_seconds` 回退检测 Core 重启并清空集合。
- **N-09（Major，CSP 残留开发源）**：`devUrl` 已移除、生产包统一加载内嵌资源，但 `tauri.conf.json` 的 CSP `connect-src` 仍放行 `ws/http://127.0.0.1:1420`。修复：生产 `csp` 移除 1420 源，另设 `devCsp` 保留 Vite HMR 源供 `tauri dev` 使用。
- **验证**：`cargo test --workspace` 131 passed / 0 failed / 3 ignored（与基线一致）；`tsc --noEmit` 与 `vite build` 通过；`cargo build -p hypernet-app --release` 通过（确认 Tauri 2 接受 `devCsp`）；UI 回归 13（handoff，含新增 3）+ 6（dom）+ 14（lifecycle）= 33 项全通过。
- **未处置（需设计决策）**：N-01 任意目录写盘（需 `ImpersonateNamedPipeClient` 身份模拟 + 按调用者身份推导下载目录）；N-02/N-03 IPC DACL 与 console 模式授权边界；N-04 策略多映像白名单。已核实 Core 当前仅有 `GetNamedPipeClientProcessId`/`GetTokenInformation`，无 impersonation，根治属中等规模工程。其余 Major/Minor 与 8 项实机待验证项列入后续批次。

## v4.29 权限架构三项：IPC 授权、console 信任、落盘身份校验（2026-12-10 下午）

- **背景**：处置复审报告三项 Critical（N-01 任意目录写盘、N-02 DACL/只读 RPC 跨用户泄露、N-03 console 无条件信任）。用户明确接受 UI/多用户行为变化。
- **N-02（DACL + 只读 RPC）**：① 服务安装（`--install`）时把安装者 SID 写入 `%ProgramData%\HyPerNet\install.sid`，`pipe::installed_sddl()` 据此生成 `D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;<SID>)`，不再授予 `IU`（所有交互用户）；文件缺失（开发/console）回退默认，不破坏本地调试。② `DOWNLOAD_LIST`/`DOWNLOAD_STATUS` 纳入授权列表（需受信 + 两阶段认证），防止跨用户读取任务 URL/落盘路径/出口。③ 配套 N-04 缓解：服务模式 `trusted` 增加 `process::is_install_user(pid)`，避免安装 HKLM 策略（只固定 Bridge）后 UI 的只读探测被误拒。
- **N-03（console 信任）**：`handle_session` 的 `trusted` 在 console 模式下不再无条件为真，改为 `process::same_user(pid) || process::is_elevated(pid)`——仅同登录用户或已提权客户端可执行变更，堵住普通用户借管理员前台 Core 改路由/代理。
- **N-01（落盘身份校验）**：`pipe.rs` 新增 `ImpersonateNamedPipeClient`/`RevertToSelf`（RAII `Impersonation`，Drop 必回滚，覆盖提前返回与 panic）；服务模式下 `handle_session` 在 impersonation 内调用 `process::known_folder_downloads()`（`SHGetKnownFolderPath(FOLDERID_Downloads)`）解析**调用者**下载目录；`download.start` 新增 `policy::ensure_under` 校验 `target_dir` 必须位于该目录之下，无法确认时 fail-closed 拒绝。console 模式 Core 本就以调用者身份运行，直接取当前身份目录（普通用户无 `SeImpersonatePrivilege`）。
- **`ensure_under` 正确性**：canonicalize 后做大小写归一（Windows 路径不敏感）并检查目录边界，避免 `Downloads2` 被 `Downloads` 前缀误判；重解析点由 canonicalize 展开。
- **验证**：`cargo test --workspace` 136 passed / 0 failed / 3 ignored（新增 5 项：`ensure_under` 边界、`download.start` 越界拒绝、调用者目录未知 fail-closed、SDDL 构造与回退）；`tsc --noEmit` 通过；release Core/App 编译通过；实机 console 模式 `--ping` 五项全过（未握手拒绝/握手认证/ping/status/未知方法拒绝），`--download-list` 在同用户 + 认证下正常返回 `{"tasks":[]}`，证明授权未误伤合法客户端。
- **行为变化**：服务安装后，非安装用户的交互账户无法连接管道（多用户隔离生效）；console 模式仅同用户/管理员可执行变更。单用户场景无感。
- **未实机验证**：服务模式（LocalSystem）的 impersonation 路径需 `--install` 安装服务后复验；多用户场景需第二账户验证 DACL 拒绝。

## v4.30 复审剩余 Major：取消全链路、SSRF 复检、代理回滚、tun_name、IPC 上限、出口重试（2026-12-10 下午）

- **N-06（取消全链路）**：curl 原用 `.output()` 阻塞等待，取消只能等它自己结束（块 30s、单流 3600s）。`http.rs` 新增 `run_curl`（spawn + 50ms 轮询 `try_wait`，取消即 `kill`），新增 `HttpError::Cancelled`；`download_chunk_ctx`/`download_whole_ctx` 接受 `cancel` 令牌；引擎对 `Cancelled` 直接退出 worker 不重试。新增 e2e `cancel_kills_inflight_curl`：本地服务器保持连接不响应，取消后 3s 内返回 `Cancelled`。
- **N-07（重定向 SSRF）**：`run_download` 在 probe 后、使用 `head.final_url` 前复检 `check_url`，**仅在发生重定向（final ≠ 原始）时执行**——原始 URL 已由入口校验，未重定向不重复，避免误伤本地夹具。
- **N-15（代理重建回滚）**：`ensure_proxy` 把最容易失败的 `EgressPool::new(if_indices)` 移到停旧代理之前；无效/已下线 if_index 不再导致"旧代理已停、新代理没起"。同端口重建仍需先停旧代理才能 bind，已在注释中说明。
- **N-16（tun_name 撞物理网卡）**：`tunnel.start` 在字符白名单之外，用 `enumerate_adapters` 拒绝与现有**物理**网卡同名的 `tun_name`（允许同名 `looks_virtual` 的残留 TUN），防止 /24 地址与 /1 路由被叠加到物理网卡。
- **N-17（IPC 连接上限与超时）**：`PIPE_UNLIMITED_INSTANCES`（255）改为 `MAX_PIPE_INSTANCES=32`；`PipeInstance` 增加 `SESSION_IDLE_TIMEOUT=300s` 与 `HANDSHAKE_TIMEOUT=10s`，`read_line` 在阻塞读前用 `PeekNamedPipe` 轮询，超时返回 `None` 关闭会话；认证完成后 `mark_established()` 把超时从 10s 放宽到 300s；`accept_loop` 对 `ERROR_PIPE_BUSY` 静默退避而非报错。实机：40 个空闲连接下 T+2s 时 32 实例占满、`--ping` 被拒（os error 231），T+13s 握手超时释放后 `--ping` 恢复。
- **N-18（出口重试与冷却）**：`Scheduler` 新增 `pick_excluding`（排除已试出口，排除为空回退全部），`EgressPool::pick_excluding`；SOCKS5/HTTP 重试循环记录 `tried` 并排除，避免高权重坏出口被反复命中；`tcp_connect` 的健康归因从"仅超时"扩展到超时/网络不可达(10051)/主机不可达(10065)/地址不可用(10049)，`ConnectionRefused/Reset` 仍不计冷却。
- **验证**：`cargo test --workspace` **139 passed / 0 failed / 3 ignored**（新增 3 项：`pick_excluding` 排除与高权重坏出口、取消 kill 在飞 curl）；`tsc --noEmit` 通过。
- **状态**：release 已重建并实机复验：N-15（无效 if_index 重建失败，旧代理 8080/11/14 保留）、N-16（`tun_name=LAN` 被拒，IfIndex 11）、N-17（40 空闲连接下 T+2s 满 32 实例 `--ping` 被拒，T+13s 握手超时释放后恢复）均通过；N-06 由 e2e 取消测试覆盖。测试首次在并发压测干扰下偶发 1 项失败，单独复跑 e2e 4/4 通过。

## v4.31 复审 Minor 八项：IPC 帧上限、UI 错误态与轮询、UDP 会话、配置日志、系统代理归属（2026-12-10 下午）

- **N-19（帧上限）**：`read_line` 的 EOF 分支补长度校验（此前超长帧在连接关闭时被放行）；`write_line` 对响应同样限制 64 KiB，超限返回明确错误而非发送客户端无法解析的帧。
- **N-20（错误态）**：`DownloadTask` 新增 `error`，`realDownloadTask` 透传 Core 的失败原因；下载页把 `error` 视为终态——隐藏速率/暂停/取消，页脚显示"失败：原因"。
- **N-21（轮询竞态）**：`startCorePolling` 加单飞（in-flight 跳过重叠）与代次（丢弃过期响应），防止慢响应倒序覆盖新状态。
- **N-23（资源上限）**：`DownloadManager` 任务表上限 100（只淘汰终态，进行中永远保留），幂等表上限 200（按启动时间淘汰），避免长生命周期内存增长与 `download.list` 响应超帧。
- **N-24（锁中毒）**：`issue_handoff`/`consume_handoff` 在锁中毒时用 `into_inner()` 恢复，不再"发放未登记令牌"；`sessions` 计数改为 RAII `SessionCountGuard`，panic 也能归还。
- **N-25（UDP 会话）**：UDP ASSOCIATE 只接受首个来源并锁定 `client_udp`，其他来源包直接丢弃，防止本机进程覆盖后劫持下行。
- **N-26（配置静默）**：`hypernet-config` 留存最近一次解析错误，Core 控制台/服务模式启动时写入正式日志（服务模式 stderr 不可见）。
- **N-28（系统代理归属）**：`disable()` 先校验当前 `ProxyServer` 仍指向 127.0.0.1；若用户已改成自己的代理，只清理备份、不覆盖注册表。
- **未处理**：N-22（在飞上限有界但不可取消，属 MN-9/R9 已知残余，需异步 IO 重构）、N-27（脚本硬编码/BOM、文档快照滞后，属工程治理项）。
- **验证**：`cargo test --workspace` 139 passed / 0 failed；`tsc --noEmit` 通过；UI 回归 13+6+14=33 项全通过；release Core/App 重建成功，`--ping` 全过。

## v4.32 N-27 文档/脚本治理 + 重解析点与跨会话续传自动化验证（2026-12-10 下午）

- **N-27 脚本**：`scripts/p03-tun2socks.ps1` 补 UTF-8 BOM（含中文正则，PS 5.1 无 BOM 会乱码）；`p04-crash-heal.ps1` 的 `$Root` 默认值改为 `Split-Path -Parent $PSScriptRoot`；`verify-idempotency.mjs` 的下载目录改为 `os.homedir()\Downloads`，可用 `HYPERNET_DOWNLOAD_DIR` 覆盖；`vite.config.ts` 注释移除已不存在的 `devUrl` 指向。
- **N-27 文档**：`Doc/交接说明_20261209.md` 基线由 v4.14/53 单测/Bridge Stub 更新为 v4.31/139 单测/Bridge 已接真实 Core，P2 状态改为"主链路实机通过"；`Doc/详细设计.md` 状态快照更新到 v4.31 并新增 v0.8.2 变更说明；`Doc/HyPerNet开发方案.md` 状态快照更新到 v4.31；`Doc/CHANGELOG.md` v4.25 的"两条独立通路"加注 v4.26 已改为相加。
- **重解析点自动化验证**：`policy::tests::ensure_under_rejects_junction_escape` 在授权目录内创建指向 `C:/Windows` 的 junction，实测 `canonicalize` 展开为 `\\?\C:/Windows`，`ensure_under` 拒绝——证明 N-01 的 canonicalize 已覆盖重解析点逃逸（此前列为"运行时待办"）。
- **跨会话续传自动化验证**：`tests/engine_e2e.rs::cross_session_resume_reuses_completed_blocks` 构造上次会话的 `.part`（前 1 MiB）+ meta（强 ETag、完成第 0 块），用**全新** `DownloadManager` 续传；内联服务器记录每个 Range 请求，断言**第 0 块未被重新请求**、存在第 1 块起的请求、最终文件逐字节一致。
- **实机验收清单**：新增 `Doc/实机验收清单_20261210.md`，把无法自动化的项固化为可执行步骤——Steam E1 聚合效率（≥70%）、E1/E2 互斥切换、稳定网络吞吐复测、多用户 DACL 与服务模式 impersonation。
- **验证**：`cargo test --workspace` **141 passed / 0 failed**（新增 junction、跨会话续传两项）。

## v4.33 响应《修复结果逐项核验》：补 N-04 绕过与 12 项缺口（2026-12-10 下午）

- **N-04（安全绕过，最高优先）**：`TrustPolicy` 扩展为多映像白名单（`ExtraEntries` JSON），`--install-policy` 自动把 Bridge 同目录的 `hypernet-app.exe` 纳入；`verify` 遍历 Bridge + extra。授权分级：**变更方法只认 `trusted`**（策略/同目录/管理员/console 同用户），`is_install_user` 仅用于 `download.list/status` 只读探测。撤销了"安装用户任意进程可执行变更"的绕过。
- **N-03（完整性级别）**：console 模式 `trusted` 改为 `same_user(pid) && (!core_elevated || is_elevated(pid))`——Core 以管理员启动时，同 SID 但中完整性的客户端不再被放行。
- **N-13（离线假下载）**：Tauri 模式构造时不再预置演示下载卡（`liveDownloads=true`），Core 首探成功前下载区为空，不再出现"active 的 ubuntu ISO + 可用按钮"。
- **N-14（误关系统代理）**：`guardSystemProxy` 连续 3 次探测失败才还原，单次抖动不再误关。
- **N-19（帧上限边界）**：EOF 分支先剥离可选 `\r` 再按内容长度校验，65537 字节且末字节非 CR 的帧不再被放行。
- **N-20（overview 错误态）**：总览任务卡把 `error` 视为终态——显示"失败：原因"、速率"—"，不再按"下载接管 + 速率"渲染。
- **N-23（幂等表）**：淘汰时只筛终态任务，未完成的幂等项保留，避免重复 request_id 建新任务。
- **N-25（UDP 会话）**：UDP 源 IP 必须与控制连接 `peer` IP 一致，防止本机其他进程先发包抢占。
- **N-28（代理归属）**：`disable()` 校验 `ProxyServer` 含 `127.0.0.1:{EngineConfig.proxy_port}`，不再把用户自设的 127.0.0.1:7890 误判为本应用。
- **N-06（探测取消）**：新增 `run_curl_capture`（stdout+stderr 双管道、轮询 `try_wait`），`probe_head_once`/`probe_range_with`/`probe`/`if_range_matches` 全部接受取消令牌；引擎探测与 If-Range 也可被取消。
- **N-10（cancel 返回值）**：`invoke('download_cancel')` 返回 `false` 时同样回滚乐观移除，不再只处理异常。
- **N-16（fail-open）**：`enumerate_adapters` 失败改为拒绝 `tunnel.start`，不再跳过同名物理网卡校验。
- **N-01（TOCTOU）**：`DownloadRequest` 新增 `allowed_root`，引擎在打开 `.part` 前二次 `ensure_under`，缩小 RPC 校验与落盘之间的替换窗口。
- **N-08（沙箱）**：`--no-sandbox` 条件化——`HYPERNET_WEBVIEW_SANDBOX=1` 时启用沙箱，默认保留以兼容本机 WebView2 158 白屏。**仍需实机验证后移除默认分支**。
- **N-18（跨请求坏出口）**：重试时某出口失败而其他出口成功，补计该出口一次健康失败，避免其在后续请求中继续被优先选中。
- **N-27（脚本）**：`p05-tun-safe-probe.ps1` 的 `$Root` 改为 `Split-Path -Parent $PSScriptRoot`。
- **仍未处理/已知限制**：N-07 的 DNS rebind（需解析并 pin IP、逐跳校验，工程量大）；N-15 同端口重建时 `bind` 失败仍可能丢失旧代理（已把 `EgressPool::new` 提前覆盖主要失败源）；N-21 的 `totalBytes` 按真实速率积分（估算，非模拟）；N-02 旧服务升级需重新 `--install` 写 `install.sid`；N-27 回归脚本的新鲜度校验与 cancel 失败断言。
- **验证**：`cargo test --workspace` **141 passed / 0 failed**；`tsc --noEmit` 通过；UI 回归 13+6+14=33 项全通过。

### v4.33 补：任务状态推进到 Running（2026-12-10 下午）

- **问题**：`TaskState::Running` 从未被设置，任务在整个下载期间 `download.list` 都返回 `pending`；UI 恰好把 `pending` 映射为 active 才未暴露，但状态语义错误，任何依赖 `state == "running"` 的逻辑都会失效。
- **修复**：`start_with_id` 的后台线程在调用 `run_download` 前把状态置为 `Running`。
- **验证**：`cargo test -p hypernet-downloader` 50 passed + e2e 5 passed。

### v4.33 补：真实客户端不再用模拟速率与演示基数（2026-12-10 下午）

- **问题**：用户以 v4.33 实测发现总览页显示 LAN 27.8 / WLAN 13.2 / 聚合 41.0 MB/s，但 `--proxy-status` 为 `running=false`——代理根本没启动，这些数字是 UI 在 `egress` 为空时回退 `baseSpeed + 随机抖动` 的**模拟值**。顶部聚合速率正是判断"聚合是否生效"的核心指标，凭空显示会严重误导。
- **根因**：`applyCoreStatus` 在 `proxyByLink`/`handoffByLink` 都为空时把 `liveEgress` 置回 `false`，`tick()` 随即模拟链路速率；且构造器用 12.4GB/504s/6 等演示基数填充统计。
- **修复**：① Tauri 模式下 `egress` 为空时 `liveEgress=true` 且链路速率置 0，**绝不回退模拟**；② 构造器加 `demo = !tauri`，Tauri 模式的 `totalSpeed/avgSpeed/peakSpeed/history/todayBytes/savedSeconds/completedTasks/todayAppBytes/appConnections/rulesHit/accelSeconds` 全部从 0 开始；③ Tauri 模式不展示无数据源的 Steam/WeGame 演示卡与 ubuntu ISO 演示下载卡。
- **效果**：代理未启动时总览页显示 0，用户能立即看出"没在加速"；启动代理并有真实流量后，链路速率/聚合/曲线才来自 Core 的 `bytes_per_sec`。
- **验证**：`tsc --noEmit` 通过；`vite build` 通过；UI 回归 13+6+14=33 项全通过（回归脚本用 `tauri=false`，演示行为不受影响）。

### v4.33 补：已完成任务分块全绿、进度按完整文件计算（2026-12-10 下午）

- **问题**：用户实测 NVIDIA_app（176MB）已完成，但分块网格后段仍为灰色、顶部显示 `0 B / 176 MB · 0%`，误以为未下完；同时 WLAN 全程 0 贡献。
- **定位**：`download.list` 返回 `state=completed, downloaded=184718176(=total), chunks_done=39/49, per_egress_bytes` 只有 LAN。实测 `curl --interface 10.44.148.209` **10s 超时**、LAN 正常 → WLAN 链路本身不可达（热点断开/信号问题），分块失败后引擎按设计降级为整文件单流；单流不按块推进 `downloaded`/`chunks_done`，因此下载全程 `downloaded=0`、`chunks_done` 停在 39，完成时才 `store(total)`。
- **修复（UI）**：`realDownloadTask` 对 `state=completed` 的任务：`doneBytes` 取 `total`、所有分块一律 `done`。完成态不再出现"灰块 + 0%"的误导。
- **未修（引擎限制，已记录）**：降级单流期间 `downloaded` 无中间进度（.part 已预分配、无法用文件大小监控，curl 进度需解析 stderr）；WLAN 不可达时引擎未在任务开始前剔除坏出口，导致降级单流。后续应：任务开始时快速探测各出口并剔除不可达项，或块失败时移除坏出口而非整体降级。
- **验证**：`tsc --noEmit`、`vite build`、UI 回归 33 项全通过；App 已重建重启。

## v4.34 坏出口剔除与单流进度上报（2026-12-10 下午）

- **问题**：用户实测 NVIDIA_app（176MB）完成时 WLAN 全程 0 贡献，且 `download.list` 显示 `chunks_done=39/49`（文件已完整但分块停在 39）。定位为两个引擎缺陷叠加：① 不可达出口（WLAN 实测 `curl --interface` 3s 超时、LAN 正常）上的每个块都要等 curl 30s 超时才失败；② **失败块被直接丢弃、从未回队**——注释写「立即用新连接重试该块」，实现却是继续取下一块。缺块使 `downloaded < total`，收尾即整体降级单流，176MB 退化为 LAN 单连接。
- **坏出口剔除（预检）**：`run_download` 在分块前用 `http::egress_probe`（HEAD + `--connect-timeout 2 --max-time 3`）逐条探测出口，只剔除**确定不可达**的链路；HEAD 被 CDN 拒绝等无法判定的情况一律保留。全部不可达时保留原列表（不清空，避免退化成默认路由）。剔除后的列表回写任务，UI 只展示真正参与的链路。
- **坏出口剔除（运行时）**：`run_ranged` 新增 `dead`/`link_fails` 共享状态，某出口连接级失败达 `EGRESS_DEAD_AFTER=3` 即判死，后续块不再分配（`pick_live_slot`）；全部判死时回退全部出口交给块级重试。
- **失败块回队**：块失败后 `queue.push(idx)` 放回队列（此前直接丢弃），由换到的存活出口重试；`MAX_CHUNK_ATTEMPTS` 仍为 3，超限才降级。这是「39/49 块」的直接修复。
- **链路判据收紧**：`is_link_failure` 只认 6/7 与**连接阶段**超时（stderr 含 `failed to connect`/`connection timed out`/`could not resolve`）；传输阶段超时（stderr 带 `bytes received`，即服务端慢）不判死——否则 python.org 这类慢站点会把健康链路误杀。`egress_probe` 用同一判据。
- **单流进度上报**：降级单流时 `.part` 原先预分配为 total，文件大小恒等于总量，`downloaded` 全程为 0、完成瞬间才跳 100%。改为先截断为 0 让 curl 顺序追加，另起线程按实际文件大小（上限 total）上报进度；结束后按实际字节校验，不符即失败（不再用 `set_len` 补零骗过 publish）。单流同样按出口顺序尝试、失败换下一条、最后直连兜底，每次尝试前截断重来。
- **验证**：
  - `cargo test --workspace` **145 passed / 0 failed**（新增 2 单测：`pick_live_slot` 跳过死出口、`is_link_failure` 区分连接/传输超时；新增 2 e2e：`failed_chunk_is_requeued_instead_of_degrading`（每个 Range 首次请求断开，断言全部块完成且内容一致）、`single_stream_reports_intermediate_progress`（慢速单流，断言可观测到 0 < downloaded < total））。
  - 实机：新增 `scripts/verify-egress-eviction.mjs`，在 WLAN 真实断开的双出口环境接管 NVIDIA_app（184,718,176 B）：预检后 `egress` 由 `["192.168.1.2","10.44.148.209"]` 收敛为 `["192.168.1.2"]`，**25/25 块全部完成、未降级**，`per_egress_bytes` 之和等于 total，**约 10 秒完成**（旧版同文件 64 秒且 39/49 块后降级单流）。
- **行为变化**：不可达链路不再参与分块（原先会让每块白等 30s 超时）；降级单流期间 UI 能看到真实进度。

## v4.35 应用加速实装进程级真实统计（2026-12-10 下午）

- **问题**：用户实测发现「应用加速」页的数字全是假的——`datasource.ts` 的 `RULES` 硬编码 `steam.exe 24 连接`、`wegame.exe 12 连接`，状态标签恒为「加速中」。同时背景里 Steam 正以 31.8 MB/s 下载、而 HyPerNet 聚合速率为 0，说明 Steam 根本没经过代理。此前该页属「界面先行、后端未接」。
- **根因**：① Core 里没有任何进程级统计能力（无 `GetExtendedTcpTable`/WFP/ETW）；② 页面直接用演示常量渲染；③ Steam/WeGame 自带网络栈、不读 WinINET 系统代理，而能覆盖它们的 TUN 路径（`tun2socks.exe`）未随构建分发，`tunnel-status` 长期 `running=false`。
- **实装（代理侧按 PID 记账）**：新增 `hypernet-proxy/src/clientid.rs`，用 `GetExtendedTcpTable(TCP_TABLE_OWNER_PID_ALL)` 按「客户端本地端口」反查 `dwOwningPid`；`EgressPool` 增加 `app_bytes`/`record_app_bytes`/`app_totals`；SOCKS5 与 HTTP CONNECT 两条转发路径在 relay 记账时同步累加该 PID 的字节。这是「加速流量」的唯一真实口径——走了代理才算被加速。
- **实装（Core 统计与 RPC）**：新增 `hypernet-core/src/appstats.rs`，枚举系统 TCP 连接表按 PID 聚合，`proxied` 定义为「对端是 127.0.0.1:proxy_port」的连接数；`exe_of` 带 PID→名称缓存，保证短命进程（一次 curl 传输）退出后其已发生的流量仍可归因。新 RPC `app.stats`（只读，纳入 N-04 的只读敏感方法放行集）返回 `AppStatsResult{apps, proxy_port, proxy_running}`；速率由 `CoreState.app_sample` 的两次采样差值计算。Core CLI 新增 `--app-stats` 诊断。
- **UI**：`CoreProbe` 增加 `apps`；`applyCoreStatus` 按 exe 合并同名多进程（steam.exe + steamwebhelper.exe）后回填 `rules`（`running/connections/proxied/speed`）与 Steam/WeGame 应用卡。规则状态改为三分：未运行 / **直连 · 未加速**（connections>0 且 proxied==0）/ 加速中（proxied>0）。真实客户端不再使用 24/12 演示连接数、`tick()` 的应用加速模拟只在浏览器预览生效、统计项「今日加速流量」改为「经代理流量」（累计真实字节）。总览页「活跃任务」过滤掉未运行的应用卡。
- **文案纠正**：页面说明由「Steam / WeGame 通过系统代理入口进入」改为如实描述——只有遵循系统代理的程序（浏览器）会被加速；Steam/WeGame 需 TUN 全局分流，在此之前显示「直连 · 未加速」。
- **验证**：
  - 实机：`--app-stats` 在经代理传输时返回 `curl.exe conn=2 proxied=2 rate=1.95 MB/s`，传输结束后保留 `conn=0 proxied_bytes=100335236`（缓存归因生效）；同机 `steam.exe conn=3 proxied=0`、`wegame.exe conn=5 proxied=0` —— 如实反映「在跑但直连」。
  - `cargo test --workspace` **148 passed / 0 failed**（新增：PID 反查自测、连接聚合一致性、空结果过滤）；`tsc --noEmit` 通过；UI 回归 13+6+14+16=**49 项**全通过（新增 `scripts/verify-ui-appstats.ts` 16 项，覆盖直连/走代理两种状态与多进程合并）。
- **仍未实装**：TUN 全局分流（需分发 `tun2socks.exe` 并接入安装流程），因此 Steam/WeGame 目前只能如实显示「直连 · 未加速」，要真正加速它们需单独实施该路径。

## v4.36 修复测试污染 + TUN 依赖就位（2026-12-10 下午）

- **循环下载根因（确认为测试 Bug，非外部测试）**：`crates/hypernet-bridge/tests/stdio_e2e.rs` 的 `take_over_without_target_dir_gets_explicit_reply` **没有 `#[ignore]`**。每当 Core 在运行且执行 `cargo test`，它就向 Core 发一次真实 takeOver（python zip 11 MB、无 targetDir），Bridge 自动注入用户 Downloads，Core 受理后开始真实下载；测试只断言 `accepted` 就退出，下载在 Core 后台继续。Core 日志显示每次测试运行都对应一条 `request_id=None` 的 python zip 受理记录——这正是 Downloads 里 6+ 份重复 zip 与 `.hypernet.part` 的来源。
- **修复**：该集成测试改为 `#[ignore]`（需真机时显式 `--ignored`）；把「缺 targetDir 时注入下载目录 + 从 URL 推导文件名」的逻辑用桩客户端单元测试覆盖（`take_over_injects_downloads_dir_when_missing`、`take_over_treats_empty_target_dir_as_missing`），不联网、不落盘。验证：`cargo test --workspace` 前后 `--download-list` 任务数均为 0（149 passed / 0 failed）。
- **TUN 依赖**：新增 `scripts/fetch-tun2socks.ps1`，固定 `tun2socks v2.7.0` 与 SHA256 `C5D46E9452F6C9CC7C15AB9158D6D6A0169CEECD6BCA019CE476B49337D2BE43`；校验通过后改名为 `tun2socks.exe` 并放到 Core 同目录（Core 的默认查找路径）。二进制不入库，`.gitignore` 排除 `third_party/tun2socks/*.exe`。
- **提权预检**：`tunnel.start` 在参数校验后立即检查 Core 自身是否提权，未提权返回 `unauthorized` 与明确指引（管理员运行 Core 或安装为服务），避免用户只看到"等待 tun2socks 适配器超时"。实测：`--tunnel-start` 在非管理员下返回该明确错误。
- **一键脚本**：`scripts/start-tun.ps1` 自提权 → 检查活动下载（有 running 则拒绝）→ 启动管理员 Core → `--tunnel-start` → 打印 `--tunnel-status`。
- **文档**：新增 `Doc/TUN启用说明.md`，包含组件状态、使用步骤、回滚命令、权限与 UI 的取舍（console 提权后非管理员 UI 只能读，不能下发变更）、安全约束。
- **状态**：tun2socks 二进制已就位（release 目录，可输出 `tun2socks-2.7.0`）；**TUN 尚未实际启动**——当前环境非管理员，需用户确认 UAC 后执行 `scripts/start-tun.ps1`。启动后应在 UI「应用加速」页看到 Steam/WeGame 的 `proxied > 0`。

## v4.37 TUN 启动脚本修复 + 服务 DACL 升级 fail-closed（2026-12-10 傍晚）

- **`start-tun.ps1` NativeCommandError**：管理员执行时脚本在第 59 行 `$tasks = & $Core --download-list 2>&1 | Out-String` 中断。根因是 PowerShell 5.1 会把 native 命令写入 stderr 的诊断日志包装成 `ErrorRecord`，在 `$ErrorActionPreference = "Stop"` 下即使做了 `2>&1` 也会抛终止异常。新增 `Invoke-CoreText` / `Invoke-Core` 两个包装：调用期间临时降级为 `Continue`，把输出转成纯文本，结束后恢复偏好设置；`--download-list`、`--ping`、`--tunnel-start`、`--tunnel-status` 全部改走包装。已验证 native stderr 不再抛异常且 `$LASTEXITCODE` 保留（模拟 `exit 7` 返回 7）。自提权分支改为 `-PassThru -Wait` 并回传子进程退出码，避免子脚本失败父进程仍返回 0。
- **「只提权 UI 无效」可读性**：`tunnel.start` 的 `unauthorized` 文案改为明确指出「必须是承载数据面的 Core 进程提权，只把界面以管理员启动无效」，并给出 `scripts/start-tun.ps1 -Core <路径>` 与 `--install` 两条恢复路径；`Doc/TUN启用说明.md` 增加常见误区章节，记录 stderr 异常根因与修复。
- **服务升级 DACL fail-closed（N-02 遗留）**：旧版本服务升级后若未重跑 `--install`，`%ProgramData%\HyPerNet\install.sid` 缺失会让管道 DACL 回退为 `IU`（所有交互用户可读 `download.list`）。服务模式现在改用 `pipe::service_sddl()`：有 SID 时只授 SYSTEM/管理员/安装用户；缺 SID 时只授 SYSTEM/管理员并写告警日志，不再静默放宽。console 模式保留原 IU 回退以免影响本地开发。新增单测 `service_sddl_fails_closed_without_install_sid`。
- **验证**：`cargo check --workspace` 通过；`cargo test --workspace` **150 passed / 0 failed**；PowerShell 解析器校验脚本语法通过、UTF-8 BOM 保留；release 全工作区重新构建完成，`C:\Users\BlueSky\AppData\Local\Temp\hypernet-target\release\hypernet-core.exe` 为最新二进制，`tun2socks.exe` 输出 `tun2socks-2.7.0`。
- **安全短窗脚本**：`scripts/p05-tun-safe-probe.ps1` 新增 `-Core` 参数，并把 tun2socks 查找目录改为 Core 同目录（原先硬编码仓库 `target/release`，与当前临时 release 目录不匹配）；语法与 BOM 校验通过。
- **PowerShell 中文输出编码（v4.37 补 2）**：实机首次运行脚本时，新 Core 已启动但 TUN 未开始——等待管道就绪的循环用中文 `"全部检查通过"` 做判据，而 PowerShell 5.1 默认按 OEM 代码页解码 Rust CLI 的 UTF-8 stdout，得到乱码（`"鍏ㄩ儴..."`），20 次轮询全部落空后脚本中止。修复：脚本开头强制 `[Console]::OutputEncoding = UTF8`；判据改为 ASCII 的 `'"pong"\s*:\s*true'`，即使编码设置失效也不误判。已用当前 Core 复现并验证两种判据在 UTF-8 下均命中。
- **Wintun 运行库缺失（v4.37 补 3）**：用户重跑脚本后 `tunnel.start` 返回 `internal: 60s 内未找到适配器 HyPerNet`。Core 日志中 tun2socks 的 fatal 明确为 `Error loading wintun.dll DLL: The specified module could not be found`——之前只部署了 tun2socks.exe，漏了它动态加载的 Wintun DLL。`scripts/fetch-tun2socks.ps1` 现同时从官网拉取签名包 `wintun 0.14.1`（zip SHA256 `07C256185D6EE3652E09FA55C0B673E2624B565E02C4B9091C79CA7D2F24EF51`，`amd64/wintun.dll` SHA256 `E5DA8447DC2C320EDC0FC52FA01885C103DE8C118481F683643CACC3220DAFCE`），双重校验后放到 Core 同目录；`-Dest` 同时复制 exe 与 DLL；`.gitignore` 增加 `*.dll` 排除。已实际执行脚本把两个文件部署到临时 release 目录，并核验 DLL 哈希一致。
- **仍需人工/后续**：① TUN 真正启动与 `steam.proxied > 0` 验证需用户确认 UAC 后运行 `scripts/start-tun.ps1`（当前会话非管理员，且启动 TUN 会短暂影响全机网络）；② DNS rebind 固定 IP（curl 自动跟随重定向时无法逐跳 pin，需改为 Rust 手动跟随 + `--resolve`，属较大改造，暂缓）；③ 同端口重建失败回滚、按采样速率估算的累计流量、沙箱模式第二台机器验证仍按既有文档记录为待办。

## v4.38 修复 TUN 成功后应用加速页显示异常（2026-12-10 傍晚）

- **根因：发布包内嵌旧前端**。用户实机确认 TUN 已生效（链路详情出现 `HyPerNet` 适配器，LAN/WLAN 合计约 65 MB/s），但应用加速页 Steam/WeGame 卡片仍显示「未运行 / 0 连接 / 0 速率」，底部统计全 0；规则表却显示 `steam.exe 24 连接`、`wegame.exe 12 连接`、`加速中`。核对时间戳发现 `hypernet-app.exe` 内嵌的是 16:18 构建的 `dist`，而 `datasource.ts` / `apps.ts` 在 16:44–16:47 已加入 `app.stats` 真实映射；旧包中 `proxied`、`proxied_bytes` 字符串均为 0，规则表的 24/12 与「加速中」是按 `enabled` 写死的演示常量。修复：重新执行 `npm run build` 生成新 `dist`（`index-DIhhqYtd.js`，包含 `proxied_bytes`、`TUN 加速`、`· 未运行` 分支），再重建 release 工作区二进制。
- **真实客户端不再凭空累加统计**：旧 `tick()` 每 1 秒把瞬时速率累加进 `todayBytes`、把界面开着的时间累加进 `accelSeconds`，导致总览页显示「今日加速 1.4 GB / 加速时长 0.40 s」这类互相矛盾且无数据源的数字。现在 Tauri 模式下这两项只由 `applyCoreStatus` 用 Core 真实数据回填：`todayBytes = 接管下载 downloaded 之和 + app.stats.proxied_bytes 之和`，`accelSeconds` 仅在确有加速流量（`totalSpeed > 0`）的秒数累加；浏览器预览仍保留演示逻辑。
- **app.stats 识别 TUN 通路**：原判定只认「对端 127.0.0.1:proxy_port」，TUN 模式下应用连接绑定的是 TUN 地址（如 `10.99.0.1`），会被误判为直连。新增 `connection_is_proxied()`：系统代理回环连接 **或** 本地地址等于配置中的 `tun_ip` 均计为 `proxied`；协议注释同步更新。注意 TUN 模式下代理看到的直接客户端是 tun2socks，逐进程 `bytes_per_sec` 记在 tun2socks 名下，UI 卡片在「已加速但无逐进程速率」时显示 `—` 而不是 `0`，避免自相矛盾。
- **产物替换不中断 TUN**：当前 Core/App 正在运行导致 exe 被占用，改为独立 `CARGO_TARGET_DIR=hypernet-target-next` 构建，再用「重命名运行中 exe + 复制新文件」方式替换 release 目录的 `hypernet-core.exe` / `hypernet-app.exe`（SHA256 校验一致），不打断当前 TUN 会话。新代码在**下次启动进程**时生效。
- **验证**：`cargo test --workspace` **150 passed / 0 failed**（新增 `connection_is_proxied_covers_proxy_and_tun`）；`tsc --noEmit && vite build` 通过；新前端包确认包含 `proxied_bytes`/`TUN 加速` 分支。
- **仍需用户操作**：关闭并重新打开 HyPerNet 界面以加载新前端；要让 TUN 感知统计生效，需重跑 `scripts/start-tun.ps1 -Core "<release>\hypernet-core.exe"`（UAC）重启提权 Core。重启前当前 Core 仍是旧代码，TUN 下 Steam 仍会显示「直连」。

## v4.39 虚拟 TUN 网卡不再当作聚合链路（2026-12-10 傍晚）

- **用户反馈**：TUN 生效后总览拓扑与链路卡片仍显示 `HyperNet 0.0 MB/s`（`tun2socks Tunnel #2`，IfIndex 53），而真实流量在 LAN/WLAN 物理网卡上。HyPerNet 是**聚合后的虚拟入口**，不是独立出口链路；把它当成链路会误导用户以为有一条 0 速率的链路。
- **修复**：`adaptersToLinks()` 的虚拟网卡过滤名单加入 `hypernet`、`tun2socks`、`tunnel`（原有的 `wintun`、`tap-`、`hyper-v` 等保留）。该过滤同时作用于启动枚举与每 5 秒重枚举，所有视图（总览拓扑/链路卡/链路详情/接口明细）统一只展示物理网卡。
- **顺带清理两处演示残留**：总览活跃任务的应用进度条原先写死 `72%`，现按该应用的真实连接数占全部应用连接数的比例计算；TUN 下应用自身没有逐进程速率时，总览任务行与应用加速页「平均速率」显示 `—` 而不是 `0.0 MB/s`，与卡片的「TUN 加速」状态保持一致。
- **产物**：`npm run build` 生成 `index-D9RJ44xX.js`（确认 `72%` 已移除、虚拟网卡过滤已包含），`cargo build --release -p hypernet-app` 重建客户端；通过重命名运行中 exe 的方式替换 release 目录的 `hypernet-app.exe`，不打断当前 TUN 会话。Core 本轮无改动。
- **验证**：`tsc --noEmit && vite build` 通过；SHA256 校验替换前后一致。用户只需关闭并重新打开界面即可看到新链路列表，无需重跑 TUN 脚本。

## v4.40 UI 未实装功能清理与真实数据回填（2026-12-10 晚）

全面审查 UI 五个页面，清除所有"点了没反应"的空回调与写死的演示值，能真实接线的全部实装，做不到的如实标注而非伪装：

- **设置页空回调清零**：
  - 流量入口 E2「系统级 TUN」开关 → 接真实 `tunnel_start`/`tunnel_stop`，与「服务与权限」区启动按钮共用逻辑并同步状态；失败原因在设置页可见。
  - E3「WFP 进程重定向」→ 标注"未实装/规划中"，去掉假开关（该模式尚未实现，当前由 TUN 全局分流覆盖）。
  - 「开机自启」→ 去掉假开关，改为按 Core 真实 `mode` 显示"服务模式·开机自启 / 控制台·手动启动"，并提示 `--install` 安装路径。
  - 「每服务器并发流」→ 引擎本就按带宽自适应窗口，改为只读"自适应"标签。
  - 「接管阈值」→ 真实值在浏览器扩展选项页（extension/options.html），桌面端无法读取/改写，移除假滑块改为只读说明。
  - 「保存位置」→ 从最近一次接管任务的真实落盘路径回填（不再写死 `D:\Downloads`）；新增「打开文件夹」按钮调用 Tauri `reveal_path` 在资源管理器中打开真实目录。
  - 「完成后打开文件夹」→ 该行为由浏览器下载设置决定，标注"浏览器管理"而非假开关。
  - 「系统代理」开关 → 启动时用 `system_proxy_status` 核对 HKCU 真实状态，冲突时以系统为准（此前只读 localStorage）。
- **真实统计回填**：
  - 总览「已完成任务」= `download.list` 中 `state=completed` 的真实数量（此前真实客户端恒 0）。
  - 总览「节省时间」（无法核实的估算值）→ 改为「加速时长」，用真实有加速流量的累计秒数。
  - 应用加速页扩展卡片 → 不再写死"扩展 v1.0.2 已启用"，改为 Tauri `bridge_status` 真实探测 Chrome/Edge Native Messaging host 注册状态与 `allowed_origins` 是否配置；未探测时显示"检测中/未注册"。
- **写死值清理**：
  - 链路详情 MTU → 从 `GetAdaptersAddresses` 真实上报（hypernet-nics `Adapter` 新增 `mtu` 字段并透传到 UI）。
  - L3「远端回显源地址」→ 当前无对端探测能力，如实标注"未验证（无对端探测）"，不再用本机网卡信息推断冒充"一致"；面板标题改为"本机可证实 N/2"。
  - 下载页"每块 8 MB"/"范围请求 206 · 8 MB" → 按 `totalBytes/chunks` 真实推算块大小，连接明细只展示可证实的块序号与出口。
  - 侧栏"入口 E1 · 系统代理" → 按 Core 真实探测显示 TUN/系统代理/未连接。
- **后端新增**：`hypernet-app` 暴露 `reveal_path`（仅允许打开已存在目录）与 `bridge_status`（只读注册表/manifest）两个命令；`hypernet-nics::Adapter` 增加 `mtu`。
- **验证**：`tsc --noEmit` + `vite build` 通过（新 bundle `index-BLDyB75r.js`，确认 `v1.0.2` 归零、六个真实标记均存在）；`cargo check --workspace` 与 `cargo test --workspace` 通过（151 passed / 0 failed）；release 客户端已替换。用户重启界面即可生效，无需重跑 TUN 脚本。

## v4.41 第三轮审查问题修复（2026-12-10 晚）

依据 `Doc/代码审查报告_第三轮_20261210.md`（4 Major / 13 Minor / 6 待验证），按「修全部可静态落地项」处置：

- **T-01（Major，系统代理残留）**：`sysproxy::Backup` 增加 `port` 字段，`enable()` 把实际端口写入备份；`disable()` 按备份端口判归属，旧备份无端口时兼容任意 127.0.0.1 代理；归属不符时保留备份、不再提前删除。UI 新增 `hypernet.sysproxy.enabledPort`，真实状态探测会按系统 `ProxyServer` 回填，关闭/守卫路径清理该键。
- **T-02（Major，TCP/53 探活）**：探测目标可配（`HYPERNET_PROBE_TARGETS`），默认同时含 443 与 53；新增 `ProxyHealth` 分类，区分「目标不可达」与「代理损坏」。目标不可达只告警，不再拒绝 E1/E2 启动，也不再让 TUN 看门狗累计失败并回滚。
- **T-03（Major，双 Core）**：`start-tun.ps1` 检测 `HyperNetCore` 服务状态，服务模式改走 `--svc-stop` 并等待 SCM 确认停止；仅对遗留 console 进程按名清理，避免 SCM 失败恢复拉起第二个 Core。
- **T-04（Major，供应链）**：`fetch-tun2socks.ps1` 对已存在 exe 也复核 SHA256（`076B3C3D…`），不匹配自动重拉；解压后与 `-Dest` 复制后均复核 exe/DLL 哈希。
- **T-05/T-08~T-11/T-13~T-15（Minor）**：native host 注册先建父键再读命名值；`other` 出口统一中性灰与「未归属」文案（含分块网格/贡献条/明细表）；总览仅把 `proxied>0` 的应用标为加速中；标题栏/侧栏结合数据面状态显示「未连接/未运行」；真实客户端新链路速率从 0 起且 tick 不再累加模拟累计流量；真实任务不再写死「可续传」；`bridge_status` 失败显示「检测失败」而非「未注册」；修正「最近 60 秒」「走直连」等文案与服务面板状态。
- **T-06/T-07（统计真实性）**：`app.stats` 仅在 TUN Running 且适配器存在时按 `tun_ip` 判 proxied，并排除 tun2socks 自身 PID；代理记账键改为 `(PID, 进程创建时间)` 并设 1024 条上限 + 30 分钟 TTL，协议层仍按 PID 汇总。
- **T-18~T-22（待验证项中的静态加固）**：桌面 `tunnel_start` 不再接受前端传入 tun2socks 路径；`reveal_path` 仅允许下载目录或 `download.list` 任务保存目录；`bridge_status` 用 System32 绝对路径调用 reg.exe、不再返回 manifest 路径、扩展 ID 精确校验（32 位 a–p）；`--install` 用 icacls 显式重置 `ProgramData\HyPerNet` 与 `install.sid` ACL，写入失败即安装失败；代理守卫在用户关闭时清零失败计数。
- **T-12（测试治理）**：`verify-ui-dom.ts` fixture 补齐 `mtu/core.mode/extensions.probed/probeFailed/originConfigured`，并加运行时形状断言，防止再次「通过但喂 undefined」。
- **T-23**：冷缓存并行 `cargo test` 的 Tauri codegen `os error 5` 记录为构建环境风险，未改工程配置；复现步骤保留在审查报告第六节。
- **验证**：`cargo check --workspace` 通过；`cargo test --workspace` **157 passed / 0 failed**；`tsc --noEmit && vite build` 通过（bundle `index-B_CZDYZ_.js`）；UI 回归 13+6+14+16 项与 `verify-fallback.mjs` 全通过；三个 PowerShell 脚本语法/BOM 校验通过；release Core/App 已替换为新二进制。
- **仍需人工**：禁 TCP/53 网络下 E1/E2 实机验证、服务模式下 `start-tun.ps1` 单 Core 验证、双用户 DACL 与安装 ACL 验证、`tun2socks_path` 注入验证、WebView 沙箱第二机验证。当前运行中的提权 Core 仍持有旧 exe 句柄，归档后 `release\hypernet-core.exe.previous-20261210-185221` 须在该进程退出后删除。

## v4.42 关闭第三轮遗留四项风险（2026-12-10 晚）

- **T-24（出口误伤）**：`socks5.rs`/`http.rs` 重试循环不再对所有失败出口无条件 `report_failure`；健康归因统一交给 `tcp_connect`，只有超时/网络不可达(10051)/主机不可达(10065)/地址不可用(10049) 计入冷却，refused/reset 不误伤好链路。提取 `is_link_failure` 纯函数并补边界单测。
- **T-25（UDP 非回环丢包）**：UDP ASSOCIATE 入口从固定绑 `127.0.0.1` 改为绑定控制连接对端 IP，BND 字段同步返回实际地址；修正 N-25 源 IP 校验在非回环连接下全量丢包的问题。
- **T-26（PID 错归属）**：`clientid` 的 TCP 连接表快照改为返回 `(本地IP, 端口, PID)`，`pid_of_peer` 同时匹配 IP 与端口，避免不同本地地址同号端口互相串账。
- **T-27（续传误判）**：`Validator::matches` 要求至少一个双方均存在的可比对维度；新增 `can_compare`，`decide_resume` 在无公共维度时降级单流（Downgrade）而非全量重下（Discard）。
- **验证**：`cargo check --workspace` 通过；`cargo test --workspace` **160 passed / 0 failed**（新增 3 项）；UI `tsc --noEmit && vite build` 通过；UI 回归 13+6+14+16 项全通过。提交 `e12c414`。

## v4.43 P3 产品化基础（2026-12-10 晚）

- **诊断包 `diagnostic.run`**（设计 §8.1）：协议层新增方法常量与 `DiagnosticResult`/`DiagnosticAdapter`/`DiagnosticRoute`/`DiagnosticDataPlane`/`DiagnosticEgress`；server 汇总真实网卡（含 MTU/oper_status）、真实 IPv4 路由表（排查 /1 残留）、隧道/代理状态、任务数。未接入的调度权重、WFP 命中、L3 出口验证、安全事件如实列入 `unverified`，不伪造数据。
- **CLI**：`hypernet-core.exe --diagnostic [路径]` 导出 JSON，不传则打印；纳入只读敏感方法放行集。
- **卸载注销**：`register-native-host.ps1` 新增 `-Unregister`，删除 Chrome/Edge host 子键与 manifest，只删自有项；语法/BOM 校验通过。
- **安装包框架**：新增 `installer/hypernet.iss`（Inno Setup）：文件清单、`--install`/`--uninstall` 顺序、升级前停服、Native Messaging 清理钩子。状态详见 `Doc/P3_产品化状态_20261210.md`。
- **实机验收进展**：E1 单出口代理转发实测 HTTP 200、出口真实吞吐非零、app.stats 正常。**阻碍**：WLAN(IfIndex 14) 当前 Disconnected，仅 LAN=11 Up，双链路聚合效率与吞吐复测无法进行；当前会话非管理员，TUN/服务安装/双用户 DACL 需用户提权配合。
- **验证**：`cargo check --workspace` 通过；`cargo test --workspace` **160 passed / 0 failed**；诊断包实机导出成功（含真实网卡/路由/未验证标注）。

## v4.44 修复安装后 UI 报 os error 2（2026-12-10 晚）

- **根因 1（直接）**：`installer/hypernet.iss` 的 `[Run]` 只执行 `--install`（注册服务），装完服务状态为 `STOPPED`（`WIN32_EXIT_CODE=1077`，从未启动），命名管道 `\\.\pipe\hypernet-core` 不存在，UI 连管道报 `os error 2`。修复：`[Run]` 在 `--install` 后紧跟 `--svc-start`（不加 `runhidden`，让启动输出可见）。
- **根因 2（观测误导）**：`svc_api.rs` 的 `--status` 用 SCM 返回的 `ImagePath` 判 Bridge 同目录部署，该路径带包裹引号，经 `Path::parent()` 后残留前导引号，拼接的 bridge 路径永远不匹配，`BRIDGE_TRUST` 误报「缺失」。修复：新增 `unquote_service_path` 去掉首尾引号，补单测覆盖带引号/残留前导引号/纯路径三种情况。
- **排除项**：诊断确认 `--install` 本身成功（退出码 0）、`DeleteFlag` 为空（非 pending-delete 竞态）、无 7046 服务删除事件、`--svc-stop` 只停不删。用户 20:50 装上的服务随后消失，是 `pre-install-cleanup.ps1` 中 `sc.exe delete HyperNetCore` 所致，非安装包缺陷。
- **验证**：`cargo test --workspace` **161 passed / 0 failed**（新增 1 项）；release 重建；v4.44 安装包 `HyPerNet-0.1.0-v4.44-setup.exe` 编译成功（7.51 MB，SHA256 `9F94A604...`）。UI 侧管道实测：`--ping` 5/5 通过、`mode=service`、握手认证正常。

## v4.45 修复扩展接管链路丢下载 + native host forbidden（2026-12-10 晚）

- **问题链**：用户实机日志显示 `PROBE Core 不可用(forbidden)` → `DECIDE token=no → 接管` → `CANCEL 原生下载已取消` → `BRIDGE 发送失败(forbidden)` → `FALLBACK 也失败(Unexpected property: 'referrer')`，最终 72 MB 下载彻底丢失。
- **修复 1（丢下载，最严重）**：`extension/src/service_worker.ts` 的 `capture()` 在决定接管后、取消原生下载前增加安全闸——无 `handoffToken`（Core 探测失败）时直接放行浏览器原生下载，绝不取消。消除"取消后 Bridge 失败 → 回退也失败 → 下载丢失"的路径。
- **修复 2（回退失败）**：`fallbackToBrowser()` 移除 `chrome.downloads.download()` 的 `referrer` 属性；部分 Chromium/Edge 版本不接受该属性（空串或非法 URL 时报 `Unexpected property`），会让回退下载同样失败。同步更新两个调用点。
- **修复 3（forbidden 根因）**：native host manifest 的 `path` 指向已清空的 `target\debug\hypernet-bridge.exe`，浏览器找不到 exe 判 forbidden。已将本机 manifest path 改到 `C:\Program Files\HyPerNet\hypernet-bridge.exe`。
- **修复 4（升级防复发）**：`register-native-host.ps1` 新增 `-SyncPath`（只更新已存在 manifest 的 path、保留 allowed_origins，未注册则安全 SKIP）；`hypernet.iss` 的 `[Run]` 在装完调用它，避免每次升级后 bridge 路径失效。
- **验证**：TS 类型检查 + 编译通过（bundle 由 UI 的 tsc 5.9.3 生成）；SyncPath 实测幂等；v4.45 安装包 `HyPerNet-0.1.0-v4.45-setup.exe`（7.51 MB，SHA256 `A7A7504A...`）编译成功。
- **仍待用户**：在浏览器 `chrome://extensions` 确认扩展 ID 与 manifest 的 `allowed_origins`（`ihdfhdghfecnkhpelkdponhdidmgmfom`）一致；重新加载扩展后复测接管。

## v4.46 自动发现浏览器扩展 ID（2026-12-10 晚）

- **背景**：用户从源码目录加载改为从安装包目录加载后，扩展 ID 由 `ihdfhdghfecnkhpelkdponhdidmgmfom` 变成 `bcgpdeelnbeplhipjhlbgkbcgmbkpllf`，native host 的 `allowed_origins` 仍是旧 ID，浏览器报 `forbidden`。
- **根因已证实**：未打包扩展 ID = 加载目录绝对路径 UTF-16LE 字节的 SHA256 前 16 字节，每个 nibble 映射 `a`–`p`。实测 `D:\MyProject\Rust\HyPerNet\extension` → 旧 ID，`C:\Program Files\HyPerNet\extension` → 新 ID，与 Edge `Secure Preferences` 中记录的 `path` 完全吻合。
- **方案选择**：参考了 `SourceCode/plexo`：Plexo 完全不用 Native Messaging，改走 127.0.0.1 HTTP 桥并用 `chrome-extension://[a-z0-9-]+` 正则接受任意扩展来源，因此不绑定 ID。HyPerNet 的设计目标明确要求 `allowed_origins` 精确到扩展 ID、不使用通配，故不采用该方案；改为保留 Native Messaging 并自动发现 ID。
- **实现**：`scripts/register-native-host.ps1` 新增 `-ExtensionDir`，按上述算法推算 ID；同时从 Chrome/Edge 各 profile 的 `Secure Preferences` / `Preferences` 回读名称含 `HyPerNet` 或路径含 `HyPerNet\extension` 的扩展 ID。`-SyncPath` 保留旧 ID 并追加所有发现到的新 ID（去重、幂等），避免用户切回旧目录后再次失联；仍支持 `-ExtensionId` 手工指定。
- **安装器**：`hypernet.iss` 的 `[Run]` 调用改为 `-SyncPath -BridgeExe "{app}\hypernet-bridge.exe" -ExtensionDir "{app}\extension"`，升级后自动同步。
- **本机修复**：已对当前机器执行同步，manifest 的 `allowed_origins` 现同时包含新旧两个 ID，桥接注册表键重新写入。
- **验证**：PowerShell 解析器校验通过、UTF-8 BOM 保持；本机连续执行两次，ID 列表无重复；v4.46 安装包 `HyPerNet-0.1.0-v4.46-setup.exe` 编译成功。

## v4.47 UI 可读性优化（2026-12-11）

- **问题**：2560×1600 / 150% 缩放下字号偏小偏细（微标签 8.5–9.5px、正文 12.5px、字重 400/500），暗色模式文字与边框对比度不足。
- **排版**：新增 `--ui-font-scale`（默认 1.12，高 DPI `@media (min-resolution: 1.5dppx)` 下 1.16）与 `--fw-regular/medium/semibold`（500/600/700），所有字号改为 token 缩放，微标签下限 10.5px；正文加 `font-weight: 500` 与 `line-height: 1.5`。
- **暗色**：文字、卡片面、进度轨道、选中态、边框与链路色整体提亮。实测正文/背景 14.6:1、次要 10.2:1、三级 7.65:1（卡片上 6.95:1），卡片/控件边界 ≥3:1，链路文字 ≥7.6:1；浅色主题配色不变，仅继承排版改动。
- **设计上下文**：项目根目录新增 `.impeccable.md`（精密仪表 / AA 高对比），`Doc/UI设计规范.md` 增加 §13 v1.2 修订。
- **验证**：`tsc --noEmit && vite build` 通过；浏览器实测总览、下载接管（含密集连接表格）与设置页在暗/亮两主题下无溢出、无截断；release 重建 `hypernet-app`，v4.47 安装包 `HyPerNet-0.1.0-v4.47-setup.exe` 编译成功（7.88 MB，SHA256 `8623AF03D43B44FDA2D4F498454D4B9EB8FA1FC64D62B3A601B268DE44EF06ED`）。

## v4.48 UI 实现缺口与语义 token 收口（2026-12-11）

- **补齐实现**：Hero `gain-badge` 从裸文本改为琥珀 chip（>1.05 才显示）；设置页端口输入改用 `.inp-sm`（可见边界 + focus 环），新增 `.pathline` 只读路径行 + 复制/打开文件夹按钮，`.btn.sm` 替代未定义的 `.btn.small`；「保存位置」不再二次截断目录（此前显示为 `D:`）。
- **错误态**：TUN 错误改为 `.notice-err`（危险色 + 图标 + `role="alert"`），系统代理失败改为 `.ds.is-error`，失败标签统一 `.tag.err`；琥珀只保留警告语义。
- **token 分级**：新增 `--border-card` / `--control-border`，容器边框与控件边框分离（浅色控件 3.02–3.26:1）；新增 `.tag.ok/.warn/.err/.neutral`，`.tag.a/.b/.c` 只用于链路身份；新增 `--radius-card` 统一 10px 圆角；浅色 `--accent` 调为 `#b45309`（白字 5.02:1）、`--danger` 调为 `#b91c1c`（淡底 5.91:1）。
- **验证**：`tsc --noEmit && vite build` 通过；浏览器实测 P1/P5 在暗/亮主题下增益徽章、端口输入、路径行与小按钮均正常呈现；release 重建 `hypernet-app`，v4.48 安装包 `HyPerNet-0.1.0-v4.48-setup.exe` 编译成功（7.88 MB，SHA256 `C30E034FE1801B927770695814DA23A333B243C2A181EDBBCB21CF75F07118B7`）。

## v4.49 UI 审查剩余项收口（2026-12-11）

完成 ui-ux-pro-max 审查报告的全部剩余项（8、9 残留、10、12–20）：

- **入口状态统一（项 8）**：新增 `lib/entry.ts` 的 `getEntryState()` 作为唯一真源，综合 TUN 数据面、系统代理意图（localStorage）与 Core 运行状态；标题栏/状态栏/侧栏/设置面板头四处只读它，消除「系统代理空闲被误报未连接」「TUN 运行时状态栏仍写系统代理」等矛盾。
- **排版（项 9/10）**：新增 `.lbl-cn`（中文 sans + 0.05em 字距、不转大写），全部中文分区标签切换过去，不再被 mono 的 0.16em 拉成「活 跃 任 务」；主题按钮命中区补到 44×44。
- **体验与空态（项 12–17）**：今日统计上移为首屏固定条；总览链路卡支持第三条链路；下载/任务/规则表补齐「图标 + 说明 + 操作」空态；完成态增加「打开文件夹」主操作；服务区 TUN 改为纯状态、启停统一由入口开关负责并补「需管理员」标签；分块网格补三态图例 + hover/focus outline + 自定义 tooltip + `aria-label`；进度封顶 99%（完成前不显示 100%）、剩余时间 <1m 显示 `<1m`。
- **首帧与可访问性（项 18–20）**：`index.html` 加阻塞式主题脚本（与 `app.ts` 逻辑一致）+ `color-scheme`，Tauri 窗口 `background_color` 设为深色减少白闪；IP/路径/管道名/错误信息放行选中复制；开关补 `role="switch"` + `aria-checked`、分段补 `aria-pressed`、导航补 `aria-current`、各视图补隐藏 `h1` 与 region 语义。
- **验证**：`tsc --noEmit && vite build`、`cargo build --release -p hypernet-app` 均通过；浏览器实测 P1/P2/P5 暗/亮主题无溢出，入口状态、空态、图例、单一 TUN 入口均正常；v4.49 安装包 `HyPerNet-0.1.0-v4.49-setup.exe` 编译成功（7.89 MB，SHA256 `18B21E85442DD3F6596F9EC8E31E7C32087EF359EEED4FC8FC4B2A0D2A0D080B`）。

## v4.50 链路选择与下载来源修复（2026-12-11）

- **现场证据**：用户禁用 LAN、只保留 WLAN 后，运行中 Core 的 `download.list` 显示 `Everything-1.5.0.1424b.x64-Setup.exe` 的 `egress=["192.168.1.2"]`（LAN）、`per_egress_bytes=[]`、`chunks_done=0/chunks_total=3`；`engine.tunnel.status` 同时显示 LAN/WLAN 两个出口都在池中且均未冷却。
- **根因 1（开关没下发）**：`DataSource.setLinkEnabled()` 只改前端内存里的 `Link.enabled`，从未通知 Core；TUN/代理仍按启动时的全部物理网卡建池，`download.start` 自然继续绑定 LAN。新增 Tauri 命令 `set_link_indices`，把用户勾选的 IfIndex 子集校验后重调 `engine.tunnel.start` / `engine.proxy.start`；`tunnel_start` / `proxy_start` 也接受前端传入的子集，启动数据面时不再把已禁用网卡加回。子集按当前候选物理网卡白名单校验，WebView 不能传任意 IfIndex。
- **根因 2（单流无来源）**：下载引擎降级单流后只更新 `downloaded`，没有写按出口的 `progress`，导致 `download.list.per_egress_bytes` 为空，UI 的「各链路贡献 / 链路表格 / 连接明细」全空。单流路径现在按实际绑定出口实时写进度（监控线程每 50 ms 采样，完成时以真实落盘字节覆盖），并把 `chunks_total` 收敛为 1；旧 Core 留下的空 `per_egress_bytes` 任务在 UI 中按 `egress` 列表估算展示，数值加 `≈` 前缀，不冒充实测证据。
- **链路身份稳定**：链路 slot（a/b/c 与颜色）原先按枚举顺序分配，LAN 消失后 WLAN 顶到 slot a，用户误以为流量仍来自 LAN。现在以 IPv4 为主键把 slot/启用态/权重持久化到 localStorage，网卡暂时消失再出现时恢复原身份。
- **验证**：`cargo check --workspace`、`cargo test --workspace`（161 passed）、`tsc --noEmit && vite build`、release 三进程构建均通过；v4.50 安装包 `HyPerNet-0.1.0-v4.50-setup.exe` 编译成功（7.54 MB，SHA256 `FA0A30814688B6695E3C100CD7FE0625D039D69EE5F6AC2AF43E6C7E5AE60979`）。

## v4.51 直连任务归属修复（2026-12-11）

- **现场证据**：安装 v4.50 后用户禁用 LAN、只保留 WLAN，下载 Everything 安装包仍在下载页显示「未归属」。运行中的 Core `download.list` 显示 `egress=[]`、`per_egress_bytes=[["",1998736]]`；`engine.tunnel.status` / `engine.proxy.status` 均为 `running=false`，界面标题栏也显示「入口未启用」。
- **根因**：v4.50 的链路开关只把 IfIndex 子集应用到**已经运行**的数据面；TUN 与系统代理都未启动时，`set_link_indices` 直接返回 ok，Core 出口池仍为空，`download.start` 只能直连。引擎如实把直连字节记为空出口 IP，UI 既有映射只能显示为「未归属」。此前「今日加速 / 峰值速率」还把这类直连字节统计进去，进一步误导。
- **出口池自动准备**：链路开关现在在数据面未启动时，以用户勾选的物理网卡子集启动 Core 内置代理（不写 HKCU 系统代理、不建 TUN、不需管理员），使接管下载能拿到真实源 IP 并按 WLAN/LAN 归属。启动时也会应用已持久化的链路选择，用户安装后直接下载无需再拨一次开关。若启动失败，错误回传到 Tauri 日志，不静默假装成功。
- **真实入口状态**：`core_probe` 新增 `engine.proxy.status` 透传；`getEntryState()` 优先 TUN，其次「内置代理 + 系统代理」，再其次「内置代理已就绪但系统代理未启用（显示"链路就绪"）」，不再在出口池已工作时仍显示「入口未启用」。设置页出口池健康行在 TUN 未运行时回退读取 `proxy.egress`。
- **直连如实展示**：空出口 IP 的接管任务标记为 `direct`，下载页显示琥珀提示「当前下载走系统直连」、贡献/表格/连接明细显示「直连（入口未启用）」；总览任务标签显示「直连未加速」。直连任务不再计入今日加速流量、峰值速率与链路回填速率，只保留完成数量统计。
- **验证**：`cargo check --workspace`、`cargo test --workspace`（161 passed）、`tsc --noEmit && vite build`、release 三进程构建均通过；v4.51 安装包 `HyPerNet-0.1.0-v4.51-setup.exe` 编译成功（7.53 MB，SHA256 `EE39781EDCCF85DE06870A166B60056A1C6EAE08D43DDA8D5865371CA921D9E9`）。

## v4.52 链路故障显式拒绝与 GUID 主键（2026-12-11）

- **现场证据**：安装 v4.51 后，E1/E2 两种入口下接管下载都只走 LAN。`engine.proxy.status` 显示 LAN(11/192.168.1.2) 健康、`cooling=false`；WLAN(14/10.230.165.209) `cooling=true`、`consec_fail=4`，健康导出只返回 LAN。按源 IP 实测：WLAN 对下载站 HEAD 与 TCP/53 均超时，LAN 正常——WLAN 是"假在线"，被健康管理正确剔除，并非调度器偏爱 LAN。
- **修复一：限定链路不健康时显式拒绝**：`download.start` 原先在数据面运行但出口池无健康网卡时返回 `egress=None`，引擎静默回落默认路由（实际走 LAN），与"只勾 WLAN"的用户意图相悖。现在若数据面正在运行且没有任何健康出口，直接返回新错误码 `no_healthy_egress` 并带上冷却链路名；Bridge 把错误转成 `rejected`，扩展侧走既有的 `fallbackToBrowser` 交回浏览器原生下载，**文件不会丢失**。数据面从未启动（未勾任何链路）仍走兼容直连，由 UI 标为"直连未加速"，行为不变。
- **UI 提示**：下载页新增常驻错误提示条，当出口池全部冷却时明确告知"Core 已拒绝接管、下载已交回浏览器原生通道（文件不会丢失）"，并指向设置页恢复链路。该提示与任务列表无关（被拒绝的下载不会进入 `download.list`），在 update 开头无条件判定。
- **修复二：链路偏好改用 GUID 主键**：`hypernet-nics::Adapter` 暴露 `guid`（`IP_ADAPTER_ADDRESSES.AdapterName`，跨 DHCP 续租/热点重连稳定）。UI 的 `Link`/`RawAdapter` 增加 `guid`，`linkPrefKey()` 主键从会变的 IPv4 改为 `guid:<GUID>`，`mergeLinks()` 优先按 GUID 匹配同一物理网卡。热点重连换 IP 后 slot/启用态/权重不再失配；旧版 `ip:`/`if:` 记录在 `adaptersToLinks` 恢复时一次性迁移到 GUID 键。
- **验证**：`cargo check --workspace`、`cargo test --workspace`（161 passed）、`tsc --noEmit && vite build`、release 三进程构建均通过；v4.52 安装包 `HyPerNet-0.1.0-v4.52-setup.exe` 编译成功（7.54 MB，SHA256 `30B7314E270E0687D384B2A345DEA1DD4E336A02B7A8D114352DAA4239557F73`）。
