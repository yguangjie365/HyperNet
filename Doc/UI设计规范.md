# HyPerNet UI 设计规范 v1.0

- 版本：v1.0
- 日期：2026-12-09
- 设计蓝本：`SourceCode/plexo`（Plexo v2 设计系统）
- 适用：HyPerNet 桌面端（Tauri 2 / WebView2，Windows 10/11）
- 状态：**待用户确认效果图后定稿**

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

1. **石墨底，不发蓝**。背景是中性偏暖的深灰（`#1b1e20`），不是纯黑也不是深蓝。整个界面像一块仪表板，而非网页。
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

### 2.4 浅色主题（跟随系统）

关键差异：`--bg` `#ffffff`、`--bg-secondary` `#fafafa`、`--text` `#1d1d1f`、`--border` `#e0e0e2`；链路色改为浅底版本（teal `#1f8a70` / amber `#d97706` / steel `#4f64a5`），淡底改为 `#e6f6f2` / `#fef3c7` / `#edf0f8`。

> **Hero 区在浅色主题下仍保持深色面板**（`hero-bg` 浅色版为 `#fbfbfc→#f4f5f7` 的浅灰渐变，不做深色）。这是 Plexo 的刻意设计：顶部速度区是"仪表"，随主题切换但保持自身对比度。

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
│ 4 项    │                                                 │
│        │                                                 │
├────────┴─────────────────────────────────────────────────┤
│ 状态栏 32px：服务 Core 运行中 · 入口 系统代理:7890 · 阈值 100MB│
└──────────────────────────────────────────────────────────┘
```

- 窗口最小尺寸：**960 × 640**；默认 **1180 × 760**。
- 侧栏：200px 固定，导航项 34px 高，选中态用 `--bg-tertiary` + 左侧 2px accent 竖条。
- 状态栏常驻，展示全局健康度（服务、入口、阈值）——这是"可操作、可显示状态"需求的落点。

### 7.2 四个页面

**P1 总览（Overview）**
- Hero：聚合速率 + 链路合并示意图（两条虚线汇入节点）+ 吞吐曲线。
- 中部：活跃任务列表（下载接管 + 应用加速混合，各带类型徽章）。
- 右侧/下部：链路卡片两枚（A/B），显示速率、ping、分配权重。

**P2 下载接管（Downloads）**
- 选中任务详情：文件名 + 大小 + 进度 + 剩余时间。
- 分块进度网格（标志性）。
- 各链路贡献横向条（按字节比例染色）。
- Stream 表格（链路 / 进度 / 占比 / 速率 / 已下载）。
- 底部操作：暂停 / 取消 / 在文件夹中显示。

**P3 应用加速（Apps）**
- Steam / WeGame 卡片：进程是否运行、连接数、实时速率、命中规则数、代理端口。
- **明确标注"连接级加速，不接管文件下载"**。
- 应用规则列表（进程名 → 加速开关 → 出口策略）。
- 浏览器扩展状态卡片（Edge / Chrome / Native Messaging 通道）。

**P4 设置（Settings）**
- 链路管理（启用/禁用、权重、颜色）。
- 下载阈值（100MB 滑块 + 说明）。
- 入口模式（系统代理 E1 / TUN E2 / WFP E3），带推荐标记与风险提示。
- 服务与权限、开机启动、主题。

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
:root {
  /* 深色（默认） */
  --bg: #1b1e20;
  --bg-secondary: #202325;
  --bg-tertiary: #202325;
  --input-bg: #242729;
  --track-bg: #262a2d;

  --text: #eae7e2;
  --text-secondary: #a9adb2;
  --text-tertiary: #8d9196;

  --border: #2b2f33;
  --border-subtle: #23262a;
  --border-strong: #33383c;

  --hero-bg: linear-gradient(180deg, #202325 0%, #1b1e20 100%);
  --hero-border: #2b2f33;

  --color-link-a: #4ea89a;  --color-link-a-bg: #22312e;
  --color-link-a-border: #3a5450; --color-link-a-text: #7fc9bb;
  --color-link-b: #d8a44c;  --color-link-b-bg: #33291a;
  --color-link-b-border: #54421f; --color-link-b-text: #e8bb6d;
  --color-link-c: #7e93bd;  --color-link-c-bg: #232a38;
  --color-link-c-border: #3a4660; --color-link-c-text: #a7b8db;
  --color-neutral: #8d9196; --color-neutral-bg: #26292c;
  --color-neutral-border: #3a3f44; --color-neutral-text: #a9adb2;

  --color-accent: #d8a44c;
  --color-accent-onsolid: #1b1408;
  --color-success: #4ea89a;
  --color-danger: #eda3a3;
  --color-danger-bg: #2c1c1c;
  --color-danger-border: #4a2a2a;
  --node-accent: #f7f4ef;

  --radius: 8px;
  --radius-sm: 4.8px;
  --radius-md: 6.4px;
  --radius-lg: 8px;
  --radius-xl: 11.2px;

  --font-sans: 'Manrope', -apple-system, 'Segoe UI Variable', 'Segoe UI', sans-serif;
  --font-mono: 'Roboto Mono', 'Cascadia Mono', Consolas, ui-monospace, monospace;

  --shadow-popover: 0 8px 24px rgba(0,0,0,.45), 0 2px 6px rgba(0,0,0,.3);
}
```

---

## 11. 待确认事项

1. 是否接受 **Windows 右侧窗口按钮**（而非 Plexo 的左侧交通灯）？
2. 侧栏 4 项导航（总览 / 下载接管 / 应用加速 / 设置）是否够用，是否需要"链路详情"独立页？
3. 主色是否锁定琥珀 `#d8a44c`？还是希望 HyPerNet 有自己的品牌色（如青绿为主、琥珀为副）？
4. 下载阈值 100MB 是否要在总览页常驻显示？

---

*本规范与 `Design/ui-preview.html` 效果图配套；效果图确认后冻结 token，进入 P0-1 前端实现。*
