# 变更记录

## v1.0 基线（2026-12-09）

- 确立需求边界：仅 Windows 10/11；浏览器按 100 MB 阈值分流；Steam/WeGame 只加速不接管。
- 完成三款参考项目（HypoMux / Plexo / net-merge）的技术调研报告。
- 输出 `Doc/HyPerNet开发方案.md`，包含架构、模块划分、优先级、验证指标与风险对策。
- 初始化本地 Git 仓库，排除 `SourceCode/` 第三方参考源码。
- 待确认项：技术栈采用 Rust + Tauri 2 还是 Go + Wails v3。
