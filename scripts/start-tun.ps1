# 以管理员权限启动 Core，并开启 TUN 全局分流（Steam / WeGame 等自带网络栈的程序
# 只有走 TUN 才会被代理分流）。
#
# 脚本会自行请求 UAC 提权；如果 Core 已在运行会先停止它（停止前会检查活动下载）。
# 停止 TUN：C:\...\hypernet-core.exe --tunnel-stop（Core 会先回滚路由再杀 tun2socks）。
#
# 用法：
#   powershell -ExecutionPolicy Bypass -File scripts/start-tun.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/start-tun.ps1 -Core "C:\path\hypernet-core.exe"
#
# 注意：console 模式 Core 提权后，普通权限的 UI 只能读、不能下发变更（N-03）。
# 要么也以管理员身份启动 UI，要么改用服务安装（--install + --install-policy），
# 后者通过安装者 SID 与策略白名单授权 UI。

param([string]$Core = "")

$ErrorActionPreference = "Stop"

# PowerShell 5.1 默认用 OEM 代码页解码 native stdout，会把 Rust CLI 的 UTF-8
# 中文变成乱码（"全部检查通过" → "鍏ㄩ儴..."）。统一强制 UTF-8，保证提示可读。
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

# PowerShell 5.1 会把 native 命令写到 stderr 的内容包装成 ErrorRecord；
# 在 $ErrorActionPreference='Stop' 下，即使做了 2>&1 也会抛 NativeCommandError。
# Core CLI 的诊断日志走 stderr，因此统一在这里临时降级并转成纯文本，
# 既不误判失败，也不会把 stderr 吞掉。
function Invoke-CoreText {
    param([Parameter(Mandatory = $true)][string[]]$CoreArgs)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Core @CoreArgs 2>&1 | ForEach-Object { [string]$_ } | Out-String
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Invoke-Core {
    param([Parameter(Mandatory = $true)][string[]]$CoreArgs)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Core @CoreArgs
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Test-Admin {
    $principal = New-Object Security.Principal.WindowsPrincipal(
        [Security.Principal.WindowsIdentity]::GetCurrent())
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# 1) 自提权：UAC 弹窗由用户确认，脚本在新进程里继续。
# 用 -EncodedCommand 传参，避免 -File 的引号嵌套把含空格的路径拆开；
# 也不要写 $args（PowerShell 自动变量，覆盖后子进程的实参会丢）。
if (-not (Test-Admin)) {
    $cmd = "& '" + $PSCommandPath.Replace("'", "''") + "'"
    if ($Core -ne "") {
        # 提权后的子进程工作目录可能是 System32，先把相对路径固定为绝对路径。
        try { $Core = (Resolve-Path -LiteralPath $Core).Path } catch { }
        $cmd += " -Core '" + $Core.Replace("'", "''") + "'"
    }
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($cmd))
    Write-Host "请求管理员权限以创建 TUN 适配器与系统路由..."
    $elevated = Start-Process -FilePath "powershell.exe" `
        -ArgumentList @("-NoProfile", "-EncodedCommand", $encoded) -Verb RunAs -PassThru -Wait
    exit $elevated.ExitCode
}

# 2) 定位 Core 与 tun2socks。
if ($Core -eq "") {
    $repo = Split-Path -Parent $PSScriptRoot
    $Core = Join-Path $repo "target/release/hypernet-core.exe"
}
if (-not (Test-Path $Core)) {
    throw "找不到 hypernet-core.exe: $Core（用 -Core 指定，或先 cargo build --release）"
}
$coreDir = Split-Path -Parent $Core
$tun = Join-Path $coreDir "tun2socks.exe"
if (-not (Test-Path $tun)) {
    throw "找不到 $tun，请先运行 scripts/fetch-tun2socks.ps1 -Dest `"$coreDir`""
}
Write-Host "Core  = $Core"
Write-Host "TUN   = $tun"

# 3) 停止已有 Core（先查询活动任务，避免打断下载）。
# T-03：服务模式下必须走 SCM 停止。直接 Stop-Process 会被服务失败恢复策略
# （5s/10s/30s 重启）拉起第二个 Core，形成双 Core 与管道状态分裂。
$existing = Get-Process -Name "hypernet-core" -ErrorAction SilentlyContinue
if ($existing) {
    $tasks = Invoke-CoreText @('--download-list')
    $running = ([regex]::Matches($tasks, '"state":\s*"running"')).Count
    if ($running -gt 0) {
        throw "有 $running 个下载任务正在运行，请先等待完成或取消后再启动 TUN。"
    }

    $svc = Get-Service -Name "HyperNetCore" -ErrorAction SilentlyContinue
    if ($svc -and $svc.Status -ne [System.ServiceProcess.ServiceControllerStatus]::Stopped) {
        Write-Host "服务模式：通过 SCM 停止 HyperNetCore（避免自动重启）"
        Invoke-Core @('--svc-stop')
        if ($LASTEXITCODE -ne 0) { throw "--svc-stop 失败（exit=$LASTEXITCODE）" }
        $deadline = (Get-Date).AddSeconds(15)
        while ((Get-Date) -lt $deadline) {
            $svc.Refresh()
            if ($svc.Status -eq [System.ServiceProcess.ServiceControllerStatus]::Stopped) { break }
            Start-Sleep -Milliseconds 500
        }
        if ($svc.Status -ne [System.ServiceProcess.ServiceControllerStatus]::Stopped) {
            throw "HyperNetCore 服务未能在 15s 内停止，请检查 SCM 状态"
        }
    }

    # 服务停止后若仍有遗留 console 实例，再按进程清理；这一步不会触发 SCM 重启。
    $leftover = Get-Process -Name "hypernet-core" -ErrorAction SilentlyContinue
    if ($leftover) {
        Write-Host "停止遗留 Core 进程（PID $($leftover.Id -join ',')）"
        Stop-Process -Name "hypernet-core" -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Seconds 1
}

# 4) 以管理员身份启动 Core 控制台实例。
$proc = Start-Process -FilePath $Core -ArgumentList "--console" -PassThru
Write-Host "Core 已启动 PID=$($proc.Id)，等待管道就绪..."
for ($i = 0; $i -lt 20; $i++) {
    $out = Invoke-CoreText @('--ping')
    # 用 ASCII 的 ping 结果做判据，不依赖中文文案（即使编码设置失效也不会误判）。
    if ($out -match '"pong"\s*:\s*true') { break }
    Start-Sleep -Milliseconds 500
}
if ($out -notmatch '"pong"\s*:\s*true') {
    throw "Core 管道未就绪：$out"
}

# 5) 启动 TUN（Core 会先确保内置代理，再创建适配器并配置 /1 路由）。
Write-Host "启动 TUN 全局分流..."
Invoke-Core @('--tunnel-start')
if ($LASTEXITCODE -ne 0) { throw "tunnel-start 失败（exit=$LASTEXITCODE）" }

Write-Host "`n状态："
Invoke-Core @('--tunnel-status')
Write-Host "`n完成。Steam / WeGame 的新连接现在应经代理分流；可在 UI「应用加速」页确认 proxied > 0。"
Write-Host "停止：& `"$Core`" --tunnel-stop"
