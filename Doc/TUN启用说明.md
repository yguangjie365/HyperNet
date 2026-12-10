# TUN 全局分流启用说明（v4.41）

## 背景

Steam / WeGame 等程序自带网络栈，**不读 WinINET 系统代理**，所以仅开启系统代理无法加速它们。要让这类程序的连接进入 HyPerNet 的出口分流代理，必须启用 TUN 全局分流：tun2socks 创建虚拟网卡，Core 添加 `/1` 路由把 IPv4 流量导向该网卡，tun2socks 再把流量经 SOCKS5 交给内置代理。

## 组件状态（v4.41）

| 能力 | 状态 |
|---|---|
| Core 的 `tunnel.start` / `tunnel.stop`、适配器等待、`/1` 路由、失败回滚、崩溃监控 | 早已实现（`crates/hypernet-core/src/tunnel.rs`） |
| `tun2socks.exe` 二进制 | **本次补齐**：`scripts/fetch-tun2socks.ps1` 拉取固定版本 `v2.7.0`，SHA256 校验通过后放到 Core 同目录 |
| `wintun.dll` 运行库 | **v4.37 补 3**：tun2socks 只是 exe，创建适配器时动态加载 Wintun；缺 DLL 会 fatal。脚本现同时拉取官网签名包 `wintun 0.14.1`，双重校验 zip 与 `amd64/wintun.dll` 后放到 Core 同目录 |
| 提权预检 | **本次补齐**：非管理员调用 `tunnel.start` 直接返回明确错误，不再让用户对着"等待适配器超时"猜原因 |
| 一键启动脚本 | **本次补齐**：`scripts/start-tun.ps1`（自提权 → 检查活动下载 → 启动 Core → 启动 TUN → 打印状态） |

## 使用

```powershell
# 1) 拉取 tun2socks（只需一次；脚本会校验哈希）
powershell -ExecutionPolicy Bypass -File scripts/fetch-tun2socks.ps1 -Dest "<Core 所在目录>"
# 会同时部署 tun2socks.exe 与 wintun.dll；重跑时加 -Force

# 2) 以管理员启动 TUN（会弹 UAC，请确认）
powershell -ExecutionPolicy Bypass -File scripts/start-tun.ps1 -Core "<Core 可执行文件路径>"

# 3) 确认状态
<Core 目录>\hypernet-core.exe --tunnel-status
<Core 目录>\hypernet-core.exe --app-stats    # Steam 的 proxied 应变为 >0
```

停止（Core 会**先回滚路由、再杀 tun2socks**，顺序不可反）：

```powershell
<Core 目录>\hypernet-core.exe --tunnel-stop
```

## 权限与 UI 的取舍

TUN 需要管理员权限，但 N-03 收紧后：console 模式的 Core 若以管理员运行，非管理员 UI 只能通过只读探测（status / tunnel.status / download.list / app.stats），**不能下发变更**（代理开关、TUN 开关等）。因此：

- 用脚本启动 TUN 后，UI 仍可正常显示真实统计（应用加速页的 `proxied` 会变成 >0）；
- 若需要从 UI 操作开关，请也以管理员身份启动 UI，或改用服务安装（`--install` + `--install-policy`），后者通过安装者 SID 与策略白名单授权 UI；
- 非管理员直接执行 `--tunnel-start` 会得到明确提示：`TUN 全局分流需要管理员权限…`。

### 常见误区：只把界面以管理员启动，开关仍打不开

**TUN 由 Core 进程创建，不由 UI 创建。** 界面提权不会改变一个已经在后台运行的非管理员 Core 的权限，因此仍会返回 `unauthorized`。请按下列顺序操作：

1. 退出正在运行的 HyPerNet 界面与 Core；
2. 以管理员 PowerShell 执行 `scripts/start-tun.ps1 -Core "<hypernet-core.exe 路径>"`，脚本会自行检查活动下载、启动提权的 Core 并打开 TUN；
3. 若要从界面操作开关，界面也需以管理员启动；否则界面只能读取状态与统计（`tunnel.status` / `app.stats` / `download.list`）。

PowerShell 5.1 下曾因 Core CLI 把诊断日志写到 stderr，被 `$ErrorActionPreference = "Stop"` 当作 `NativeCommandError` 中断（报错指向 `start-tun.ps1:59`）。脚本已统一处理 native stderr，保留输出与退出码，不再误抛异常。

另一次实机现象是「Core 已启动、但 TUN 没开始」：等待管道就绪的循环原本匹配中文 `全部检查通过`，而 PowerShell 5.1 默认用 OEM 代码页解码 Rust CLI 的 UTF-8 输出，中文变成乱码导致判据永远不命中。脚本现在强制 UTF-8 输出编码，并改用 ASCII 的 `"pong":true` 作为就绪判据。

## 安全约束

- tun2socks 只接受固定版本 + 固定 SHA256；v4.41 起**已存在的 exe 也逐字节复核**（`076B3C3D…`），哈希不匹配会自动重新拉取，部署到 Core 目录后再次校验，防止提权 Core 执行被替换的二进制；
- Wintun 只接受官网签名包 `0.14.1`（zip SHA256 `07c256…`）及其 `amd64/wintun.dll`（SHA256 `e5da84…`）双重校验，哈希不匹配即失败；
- 二进制不入库（`.gitignore` 排除 `third_party/tun2socks/*.exe` 与 `*.dll`），避免供应链产物进版本库；
- 启动脚本会先检查是否有 `running` 的下载任务，有则拒绝重启 Core，避免打断下载；v4.41 起服务模式下通过 SCM（`--svc-stop`）停止 Core，避免强杀触发 5s 自动重启形成双 Core；
- 健康检查目标默认同时覆盖 443 与 53，可用 `HYPERNET_PROBE_TARGETS=ip:port,ip:port` 覆盖；「探测目标不可达」只告警，不再误判为代理损坏而拒绝启动或滚回 TUN；
- `tun_name` 仍受既有校验：字符白名单、拒绝与现有物理网卡同名、枚举失败时 fail-closed。
