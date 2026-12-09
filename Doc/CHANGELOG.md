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

