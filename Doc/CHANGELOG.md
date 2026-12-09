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

