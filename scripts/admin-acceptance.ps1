#requires -RunAsAdministrator
# HyPerNet 管理员实机验收采集脚本。
# 用途：在管理员终端运行，采集需要提权的 E2 TUN / E1-E2 互斥 / 数据面真实状态，
#       全部写入日志文件，交回给开发方分析。脚本自带短窗安全阀与回滚，避免全机断网。
#
# 运行（在"管理员 PowerShell"中）：
#   powershell -ExecutionPolicy Bypass -File scripts\admin-acceptance.ps1 `
#       -Core "C:\Users\BlueSky\AppData\Local\Temp\hypernet-target\release\hypernet-core.exe"
#
# 可选：-SkipTun  跳过 TUN 短窗验证（只采集静态状态与服务隐患）。
#       -LogPath  指定日志输出路径。

param(
    [string]$Core = "",
    [string]$LogPath = "$env:TEMP\hypernet-admin-acceptance.log",
    [switch]$SkipTun,
    [int]$ProbeCount = 6,
    [int]$FailLimit = 2
)

$ErrorActionPreference = 'Continue'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$script:log = @()
function Log([string]$m) { $line = [string]$m; Write-Host $line; $script:log += $line }
function Section([string]$m) { Log ""; Log "===== $m =====" }

function Invoke-Core {
    param([Parameter(Mandatory = $true)][string[]]$CoreArgs)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        (& $Core @CoreArgs 2>&1 | ForEach-Object { [string]$_ } | Out-String).Trim()
    } finally { $ErrorActionPreference = $prev }
}

function HKCU-Proxy {
    $k = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings' -ErrorAction SilentlyContinue
    if ($k) { "ProxyEnable=$($k.ProxyEnable); ProxyServer=$($k.ProxyServer)" } else { "<unavailable>" }
}

$root = Split-Path -Parent $PSScriptRoot
if (-not $Core) { $Core = Join-Path $root "target\release\hypernet-core.exe" }
if (-not (Test-Path -LiteralPath $Core)) { Log "找不到 hypernet-core.exe: $Core"; exit 2 }

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Log "请以管理员身份运行本脚本（当前非管理员）"; exit 2 }

$coreDir = Split-Path -Parent $Core
$coreT2s = Join-Path $coreDir "tun2socks.exe"
$wintun = Join-Path $coreDir "wintun.dll"

Section "0. 环境快照"
Log "时间: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
Log "用户: $([Security.Principal.WindowsIdentity]::GetCurrent().Name)"
Log "Core : $Core"
Log "tun2socks 存在: $(Test-Path -LiteralPath $coreT2s)  wintun.dll 存在: $(Test-Path -LiteralPath $wintun)"
Log "HKCU 代理(before): $(HKCU-Proxy)"
Log "-- 网卡 --"
Get-NetAdapter | Select-Object Name, InterfaceIndex, Status, LinkSpeed | Format-Table -AutoSize | Out-String | ForEach-Object { Log $_ }
Log "-- 服务 --"
$svc = Get-CimInstance Win32_Service -Filter "Name='HyperNetCore'" -ErrorAction SilentlyContinue
if ($svc) { Log "Name=$($svc.Name) State=$($svc.State) StartMode=$($svc.StartMode)"; Log "PathName=$($svc.PathName)" } else { Log "服务未安装" }
Log "-- Core 版本/服务查询 --"
Log (Invoke-Core @('--status'))

Section "1. 启动 Core 控制台实例（提权）"
$existing = Invoke-Core @('--ping')
if ($existing -match '"pong"\s*:\s*true') {
    Log "已有 Core 在运行，复用"
} else {
    $proc = Start-Process -FilePath $Core -ArgumentList '--console' -PassThru
    Log "启动 Core PID=$($proc.Id)"
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 500
        if ((Invoke-Core @('--ping')) -match '"pong"\s*:\s*true') { break }
    }
    Log "ping: $(Invoke-Core @('--ping'))"
}

if (-not $SkipTun) {
    Section "2. E1 系统代理状态采集"
    Log (Invoke-Core @('--proxy-start', '8080', '11'))
    Start-Sleep -Seconds 2
    Log "proxy-status: $(Invoke-Core @('--proxy-status'))"
    Log "HKCU 代理(E1): $(HKCU-Proxy)"
    $e1 = $true

    Section "3. E2 TUN 启动 + 互斥验证"
    Log "切到 E2 前 HKCU 代理: $(HKCU-Proxy)"
    Log "tunnel-start: $(Invoke-Core @('--tunnel-start', $coreT2s))"
    Start-Sleep -Seconds 6
    Log "tunnel-status: $(Invoke-Core @('--tunnel-status'))"
    Log "HKCU 代理(E2 应还原): $(HKCU-Proxy)"
    Log "-- TUN 期间 /1 路由 --"
    (route print -4 | Select-String '0\.0\.0\.0\s+0\.0\.0\.0|128\.0\.0\.0\s+128\.0\.0\.0' | ForEach-Object { $_.Line.Trim() }) | ForEach-Object { Log $_ }
    Log "-- TUN 适配进程 --"
    Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'HyPerNet*' -or $_.Name -like '*tun*' } | Select-Object Name, InterfaceIndex, Status | Format-Table -AutoSize | Out-String | ForEach-Object { Log $_ }

    Section "4. TUN 短窗探针（安全阀，<=30s）"
    $baseline = & curl.exe -s --noproxy '*' --max-time 6 http://ip.3322.net
    Log "直连基线出口: $baseline"
    $okCount = 0; $failStreak = 0; $rolledBack = $false
    if ($baseline) {
        for ($i = 1; $i -le $ProbeCount; $i++) {
            Start-Sleep -Seconds 3
            $via = & curl.exe -s --noproxy '*' --max-time 8 http://ip.3322.net
            if ($via) { $failStreak = 0; $okCount++; Log "  round $i OK egress=$via" }
            else { $failStreak++; Log "  round $i FAIL ($failStreak/$FailLimit)"; if ($failStreak -ge $FailLimit) { Log "安全阀触发：立即回滚"; Invoke-Core @('--tunnel-stop') | Out-Null; $rolledBack = $true; break } }
        }
    }
    if (-not $rolledBack) { Log "探针结束，正常回滚"; Invoke-Core @('--tunnel-stop') | Out-Null }
    Start-Sleep -Seconds 2
    Log "回滚后 tunnel-status: $(Invoke-Core @('--tunnel-status'))"

    Section "5. 回滚残留检查"
    $leftRoute = route print -4 | Select-String '^\s+(0\.0\.0\.0\s+128\.0\.0\.0|128\.0\.0\.0\s+128\.0\.0\.0)'
    $leftNic = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'HyPerNet*' }
    Log "残留 /1 路由: $(if ($leftRoute) { 'YES' } else { 'NO' })"
    Log "残留 HyPerNet 适配器: $(if ($leftNic) { $leftNic.Name -join ',' } else { 'NO' })"
    Log "TUN 探针结果: $okCount/$ProbeCount 轮 OK"
    if ($okCount -ge 3 -and -not $leftRoute -and -not $leftNic) { Log "结论: PASS - E2 短窗通过，回滚干净" }
    elseif ($okCount -ge 1) { Log "结论: PARTIAL - 有流量通过但存在异常" }
    else { Log "结论: FAIL - TUN 期间无流量通过（安全阀已回滚，网络应已恢复）" }

    Section "6. 反向切回 E1"
    Log "proxy-status: $(Invoke-Core @('--proxy-status'))"
    Log "HKCU 代理: $(HKCU-Proxy)"
} else {
    Section "TUN 验证已跳过 (-SkipTun)"
}

Section "7. 诊断包 / 进程统计"
Log (Invoke-Core @('--diagnostic'))
Log "-- app-stats --"
Log (Invoke-Core @('--app-stats'))
Log "-- download-list --"
Log (Invoke-Core @('--download-list'))

Section "8. 收尾"
Log "core.log tail:"
Get-Content "$env:ProgramData\HyPerNet\logs\core.log" -Encoding UTF8 -Tail 20 -ErrorAction SilentlyContinue | ForEach-Object { Log $_ }

$script:log -join "`r`n" | Set-Content -LiteralPath $LogPath -Encoding UTF8
Write-Host "`n日志已写入: $LogPath" -ForegroundColor Green
