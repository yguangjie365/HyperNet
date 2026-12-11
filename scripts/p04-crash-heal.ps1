# 崩溃自愈验证：人为终止 tun2socks，验证 Core 监控线程自动回滚。
#
# 需要管理员（服务模式下杀子进程）。
# 前置：HyperNetCore 服务 RUNNING，tun2socks.exe 路径默认 %USERPROFILE%\go\bin。
#
# 判定：
#   1. kill tun2socks 后 1~2 秒内，Core 日志出现 "tun2socks 异常退出"
#   2. 路由 /1 消失（route print 无 128.0.0.0/1）
#   3. --tunnel-status 的 running 变 false 且带 error
#   4. 再次 --tunnel-start 可以正常拉起（回滚幂等）

param(
    # N-27：默认取脚本所在目录的父目录（仓库根），不再硬编码某台机器的路径。
    [string]$Root      = (Split-Path -Parent $PSScriptRoot),
    [string]$Tun2socks = ""
)

$ErrorActionPreference = 'Continue'
# 注意：$Root 默认值来自 param，此处不再重复赋值覆盖（审查 MN-7）

# 服务跑在 LocalSystem 下，%USERPROFILE% 指向 systemprofile，
# 所以必须显式把用户目录里的 tun2socks 路径传给 --tunnel-start。
# 另外提权会话可能丢失原用户环境变量（USERPROFILE 为空或指向管理员
# 账号），所以除了默认位置还要按 C:\Users\*\go\bin 兜底搜索。
if (-not $Tun2socks) {
    $candidates = @()
    if ($env:USERPROFILE) {
        $candidates += (Join-Path $env:USERPROFILE "go\bin\tun2socks.exe")
    }
    $candidates += (Get-ChildItem "C:\Users\*\go\bin\tun2socks.exe" -ErrorAction SilentlyContinue |
        Select-Object -ExpandProperty FullName)
    $Tun2socks = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}
if (-not $Tun2socks) {
    Write-Host "找不到 tun2socks.exe：请用 -Tun2socks <路径> 显式指定" -ForegroundColor Red
    exit 2
}
if (-not (Test-Path $Tun2socks)) {
    Write-Host "MISSING: $Tun2socks" -ForegroundColor Red
    exit 2
}
Write-Host "tun2socks path: $Tun2socks"

# 服务以 LocalSystem 运行，只接受 Core 同目录或 HYPERNET_TUN2SOCKS_DIR 内的
# tun2socks.exe（复审 R7）。这里把它复制到 release 目录再传给 --tunnel-start。
$CoreExe = Join-Path $Root "target\release\hypernet-core.exe"
$CoreDir = Split-Path -Parent $CoreExe
$TrustedTun2socks = Join-Path $CoreDir "tun2socks.exe"
Copy-Item -LiteralPath $Tun2socks -Destination $TrustedTun2socks -Force
Write-Host "staged tun2socks: $TrustedTun2socks"

function Step($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }

Step "1. start data plane"
& $CoreExe --tunnel-start $TrustedTun2socks
if ($LASTEXITCODE -ne 0) { Write-Host "tunnel-start 失败" -ForegroundColor Red; exit 1 }

$pidLine = (& $CoreExe --tunnel-status) -join ''
$pid2 = if ($pidLine -match '"tun2socks_pid":\s*(\d+)') { $Matches[1] } else { $null }
if (-not $pid2) { Write-Host "拿不到 tun2socks pid" -ForegroundColor Red; exit 2 }
Write-Host "tun2socks pid = $pid2"

Step "2. kill tun2socks (simulate crash)"
Stop-Process -Id $pid2 -Force
Start-Sleep -Seconds 3   # watcher 轮询周期 1s + 回滚耗时

Step "3. verify rollback"
$leftRoute = route print -4 | Select-String '^\s+(0\.0\.0\.0\s+128\.0\.0\.0|128\.0\.0\.0\s+128\.0\.0\.0)'
$st = (& $CoreExe --tunnel-status) -join ''
Write-Host "left /1 routes: $(if ($leftRoute) { 'YES (FAIL)' } else { 'none (ok)' })"
Write-Host "status: $st"

$log = "C:\ProgramData\HyperNet\logs\core.log"
Step "4. core log tail"
Get-Content $log -Encoding UTF8 -Tail 10

Step "RESULT"
if (-not $leftRoute -and $st -match '"running":\s*false') {
    Write-Host "PASS: crash detected, network rolled back automatically" -ForegroundColor Green
} else {
    Write-Host "FAIL: see above" -ForegroundColor Red
}

Step "5. re-start (rollback must be idempotent)"
& $CoreExe --tunnel-start $TrustedTun2socks
& $CoreExe --tunnel-stop
Write-Host "`ndone"
