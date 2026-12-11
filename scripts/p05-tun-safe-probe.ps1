# P05: E2 TUN 数据面短窗验证（安全阀版）。
#
# 背景：E2 会把全机 IPv4 流量导入 TUN（WorkBuddy / TRAE 等都在其中），
# 任何代理链异常 = 全机断网。护栏（v4.9~v4.10）已覆盖：启动预检拒绝
# 坏代理接管路由；看门狗 3s x2 连续失败自动回滚。本脚本在此之上把
# 测试窗口与探测做到最保守：
#
#   1. TUN 挂载总时长 <= 30 秒；
#   2. 挂载期间每 3s 直连探针，连续 2 次失败立即 --tunnel-stop 回滚；
#   3. 不做崩溃测试（p04 才做）；结束后验证无路由/适配器残留。
#
# 需要管理员；建议在无进行中任务、可接受 ~30s 网络抖动的窗口执行。
# 用法：powershell -ExecutionPolicy Bypass -File scripts/p05-tun-safe-probe.ps1 `
#           -Core "C:\path\to\hypernet-core.exe"

param(
    # N-27：默认取脚本所在目录的父目录（仓库根），不再硬编码某台机器的路径。
    [string]$Root      = (Split-Path -Parent $PSScriptRoot),
    [string]$Core      = "",
    [string]$Tun2socks = "",
    [int]$ProbeCount   = 6,     # 探针轮数（每轮 ~3s，TUN 挂载期）
    [int]$FailLimit    = 2      # 连续失败阈值，达到即回滚
)

$ErrorActionPreference = 'Continue'
if ($Core -eq "") { $Core = Join-Path $Root "target\release\hypernet-core.exe" }

function Say($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }
function Ok($m)  { Write-Host $m -ForegroundColor Green }
function Bad($m) { Write-Host $m -ForegroundColor Red }

if (-not (Test-Path $Core)) { Bad "找不到 hypernet-core.exe: $Core（用 -Core 指定）"; exit 2 }

# ---- 0. 前置 ----
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Bad "请以管理员运行（服务模式下需要）"; exit 2 }

# v4.8 部署要求：tun2socks.exe 必须在 Core 同目录
$coreDir = Split-Path -Parent $Core
$coreT2s = Join-Path $coreDir "tun2socks.exe"
if (-not $Tun2socks) {
    if (Test-Path $coreT2s) { $Tun2socks = $coreT2s }
    else {
        $Tun2socks = (Get-ChildItem "C:\Users\*\go\bin\tun2socks.exe" -ErrorAction SilentlyContinue |
            Select-Object -ExpandProperty FullName -First 1)
    }
}
if (-not $Tun2socks -or -not (Test-Path $Tun2socks)) { Bad "找不到 tun2socks.exe"; exit 2 }
Write-Host "tun2socks: $Tun2socks"

Say "0. baseline (direct, no TUN)"
$direct = & curl.exe -s --noproxy "*" --max-time 6 http://ip.3322.net
Write-Host "  直连出口: $direct"
if (-not $direct) { Bad "直连基线失败，网络本身不可用，测试无意义"; exit 3 }

Say "1. start TUN data plane (with preflight guard)"
& $Core --tunnel-start $Tun2socks
if ($LASTEXITCODE -ne 0) { Bad "tunnel-start 失败（预检或启动错误，网络未被接管）"; exit 4 }
Ok "TUN 已挂载 —— 进入探针窗口（任意时刻连续 $FailLimit 次失败即回滚）"

# ---- 2. 探针窗口 ----
$failStreak = 0
$okCount = 0
$rolledBack = $false
for ($i = 1; $i -le $ProbeCount; $i++) {
    Start-Sleep -Seconds 3
    $via = & curl.exe -s --noproxy "*" --max-time 8 http://ip.3322.net
    if ($via) {
        $failStreak = 0
        $okCount++
        Write-Host ("  round {0}: OK  egress={1}" -f $i, $via)
    } else {
        $failStreak++
        Write-Host ("  round {0}: FAIL ({1}/{2})" -f $i, $failStreak, $FailLimit) -ForegroundColor Yellow
        if ($failStreak -ge $FailLimit) {
            Bad "连续 $FailLimit 次失败 —— 立即回滚（安全阀触发）"
            & $Core --tunnel-stop 2>&1 | Out-Null
            $rolledBack = $true
            break
        }
    }
}

# ---- 3. 正常收尾回滚 ----
if (-not $rolledBack) {
    Say "3. probe window done, rolling back"
    & $Core --tunnel-stop 2>&1 | Out-Null
} else {
    Say "3. safety valve already rolled back"
}

Start-Sleep -Seconds 1
$st = (& $Core --tunnel-status) -join ''
$leftRoute = route print -4 | Select-String '^\s+(0\.0\.0\.0\s+128\.0\.0\.0|128\.0\.0\.0\s+128\.0\.0\.0)'
$leftNic = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'HyperNet*' }

Say "RESULT"
Write-Host "  baseline: $direct"
Write-Host "  via TUN : $okCount/$ProbeCount rounds OK"
if ($leftRoute) { Bad "RESIDUE /1 routes!" } else { Ok "no /1 route residue" }
if ($leftNic)   { Bad "RESIDUE adapter: $($leftNic.Name -join ', ')" } else { Ok "no adapter residue" }
if ($okCount -ge 3 -and -not $leftRoute -and -not $leftNic) {
    Ok "PASS: E2 短窗验证通过（$okCount 轮探针全通，回滚干净）"
} elseif ($okCount -ge 1) {
    Write-Host "PARTIAL: 有流量通过 TUN 但存在异常，见上方明细" -ForegroundColor Yellow
} else {
    Bad "FAIL: TUN 期间无流量通过（安全阀已回滚，网络应已恢复）"
}
Say "core log tail"
Get-Content "C:\ProgramData\HyperNet\logs\core.log" -Encoding UTF8 -Tail 12 -ErrorAction SilentlyContinue