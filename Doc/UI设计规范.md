# HyPerNet UI 设计规范 v1.1

- 版本：v1.1（用户确认四项决策，补齐浅色模式与链路详情页）
- 日期：2026-12-09
- 设计蓝本：`SourceCode/plexo`（Plexo v2 设计系统）
- 适用：HyPerNet 桌面端（Tauri 2 / WebView2，Windows 10/11）
- 状态：**设计方向已确认，token 冻结，可进入 P0-1 前端实现**

---

## 0. 设计源与提取方法

本规范不是"参考风格"，而是从 Plexo 源码中**逐项提取真实值**后重建的：

| 来源 | 提取内容 |
|---|---|
| `src/renderer/src/assets/main.css` | 全部色彩 token（明/暗双套）、字体声明、圆角、动画关键帧 |
| `components.json` | 组件体系（shadcn/Base UI，base-nova）、图标库（lucide） |
| `src/renderer/src/theme.ts` | 网卡分类调色板、色板枚举、`color-mix` 派生态、标题栏高度 |
| `components/*.tsx`、`screens/*.tsx` | 字号/字距/字重实际用量统计、栅格列宽、分块进度尺寸 |
| `docs/screenshots/*.png` | 三张成品截图的布局节奏与视觉权重 |

**核心结论**：Plexo 的设计语言可归纳为 **"石墨仪表盘 + 工程等宽数字 + 双色链路"**——深色石墨底、等宽字体承载所有数字、两条主色（青绿/琥珀）代表两条物理链路、极小号大写字母间距标签做分区。这套语言恰好与 HyPerNet「多网卡聚合」的产品语义高度同构，因此**整体继承，仅做 Windows 化适配**。

---

## 1. 设计基因（六条不可妥协的原则）

1. **石墨底，不发蓝；浅色是纯白，不是米黄**。深色背景用中性偏暖的深灰（`#1b1e20`），不是纯黑也不是深蓝；浅色背景用纯白 `#ffffff`、卡片 `#fafafa`。两套主题共用同一组语义 token，只有值不同——**任何时候都不允许在组件里写死颜色**。
2. **数字用等宽，标签用大写**。任何会跳动的数字（速率、字节、百分比、耗时）必须 `Roboto Mono` + `tabular-nums`，防止宽度抖动。分区标题必须大写 + 字距 `0.12em` + 9~11px + 次级灰。
3. **双色即链路**。青绿（teal）与琥珀（amber）不是装饰色，是**链路身份色**。一张网卡从头到尾只有一种颜色，贯穿图例、图表、进度块、表格行。
4. **靠边框分区，不靠阴影**。卡片用 `1px` 细边框 + 极淡底色区分层级；阴影只用于浮层（popover/dialog）。
5. **留白大于装饰**。区块内边距 `18~20px`，行高宽松，不用分割线堆砌。信息密度靠字号层级控制，不靠加框。
6. **方块即进度**。下载进度用**等大方块**表达 chunk（12×13px，gap 3px），不用连续进度条——方块能同时表达"总量、已完成、归属哪条链路"。

---

## 2. 色彩系统

### 2.1 基础语义层（深色，默认主题）

| Token | 值 | 用途 |
|---|---|---|
| `--bg` | `#1b1e20` | 窗口底色（石墨） |
| `--bg-secondary` | `#202325` | 卡片 / Hero 面板 |
| `--bg-tertiary` | `#202325` | 次级面板 |
| `--input-bg` | `#242729` | 输入框、分段控件槽 |
| `--track-bg` | `#262a2d` | 进度轨道、未完成方块 |
| `--text` | `#eae7e2` | 主文字（暖白） |
| `--text-secondary` | `#a9adb2` | 次级文字 |
| `--text-tertiary` | `#8d9196` | 三级文字 / 大写标签 |
| `--border` | `#2b2f33` | 常规边框 |
| `--border-subtle` | `#23262a` | 极淡分隔线（表格行） |
| `--border-strong` | `#33383c` | 强调边框（hover/选中） |
| `--hero-bg` | `linear-gradient(180deg,#202325,#1b1e20)` | 顶部分区渐变 |
| `--hero-border` | `#2b2f33` | 顶部分区下边框 |

### 2.2 链路身份色（核心）

| 链路类型 | solid | bg（淡底） | border | text（淡底上文字） |
|---|---|---|---|---|
| **链路 A / Wi-Fi**（teal） | `#4ea89a` | `#22312e` | `#3a5450` | `#7fc9bb` |
| **链路 B / USB 热点**（amber） | `#d8a44c` | `#33291a` | `#54421f` | `#e8bb6d` |
| **链路 C / 以太网**（steel） | `#7e93bd` | `#232a38` | `#3a4660` | `#a7b8db` |
| 中性 / 未归属 | `#8d9196` | `#26292c` | `#3a3f44` | `#a9adb2` |

> **未归属流量必须用中性灰**，不得借用 accent 色。原因：品牌琥珀与链路 B 同色，若把"未知归属"画成 accent，会被误读为"链路 B 下载的"。

### 2.3 功能色

| Token | 值 | 用途 |
|---|---|---|
| `--color-accent` | `#d8a44c` | 主操作按钮、选中态、焦点环 |
| `--color-accent-onsolid` | `#1b1408` | 琥珀实底上的文字 |
| `--color-success` | `#4ea89a` | 运行中、已连接 |
| `--color-danger` | `#eda3a3` | 错误文字 |
| `--color-danger-bg` | `#2c1c1c` | 危险按钮底 |
| `--color-danger-border` | `#4a2a2a` | 危险按钮边框 |
| `--node-accent` | `#f7f4ef` | 图表总速率描边（近白，取自品牌节点色） |

### 2.4 浅色主题（完整 token，值取自 Plexo 明色版）

| Token | 值 | 用途 |
|---|---|---|
| `--bg` | `#ffffff` | 窗口底色 |
| `--bg-secondary` | `#fafafa` | 卡片 / 面板 |
| `--bg-tertiary` | `#f0f0f0` | 次级面板 |
| `--input-bg` | `#ffffff` | 输入框、分段槽 |
| `--track-bg` | `#e4e4e6` | 进度轨道、未完成方块 |
| `--text` | `#1d1d1f` | 主文字 |
| `--text-secondary` | `#6e6e73` | 次级文字 |
| `--text-tertiary` | `#737377` | 三级文字 / 大写标签 |
| `--border` | `#e0e0e2` | 常规边框 |
| `--border-subtle` | `#ececee` | 极淡分隔线 |
| `--border-strong` | `#b9b9bb` | 强调边框 |
| `--hero-bg` | `linear-gradient(180deg,#fbfbfc,#f4f5f7)` | 顶部分区 |
| `--hero-border` | `#e2e4e8` | 顶部分区下边框 |

链路色（浅色版为深饱和色 + 浅淡底，与深色版**同色系不同明度**）：

| 链路 | solid | bg | border | text |
|---|---|---|---|---|
| A / Wi-Fi（teal） | `#1f8a70` | `#e6f6f2` | `#b8e6dc` | `#0e6b54` |
| B / 热点（amber） | `#d97706` | `#fef3c7` | `#fde68a` | `#92400e` |
| C / 以太网（steel） | `#4f64a5` | `#edf0f8` | `#cbd3ed` | `#374984` |
| 中性 | `#6b7280` | `#f3f4f6` | `#e5e7eb` | `#4b5563` |

功能色：`--color-accent` `#d97706`（实底上用白字）、`--color-success` `#1f8a70`、`--color-danger` `#dc2626`（底 `#fef2f2` / 边 `#fecaca`）、`--node-accent` `#5f6e78`（图表总速率描边，浅色下是深灰蓝而非白）。

> **更正（v1.1）**：Hero 区**跟随主题变浅**，不是"始终深色面板"。Plexo 明色版的 `--hero-bg` 是 `#fbfbfc→#f4f5f7` 浅灰渐变，与白色页面靠 `hero-border` `#e2e4e8` 区分。此前 v1.0 描述有误。
>
> **浅色下的图表参考线不能再用 `--border`**：`#ececee` 在白底上几乎不可见。Plexo 源码的解法是用 `currentColor` + `stroke-opacity: 0.12`（即低透明度文字色），两套主题都成立。

### 2.5 主题切换机制

Plexo 依赖 Electron 的 `nativeTheme.themeSource` + CSS `prefers-color-scheme`。HyPerNet 采用更灵活的实现：

```css
:root { /* 深色为默认值 */ }
:root[data-theme="light"] { /* 浅色覆盖 */ }
```

- 三态：**浅色 / 深色 / 跟随系统**（设置页分段控件）。
- 快捷切换：标题栏右侧 26×26 图标按钮（深色显示月亮、浅色显示太阳，与 Plexo `ThemeToggle` 一致）。
- "跟随系统"时监听 `prefers-color-scheme` 变更并同步 `data-theme`。
- 切换带 `background .18s ease` 过渡；`prefers-reduced-motion` 下取消。
- 选择持久化到配置，重启保持。

---

## 3. 字体与排版

### 3.1 字体族

```css
--font-sans: 'Manrope', -apple-system, 'Segoe UI Variable', 'Segoe UI', sans-serif;
--font-mono: 'Roboto Mono', 'Cascadia Mono', Consolas, ui-monospace, monospace;
```

- **Sans（Manrope）**：界面文案、按钮、正文、标题。
- **Mono（Roboto Mono）**：所有数字、单位、网卡标识、技术标签（IP、IfIndex、端口）、大写分区标题。

> Windows 适配：`-apple-system` 之后补 `Segoe UI Variable` / `Segoe UI`；mono 回退 `Cascadia Mono`（Win11 自带）。字体文件随安装包内置，不依赖网络。

### 3.2 字阶表（实测统计，非臆造）

| 名称 | 字号 | 字重 | 字距 | 行高 | 字体 | 用途 |
|---|---|---|---|---|---|---|
| **Hero 主数字** | 38px | 600 | -0.03em | 0.88 | mono | 总速率（唯一最大元素） |
| **次级数字** | 26px | 600 | -0.02em | 0.90 | mono | 完成态平均速率、卡片主值 |
| 大标题 | 18px | 600 | -0.01em | 1.2 | sans | 页面/任务标题 |
| 中标题 | 16px | 600 | -0.01em | 1.3 | sans | 卡片标题、文件名 |
| 小标题 | 14px | 600 | 0 | 1.35 | sans | 分组标题 |
| 正文 | 12.5px | 400/500 | 0 | 1.5 | sans | 主要描述文字 |
| 正文小 | 12px | 400 | 0 | 1.45 | sans | 表格内容 |
| 辅助文字 | 11px | 400/500 | 0 | 1.4 | sans | 说明、时间戳 |
| **大写分区标签** | 10px | 500 | **0.16em** | 1.2 | mono | `THROUGHPUT · LAST 3S`、`CONNECTED NETWORKS` |
| 微型标签 | 9px | 500 | 0.14em | 1.2 | mono | 图例、极小注记 |
| 超微标签 | 8.5px | 500 | 0.12em | 1.1 | mono | 方块悬浮提示 |

**规则**：
- 大写标签**一律** `text-transform: uppercase` + `letter-spacing` ≥ `0.12em` + `color: var(--text-tertiary)`。
- 数字**一律** `font-variant-numeric: tabular-nums`。
- 单位与数值分离：数值 38px，单位 11~13px `text-secondary`，基线对齐（`align-items: baseline`），间距 6~7px。

### 3.3 数字排版范式（必须严格遵守）

```
┌ 38px mono 600 ─┐ ┌ 13px mono 500 ┐
│      27.9      │ │   MB/s        │   ← baseline 对齐，gap 7px
└────────────────┘ └───────────────┘
   AVERAGE 31.4 MB/s · PEAK 39.4 MB/s   ← 11px mono，tertiary
```

### 3.4 Windows 字体渲染

- WebView2 默认已有较好渲染，但深色底细字易发虚。统一 `-webkit-font-smoothing: antialiased`。
- 禁用连字：`font-variant-ligatures: none`（mono 数字避免 `fi` 等连字干扰）。

---

## 4. 空间、形态与层级

### 4.1 圆角（`--radius: 8px` 派生）

| Token | 值 | 用途 |
|---|---|---|
| `radius-sm` | 4.8px | 小徽章、方块 |
| `radius-md` | 6.4px | 输入框、小按钮 |
| `radius-lg` | **8px** | 卡片、主按钮、分段控件（基准） |
| `radius-xl` | 11.2px | Hero 面板、大卡片 |
| `radius-full` | 9999px | 胶囊徽章、状态点 |

### 4.2 间距节奏（4px 基准）

| 场景 | 值 |
|---|---|
| 窗口内边距（横向） | 20px |
| Hero 区纵向内边距 | 18px |
| 卡片内边距 | 16~20px |
| 卡片间距 | 12px |
| 表格行高 | 44px（紧凑）/ 52px（常规） |
| 表头行高 | 32px |
| 图标与文字间距 | 6~8px |
| 分段控件内项间距 | 4px |

### 4.3 边框与分隔

- 卡片/输入框：`1px solid var(--border)`。
- 表格行分隔：`1px solid var(--border-subtle)`，仅行间，不画外框。
- 选中/悬停：边框升为 `--border-strong`，不改变尺寸（用 `box-shadow: inset 0 0 0 1px` 避免布局跳动）。
- **不使用**重阴影做卡片层级。

### 4.4 阴影（仅浮层）

```css
--shadow-popover: 0 8px 24px rgba(0,0,0,0.45), 0 2px 6px rgba(0,0,0,0.3);
--shadow-dialog:  0 24px 64px rgba(0,0,0,0.55);
```

---

## 5. 组件规范

### 5.1 按钮

| 变体 | 背景 | 文字 | 边框 | 高度 | 内边距 |
|---|---|---|---|---|---|
| **Primary**（主操作） | `--color-accent` `#d8a44c` | `#1b1408` | 无 | 34px | 0 16px |
| **Secondary**（次要） | `transparent` | `--text` | `1px --border-strong` | 34px | 0 14px |
| **Ghost**（弱操作） | `transparent` | `--text-secondary` | 无 | 30px | 0 10px |
| **Danger**（危险） | `--color-danger-bg` | `--color-danger` | `1px --color-danger-border` | 34px | 0 14px |

- 圆角 `radius-lg`（8px），字号 12.5px / 500，字体 sans。
- hover：Primary 提亮 6%；Secondary/Ghost 底色 `--bg-tertiary`。
- **光标保持箭头**（桌面应用语义，不用 pointer），这是 Plexo 的明确规则，HyPerNet 沿用。

### 5.2 状态胶囊（Badge / Pill）

```
● 2 条链路已聚合
```
- 高 24px，圆角 full，`1px` 边框，底色为对应链路/状态的 `-bg`，文字为 `-text`。
- 左侧 6px 圆点用 `-solid` 色，`gap 6px`，字号 10px mono + 0.08em 字距 + uppercase。
- 运行中状态：圆点带 `plexo-glow` 呼吸动画（opacity 0.45→1，2s 循环），`prefers-reduced-motion` 下静止。

### 5.3 链路卡片（Network Card）

选中态是 Plexo 最有辨识度的组件：

```
┌─────────────────────────────────────┐
│ ☑ 链路 A  Wi-Fi          [ WIFI ]   │  ← 复选框实底 teal + 大写类型徽章
│   WLAN · 192.168.1.2                │  ← 11px mono tertiary
│   PING                              │  ← 8.5px 大写标签
│   12 ms                       ●     │  ← 18px mono + 右下状态点
└─────────────────────────────────────┘
```

- 选中：`background: var(--color-wifi-bg)`、`border: 1px var(--color-wifi-border)`。
- 未选中：`background: var(--bg-secondary)`、`border: 1px var(--border)`，整体 `opacity: 0.72`。
- 复选框：14px 方块，选中为链路实底 + 深色勾。
- 类型徽章（`WIFI`/`ETH`/`USB`/`NET`）：右对齐，9px mono，`1px` 同色系边框，透明底。
- 卡片 padding 16px，圆角 10px。

### 5.4 表格（Stream 表）

| 列 | 宽度 | 对齐 | 内容 |
|---|---|---|---|
| 状态点 + 链路名 | 30px + minmax(190px,max-content) | 左 | 圆点 + 名称 + 编辑图标 + stream 数胶囊 |
| 进度 | `1fr` | 左 | 连续进度条（细，4px 高） |
| 占比 | 48px | 右 | 47%（mono，tabular） |
| 速率 | minmax(104px,max-content) | 右 | 12.6 MB/s（mono） |
| 已下载 | 160px | 右 | 29.8 MB（mono） |

- 表头：9~10px mono uppercase + 0.16em 字距 + tertiary 色，行高 32px。
- 行：44px 高，行间 `--border-subtle` 分隔线，无外框。
- 数值列全部右对齐 + tabular-nums。

### 5.5 分块进度网格（Block Grid）——产品标志性组件

- 单元格 **12×13px**，`gap 3px`，圆角 2px。
- 每格 = 一个 chunk（本项目 8MB 单元），颜色 = **交付该 chunk 字节最多的链路色**。
- 状态：未开始 = `--track-bg`；下载中 = 链路色 30% 填充 + 边框；已完成 = 链路实色。
- 超过 4 行后网格内部滚动，**不缩小方块**（方块尺寸恒定才代表恒定含义）。
- hover：`outline: 1.5px solid --text; outline-offset: 1px`，浮层显示 `Chunk #7 · 链路 A · 8 MB`。

### 5.6 图表（吞吐曲线）

- 双色面积叠加：底层链路 A（teal，`opacity .55`），上层累计（amber，`opacity .45`）。
- 顶部总速率描边：`1.5px var(--node-accent)`（近白）。
- 无坐标轴刻度线堆砌，仅 2~3 条极淡水平参考线（`--border-subtle`）。
- 右上角标注 `THROUGHPUT · LAST 3S`（大写微标签）。
- 高度 120~160px，随窗口拉伸。

### 5.7 输入框

- 高 34px，圆角 8px，底 `--input-bg`，边框 `1px --border`。
- placeholder 为 10px mono uppercase + 0.12em 字距 + tertiary（不是普通灰字）。
- 聚焦：边框 `--color-accent` + `box-shadow: 0 0 0 3px` 同色 15% 透明。
- 内嵌操作（如 `粘贴 ⌘V`）右对齐，9px mono + tertiary。

### 5.8 分段控件（Segmented）

- 槽：`--input-bg`，`1px --border`，圆角 8px，padding 3px。
- 项：高 26px，圆角 6px，12px mono。
- 选中项：`--color-accent` 实底 + 深色文字（如 `4×` 并发档位）。
- 未选中：透明，`--text-secondary`。

---

## 6. HyPerNet 品牌适配

### 6.1 命名映射

| Plexo | HyPerNet |
|---|---|
| Plexo | **HyPerNet** |
| Networks Combined | **双链路聚合（N 条链路已聚合）** |
| Download | **下载接管 / 加速任务** |
| Total Speed | **聚合速率** |
| Contribution by network | **各链路贡献** |
| Chunks | **分块（chunk）** |
| Streams | **并发流** |

### 6.2 产品特有的界面元素

HyPerNet 与 Plexo 的场景差异必须在 UI 上体现：

1. **两类加速模式并列**：
   - 「**下载接管**」（浏览器 ≥100MB 大文件）——完整进度/分块/贡献度。
   - 「**应用加速**」（Steam / WeGame）——**只做连接级加速，不显示文件进度**，展示连接数、实时速率、命中规则。
2. **浏览器接管状态**：需显示扩展是否就绪（Edge/Chrome 两个独立状态 + Native Messaging 通道健康）。
3. **服务与权限状态**：Core 服务（SYSTEM）运行状态、TUN/代理入口是否生效、WFP 规则条数。
4. **阈值提示**：明确展示当前生效阈值（100MB），及"低于阈值交由浏览器原生下载"的说明。

### 6.3 Windows 化差异（与 Plexo 的刻意不同）

| 项 | Plexo（macOS） | HyPerNet（Windows） |
|---|---|---|
| 窗口控件 | 左侧红黄绿交通灯 | **右侧最小化/最大化/关闭**，自绘无边框标题栏 |
| 标题栏高度 | 32px（macOS） | **44px**（对齐 Windows 触控命中区） |
| 字体回退 | SF Pro / SF Mono | Segoe UI Variable / Cascadia Mono |
| 快捷键提示 | `⌘V` | `Ctrl+V` |
| 光标 | 箭头（桌面语义） | 箭头（沿用） |
| 主题 | 跟随系统 | 跟随系统 + 手动覆盖（设置页） |

> 标题栏仍保留 Plexo 的**左侧品牌字标 + 右侧状态胶囊**布局节奏，只把窗口按钮移到右侧，不引入传统 Win32 灰条。

### 6.4 图标

- 统一 **lucide**（1.5px stroke，16/18px）。
- 网卡类型用语义图标：Wi-Fi=`Wifi`、以太网=`Cable`、热点=`Smartphone`、聚合=`GitMerge`。
- 状态用圆点而非图标（更高密度、更少噪音）。

---

## 7. 页面布局规范

### 7.1 整体骨架

```
┌──────────────────────────────────────────────────────────┐
│ 标题栏 44px：HyPerNet    [● 已聚合]  [最小化][最大化][×]  │
├────────┬─────────────────────────────────────────────────┤
│        │  Hero 区（渐变面板，18px 内边距）                │
│ 侧栏    │  聚合速率 38px │ 合并示意图 │ 吞吐曲线           │
│ 200px  ├─────────────────────────────────────────────────┤
│        │  内容区（滚动，20px 内边距）                     │
│ 导航    │                                                 │
│ 5 项    │                                                 │
│        │                                                 │
├────────┴─────────────────────────────────────────────────┤
│ 状态栏 32px：服务 Core 运行中 · 入口 系统代理:7890 · 聚合速率│
└──────────────────────────────────────────────────────────┘
```

- 窗口最小尺寸：**960 × 640**；默认 **1180 × 760**。
- 侧栏：200px 固定，导航项 34px 高，选中态用 `--surface-active` + 左侧 2px accent 竖条。
- 状态栏常驻，展示全局健康度（服务运行态、流量入口、聚合速率）——这是"可操作、可显示状态"需求的落点。
- **接管阈值不在状态栏常驻**：只在设置页展示（用户决策：避免主界面信息过载）。

### 7.2 五个页面

**P1 总览（Overview）**
- Hero 三栏：链路合并示意图（两条虚线汇入节点 + 白色箭头 + `COMBINED` 标签）/ 聚合速率 38px / 吞吐曲线（标注 `吞吐 · 最近 3 秒`）。
- 活跃任务列表（下载接管 + 应用加速 + 已暂停混合，各带类型徽章；暂停行整体 `opacity .74`）。
- 链路状态：两枚链路卡片（A/B），显示当前速率、延迟、IfIndex。
- 底部今日统计五栏：今日加速 / 平均速率 / 峰值 / 节省时间 / 已完成任务。

**P2 下载接管（Downloads）**
- 文件头：扩展名方块 + 文件名 + 大小/进度/剩余 + 右侧当前速率。
- 分块进度网格（标志性，铺满一行）。
- 各链路贡献横向条（按字节比例染色）+ 图例。
- 链路表格（链路 / 进度 / 占比 / 速率 / 已下载）。
- 连接明细：Stream #N · Chunk #M · 范围请求 206 · 单流速率。
- 底部操作：保存路径提示 + 暂停 / 取消。

**P3 应用加速（Apps）**
- Steam / WeGame 卡片：连接数、速率、命中规则数（用链路色淡底）。
- **明确标注"连接级加速，不接管文件下载"**（说明块带信息图标）。
- 加速规则表（进程 / 出口策略 / 连接数 / 状态）。
- 浏览器接管通道（Edge / Chrome + Native Messaging 状态）。
- 底部统计条：今日加速流量 / 当前连接 / 平均速率 / 命中规则 / 加速时长。

**P4 链路详情（Links）** —— 独立成页
- 三张链路大卡：名称+类型徽章、当前速率 26px、型号+IfIndex、2×2 指标网格（延迟 / 丢包 / 累计流量 / 权重）、出口绑定方式（`IP_UNICAST_IF` · Network 序）。
- 未连接链路整体 `opacity .6`，速率显示 `—`，并提示"插入网线后自动启用"。
- 两栏：左「实时速率分布」（三条横条 + 百分比）/ 右「出口绑定验证」（L1 本地地址 / L2 路由预期 / L3 远端回显，逐项勾选）。
- 接口明细表：链路 / 接口 / IPv4 / MTU / 状态。

**P5 设置（Settings）**
- 链路管理（启用/禁用开关、权重分段 1×/2×/3×、颜色）。
- **下载接管阈值（100 MB 滑块 + 说明）——阈值唯一展示位置**。
- 下载行为（每服务器并发流、保存位置、完成后打开文件夹）。
- 入口模式（系统代理 E1 / TUN E2 / WFP E3），带推荐标记与风险提示。
- 服务与权限（Core 服务、命名管道、开机自启）。
- 外观（浅色 / 深色 / 系统）。

### 7.3 空状态

- 无任务时：居中显示 `GitMerge` 大图标（48px，`--icon-muted`）+ 一句说明 + 主操作按钮。
- 不使用插画，保持工程感。

---

## 8. 动效

| 名称 | 用途 | 参数 |
|---|---|---|
| `plexo-glow` | 运行中状态点呼吸 | opacity 0.45→1，2s ease-in-out 无限 |
| `plexo-rise-in` | 速率增量提示浮现 | opacity 0→1 + translateY(3px→0)，180ms |
| `plexo-dash` | 链路合并虚线流动 | stroke-dashoffset 0→-56，1.2s linear 无限 |
| `plexo-popover-in` | 浮层出现 | opacity + translateY(-4px) + scale(0.97)，120ms |

**全局约束**：`prefers-reduced-motion: reduce` 时所有动画时长压至 0.01ms、仅播放一次。数字跳变不加过渡（避免"追数字"的廉价感），仅速率增量用 `rise-in`。

---

## 9. 可访问性

- 正文对比度 ≥ **4.5:1**（`--text-secondary` 在 `--bg` 上为 7.6:1，达标；`--text-tertiary` 仅用于大写微标签，9px 时须确保 ≥4.5:1，实测 `#8d9196` on `#1b1e20` = 5.1:1，达标）。
- 焦点环：`outline: 2px solid var(--color-accent); outline-offset: 2px`，不可仅靠颜色变化。
- 状态不能只靠颜色：链路同时有**颜色 + 名称 + 类型徽章**；运行状态同时有**圆点 + 文字**。
- 所有图标按钮必须有 `aria-label`。
- 最小可点击区域 28×28px（桌面），主按钮 34px 高。

---

## 10. 设计 token 汇总（可直接落地为 CSS 变量）

```css
:root {                                  /* 深色（默认） */
  --bg: #1b1e20;
  --bg-secondary: #202325;
  --bg-tertiary: #202325;
  --input-bg: #242729;
  --track-bg: #262a2d;
  --surface-active: #272b2e;

  --text: #eae7e2;
  --text-secondary: #a9adb2;
  --text-tertiary: #8d9196;

  --border: #2b2f33;
  --border-subtle: #23262a;
  --border-strong: #33383c;

  --hero-bg: linear-gradient(180deg, #202325 0%, #1b1e20 100%);
  --hero-border: #2b2f33;

  --link-a: #4ea89a; --link-a-bg: #22312e; --link-a-border: #3a5450; --link-a-text: #7fc9bb;
  --link-b: #d8a44c; --link-b-bg: #33291a; --link-b-border: #54421f; --link-b-text: #e8bb6d;
  --link-c: #7e93bd; --link-c-bg: #232a38; --link-c-border: #3a4660; --link-c-text: #a7b8db;
  --neutral: #8d9196; --neutral-bg: #26292c; --neutral-border: #3a3f44; --neutral-text: #a9adb2;

  --accent: #d8a44c; --accent-onsolid: #1b1408;
  --success: #4ea89a;
  --danger: #eda3a3; --danger-bg: #2c1c1c; --danger-border: #4a2a2a;
  --node-accent: #f7f4ef;

  --inset-bg: rgba(255,255,255,.06);
  --inset-border: rgba(255,255,255,.1);
  --win-border: #0d0f10;
  --win-shadow: 0 30px 70px rgba(20,24,28,.38), 0 6px 18px rgba(20,24,28,.22);

  --radius: 8px;
  --radius-sm: 4.8px;
  --radius-md: 6.4px;
  --radius-lg: 8px;
  --radius-xl: 11.2px;

  --font-sans: 'Manrope', -apple-system, 'Segoe UI Variable', 'Segoe UI', sans-serif;
  --font-mono: 'Roboto Mono', 'Cascadia Mono', Consolas, ui-monospace, monospace;
}

:root[data-theme="light"] {              /* 浅色（完整值见 §2.4） */
  --bg: #ffffff;
  --bg-secondary: #fafafa;
  --bg-tertiary: #f0f0f0;
  --input-bg: #ffffff;
  --track-bg: #e4e4e6;
  --surface-active: #ececee;

  --text: #1d1d1f;
  --text-secondary: #6e6e73;
  --text-tertiary: #737377;

  --border: #e0e0e2;
  --border-subtle: #ececee;
  --border-strong: #b9b9bb;

  --hero-bg: linear-gradient(180deg, #fbfbfc 0%, #f4f5f7 100%);
  --hero-border: #e2e4e8;

  --link-a: #1f8a70; --link-a-bg: #e6f6f2; --link-a-border: #b8e6dc; --link-a-text: #0e6b54;
  --link-b: #d97706; --link-b-bg: #fef3c7; --link-b-border: #fde68a; --link-b-text: #92400e;
  --link-c: #4f64a5; --link-c-bg: #edf0f8; --link-c-border: #cbd3ed; --link-c-text: #374984;
  --neutral: #6b7280; --neutral-bg: #f3f4f6; --neutral-border: #e5e7eb; --neutral-text: #4b5563;

  --accent: #d97706; --accent-onsolid: #ffffff;
  --success: #1f8a70;
  --danger: #dc2626; --danger-bg: #fef2f2; --danger-border: #fecaca;
  --node-accent: #5f6e78;

  --inset-bg: rgba(0,0,0,.035);
  --inset-border: rgba(0,0,0,.07);
  --win-border: #d2d3d6;
  --win-shadow: 0 24px 60px rgba(30,35,40,.16), 0 4px 14px rgba(30,35,40,.08);
}
```

---

## 11. 已确认决策（2026-12-09）

| # | 决策项 | 结论 |
|---|---|---|
| 1 | 窗口控件位置 | **Windows 右侧**（最小化/最大化/关闭），不用 Plexo 的左侧交通灯；保留左侧字标 + 右侧状态胶囊的节奏 |
| 2 | 主题模式 | **深色 + 浅色双模式**，另加"跟随系统"；主色沿用 Plexo 风格（琥珀 accent + 青绿/琥珀双链路色） |
| 3 | 导航结构 | **「链路详情」独立成页**，侧栏共 5 项：总览 / 下载接管 / 应用加速 / 链路详情 / 设置 |
| 4 | 100MB 阈值 | **只在设置页展示**，总览页与状态栏均不常驻 |

---

## 12. 实现注意事项（从效果图自查中固化）

1. **所有颜色必须走 CSS 变量**。效果图初版在 SVG（合并示意图、吞吐曲线）与卡片背景里硬编码了十六进制值，浅色模式下会残留深色块——这是双主题最容易翻车的地方。
2. **SVG 中可直接使用 `fill="var(--link-a)"` / `stroke="var(--text)"`**，内联 SVG 会按 CSS 值解析，无需 JS 换色。
3. **图表参考线用 `currentColor` + `stroke-opacity: .12`**，不要用 `--border`（浅色下不可见）。
4. **分块方块要 `flex:1` 铺满**，不要固定 12px 宽——否则宽容器里出现大片空白，且方块失去"等权"语义。
5. **媒体查询断点要大于窗口宽 + 内边距**（1180 + 32 → 断点 1216），否则正常桌面宽度下会被误缩放。
6. **尽量用标准图标 path**（lucide），手绘 path 在深色细描边下容易糊成一团。

---

*本规范与 `Design/ui-preview.html` 效果图配套。效果图支持 `#p1`~`#p5` 直达页面、`?theme=light|dark` 指定主题。*

---

## 13. v1.2 可读性修订（2026-12-11）

针对 2560×1600 / 150% 缩放下字体偏小偏细、暗色模式对比度偏低的问题，在不改变「石墨仪表盘」设计基因的前提下做系统化提升。

### 13.1 排版 token（替代散落的字号/字重硬编码）

```css
:root {
  --ui-font-scale: 1.12;   /* 高 DPI 下 @media (min-resolution: 1.5dppx) 提升到 1.16 */
  --fw-regular: 500;       /* 原 400 */
  --fw-medium: 600;        /* 原 500 */
  --fw-semibold: 700;      /* 原 600 */
}
```

- 所有 `font-size` 改为 `calc(<原值>px * var(--ui-font-scale))`；小于 11px 的微标签使用 `max(10.5px, calc(...))` 设下限，避免 8~9px 在 150% 缩放下依然发虚。
- 正文 `body` 增加 `font-weight: var(--fw-regular)` 与 `line-height: 1.5`；Dark 模式下浅色字重更实、行距更松。
- Manrope / Roboto Mono 均为 variable font，上述 weight 可解析；Mono 超出 600 的部分由浏览器 clamp。
- 调整后等效字号：正文 12.5→14px（高 DPI 14.5px），微标签 ≥10.5px，Hero 数字 38→42.6px，二级数字 26→29.1px。

### 13.2 暗色 token 提亮（WCAG AA）

| Token | v1.1 | v1.2 | 说明 |
|---|---|---|---|
| `--text` | `#eae7e2` | `#f2efe9` | 主文字更实 |
| `--text-secondary` | `#a9adb2` | `#c6cace` | 次级文字 7.4→10.2:1 |
| `--text-tertiary` | `#8d9196` | `#aab0b5` | 三级文字 5.3→7.7:1；淡底上 4.28→5.67:1 |
| `--bg-secondary` | `#202325` | `#232628` | 卡片面稍抬升 |
| `--track-bg` | `#262a2d` | `#3d4449` | 进度轨道可见（原与卡片仅 1.09:1） |
| `--surface-active` | `#272b2e` | `#343b40` | 选中态可辨 |
| `--border` | `#2b2f33` | `#343b40` / `#626b72` | v1.3 起拆为装饰性容器边框与 `--control-border`（控件），详见 §13.4 |
| `--border-strong` | `#33383c` | `#707980` | 强调边框 1.41→3.78:1 |
| `--icon-muted` | `#33383c` | `#626b72` | 空状态图标 1.41→3.08:1 |
| 链路淡底/文字/边框 | 原值 | 整体抬升 | 三级文字在三种链路淡底上均 ≥6.9:1；链路边框 ≥3.1:1 |

浅色主题配色不变，仅继承新的排版缩放与字重 token。

### 13.3 设计上下文

项目根目录 `.impeccable.md` 记录已确认方向：**精密仪表 / AA 高对比**。后续 UI 改动应沿用该文件的设计原则，避免重新泛化。

### 13.4 v1.3 边框分级与状态语义（2026-12-11）

依据 ui-ux-pro-max 审查报告，补齐实现缺口并统一 token 语义：

1. **边框分级**：`--border` / `--border-card` 只用于装饰性容器（卡片、面板、表格、任务行），深色 `#343b40`、浅色 `#d8d8dc`；`--control-border` 专用于输入框、分段、开关、主题按钮等控件，深色 `#626b72`（3.08:1）、浅色 `#8e8e93`（3.26:1 白底 / 3.02:1 卡片）。避免全部边界同亮度造成「线框化」。
2. **状态语义与链路身份解耦**：`.tag.a/.b/.c` 严格保留给链路 A/B/C；新增 `.tag.ok/.warn/.err/.neutral`，失败一律危险色，琥珀只表达警告。系统代理切换失败、TUN 错误分别使用 `.ds.is-error` / `.notice-err`（危险色 + 图标 + `role="alert"`）。
3. **补齐未实现样式**：Hero `.gain-badge` 移植为琥珀 chip（仅增益 >1.05 显示）；设置页新增 `.inp-sm`（端口输入，28px）与 `.pathline`（只读路径 + 复制/打开文件夹），`.btn.sm` 替代未定义的 `.btn.small`。
4. **浅色修正**：`--accent` 调为 `#b45309`（白字 5.02:1），`--danger` 调为 `#b91c1c`（淡底 5.91:1）；卡片面与背景拉开轻微层次。
5. **圆角统一**：所有卡片类容器统一 `--radius-card: 10px`，不再混用 11.2px。

### 13.5 v1.4 入口状态、空态与可访问性（2026-12-11，v4.49）

完成 ui-ux-pro-max 审查全部剩余项：

1. **入口状态唯一真源**：`lib/entry.ts` 的 `getEntryState(s)` 综合 TUN 数据面、系统代理意图与 Core 运行状态，输出 `{ mode, active, detail, badge, aggregated, linkCount }`。标题栏胶囊、状态栏、侧栏、设置面板头四处只读此函数，不再各自用 `tunnel.running || totalSpeed > 0` / `core.entry` 推断。判断与瞬时速率解耦：系统代理已启用但空闲（速率 0）仍视为运行中。
2. **中文标签排版**：`.lbl`（mono + 0.16em）仅用于拉丁/数字；新增 `.lbl-cn`（sans、0.05em、不转大写）用于所有中文分区标题，避免中文被拉开字距。主题按钮视觉 26px、命中区 44×44。
3. **空态 / 完成态**：统一「图标 + 说明 + 操作」空态（下载/任务/规则表），阈值文案改为「达到当前阈值时」不再写死 MB 数；下载完成态提供「打开文件夹」主操作。
4. **分块网格**：三态图例（未开始/下载中/已完成）+ hover/focus outline + `data-tip` 自定义浮层（Chunk 号/状态/链路）+ `role="img"` 与 `aria-label` 摘要。
5. **首帧与可访问性**：`index.html` 阻塞式主题脚本先于首帧确定 `data-theme` 与 `color-scheme`（与 `app.ts` 逻辑一致）；Tauri 窗口 `background_color` 设为 `#1b1e20` 减少白闪；值文本（IP/路径/管道名/错误）放行 `user-select`；开关 `role="switch"`+`aria-checked`、分段 `aria-pressed`、导航 `aria-current`、各视图隐藏 `h1` + region 语义。
6. **数值边界**：进度 `progressPct()` 完成前封顶 99%（避免 99.6%→100% 与「进行中」矛盾）；剩余时间 `fmtRemain()` 不足 1 分钟显示 `<1m`。

