# P0-3 end-to-end verification: TUN -> tun2socks -> local proxy -> dual-NIC egress.
#
# Requires: Administrator
# Prereq:   target\release\hypernet-probe-tun.exe
#           target\release\hypernet-proxy-probe.exe
#           %USERPROFILE%\go\bin\tun2socks.exe  (+ wintun.dll next to it)
#
# Ownership split (this is the key architectural point):
#   tun2socks  -> creates the Wintun adapter and OWNS the session (exclusive)
#   probe-tun  -> configures IP + /1 routes on that adapter, then rolls back
#
# Why this order: DAD needs the session. Measured -- with session, DAD completes
# in 3.4s (oper=5 Dormant); without it, oper=0 and DAD sticks in Tentative forever
# because ARP probes never leave the miniport.
#
# ASCII-only on purpose: Windows PowerShell 5.1 mis-decodes UTF-8 without BOM.

param(
    [string]$Root      = "",
    [string]$Tun2socks = "",
    [int]$ProxyPort    = 8080,
    [string]$IfIndexes = "11,14",
    [string]$TunName   = "HyperNet",
    [int]$HoldSeconds  = 60,
    [int]$Rounds       = 6
)

$ErrorActionPreference = 'Continue'

function Say($msg) { Write-Host ""; Write-Host "=== $msg ===" -ForegroundColor Cyan }
function Ok($msg)  { Write-Host $msg -ForegroundColor Green }
function Warn($msg){ Write-Host $msg -ForegroundColor Yellow }
function Bad($msg) { Write-Host $msg -ForegroundColor Red }

# Default to repo root derived from this script's location (review Trivial: hardcoded path breaks other checkouts).
if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
$exe      = Join-Path $Root "target\release\hypernet-probe-tun.exe"
$proxyExe = Join-Path $Root "target\release\hypernet-proxy-probe.exe"
if (-not $Tun2socks) { $Tun2socks = Join-Path $env:USERPROFILE "go\bin\tun2socks.exe" }

foreach ($f in @($exe, $proxyExe, $Tun2socks)) {
    if (-not (Test-Path $f)) { Bad "MISSING: $f"; exit 2 }
}
$dll = Join-Path (Split-Path $Tun2socks) "wintun.dll"
if (-not (Test-Path $dll)) { Warn "wintun.dll not found next to tun2socks: $dll" }

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Bad "Please run in an elevated PowerShell."; exit 2 }

$logDir  = Join-Path $env:TEMP "hypernet-p03"
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$logTun   = Join-Path $logDir "tun.log"
$logProxy = Join-Path $logDir "proxy.log"
$logT2s   = Join-Path $logDir "t2s.log"
foreach ($l in @($logTun, $logProxy, $logT2s, "$logTun.err", "$logProxy.err", "$logT2s.err")) {
    Remove-Item $l -Force -ErrorAction SilentlyContinue
}

# ---------------- probe target ----------------
Say "0/6 probe target and baseline"
# IMPORTANT: no --resolve this time. DNS must actually work through the tunnel
# (UDP/53 -> tun2socks -> SOCKS5 UDP ASSOCIATE -> upstream DNS). If DNS is broken
# every round fails with "could not resolve host", which is exactly what we want
# to surface -- HTTP CONNECT alone could never carry it.
$probeHost = "ip.3322.net"
$probeUrl = "http://$probeHost/"
# --noproxy "*": a stray HTTP_PROXY would tunnel curl away from the TUN entirely
$curlBase = @("-s", "--noproxy", "*", "--max-time", "14", "$probeUrl")

ipconfig /flushdns 2>$null | Out-Null

# baseline: retry a couple of times, the first TCP handshake after idle can stall
$direct = $null
for ($i = 0; $i -lt 3; $i++) {
    $direct = (& curl.exe @curlBase 2>$null | Select-Object -First 1)
    if ($direct) { break }
    Start-Sleep -Milliseconds 800
}
Write-Host "  baseline (direct, DNS via system): $direct"

# ---------------- 1. proxy ----------------
Say "1/6 start proxy :$ProxyPort  egress pool = $IfIndexes"
$proxy = Start-Process -FilePath $proxyExe -ArgumentList @("$ProxyPort", $IfIndexes, "network") `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $logProxy -RedirectStandardError "$logProxy.err"
Start-Sleep -Seconds 2
if ($proxy.HasExited) {
    Bad "proxy exited immediately (code $($proxy.ExitCode))"
    if (Test-Path "$logProxy.err") { Get-Content "$logProxy.err" -Encoding UTF8 -Tail 10 }
    exit 3
}
Ok "proxy pid=$($proxy.Id)"

# ---------------- 2. tun2socks (creates adapter + owns session) ----------------
# NOTE: tun2socks v2 registers only two device drivers: "tun" and "fd".
# On Windows the "tun" driver delegates to wireguard-go's tun.CreateTUN, which
# is backed by wintun.dll. So the scheme is tun://, NOT wintun://
# (wintun:// fails with "unsupported driver: wintun").
#
# Upstream is socks5:// (not http://): only SOCKS5 carries UDP ASSOCIATE, and UDP
# is what DNS and QUIC need. The local proxy speaks both on the same port.
Say "2/6 start tun2socks (creates the adapter and owns the session)"
$t2s = Start-Process -FilePath $Tun2socks `
    -ArgumentList @("--device", "tun://$TunName", "--proxy", "socks5://127.0.0.1:$ProxyPort", "--loglevel", "info") `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $logT2s -RedirectStandardError "$logT2s.err"
Start-Sleep -Seconds 4
if ($t2s.HasExited) {
    Bad "tun2socks exited (code $($t2s.ExitCode))"
    foreach ($f in @($logT2s, "$logT2s.err")) { if (Test-Path $f) { Get-Content $f -Encoding UTF8 -Tail 15 } }
    Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue
    exit 4
}
Ok "tun2socks pid=$($t2s.Id)"

# ---------------- 3. wait for the adapter ----------------
Say "3/6 wait for adapter '$TunName'"
$nic = $null
for ($i = 0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 500
    $nic = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object {
        $_.Name -like "$TunName*" -or $_.InterfaceDescription -like "*Wintun*"
    } | Select-Object -First 1
    if ($nic) { break }
    if ($t2s.HasExited) { break }
}
if (-not $nic) {
    Bad "adapter not found. All adapters:"
    Get-NetAdapter -ErrorAction SilentlyContinue | Select-Object Name,InterfaceDescription,Status | Format-Table -AutoSize | Out-String | Write-Host
    foreach ($f in @($logT2s, "$logT2s.err")) { if (Test-Path $f) { Get-Content $f -Encoding UTF8 -Tail 15 } }
    Stop-Process -Id $t2s.Id -Force -ErrorAction SilentlyContinue
    Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue
    exit 5
}
Ok "adapter: '$($nic.Name)'  desc='$($nic.InterfaceDescription)'  ifIndex=$($nic.ifIndex)  status=$($nic.Status)"

# ---------------- 4. attach: IP + routes ----------------
Say "4/6 attach: configure IP + /1 routes, hold $HoldSeconds s"
$holdMs = $HoldSeconds * 1000
$tun = Start-Process -FilePath $exe `
    -ArgumentList @("attach", $TunName, "--hold", "$holdMs") `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $logTun -RedirectStandardError "$logTun.err"

$ready = $false
for ($i = 0; $i -lt 80; $i++) {
    Start-Sleep -Milliseconds 500
    if (Test-Path $logTun) {
        $c = Get-Content $logTun -Encoding UTF8 -Raw -ErrorAction SilentlyContinue
        if ($c -and $c.Contains("128.0.0.0/1")) { $ready = $true; break }
    }
    if ($tun.HasExited) { break }
}
if (-not $ready) {
    Bad "attach failed. probe-tun output:"
    if (Test-Path $logTun) { Get-Content $logTun -Encoding UTF8 -Tail 30 }
    if (Test-Path "$logTun.err") { Get-Content "$logTun.err" -Encoding UTF8 -Tail 10 }
    if (-not $tun.HasExited) { $tun.WaitForExit($holdMs + 20000) | Out-Null }
    Stop-Process -Id $t2s.Id -Force -ErrorAction SilentlyContinue
    Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue
    exit 6
}
Ok "routes up after ~$([math]::Round(($i+1)*0.5,1))s"
Get-Content $logTun -Encoding UTF8 | Where-Object { $_ -match 'IP 已配置|DAD|路由已添加|路由生效|接口' } | ForEach-Object { Write-Host "   $_" }

# ---------------- 5. verify ----------------
Say "5/6 request through TUN ($Rounds rounds; DNS must resolve inside the tunnel)"
# Drop the entry cached during baseline so the lookup really happens now,
# i.e. goes UDP -> TUN -> tun2socks -> SOCKS5 UDP ASSOCIATE -> upstream DNS.
ipconfig /flushdns 2>$null | Out-Null
$seen = @()
for ($r = 1; $r -le $Rounds; $r++) {
    $out = (& curl.exe @curlBase 2>$null | Select-Object -First 1)
    if ($out) {
        $ip = "$out".Trim()
        $seen += $ip
        Write-Host ("  round {0}: {1}" -f $r, $ip)
    } else {
        Write-Host ("  round {0}: FAILED (DNS or transport)" -f $r) -ForegroundColor Yellow
    }
}

# ---------------- 6. teardown ----------------
# Order matters: roll back IP/routes FIRST (attach's hold expires), then stop
# tun2socks -- otherwise the adapter vanishes while routes still point at it.
Say "6/6 teardown (rollback routes, then stop tun2socks)"
Write-Host "  waiting for attach to roll back (hold expires)..."
$tun.WaitForExit($holdMs + 25000) | Out-Null
Start-Sleep -Seconds 1
if (-not $t2s.HasExited) { Stop-Process -Id $t2s.Id -Force -ErrorAction SilentlyContinue }
Start-Sleep -Seconds 2
Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

$leftRoute = route print -4 | Select-String -Pattern '^\s+(0\.0\.0\.0\s+128\.0\.0\.0|128\.0\.0\.0\s+128\.0\.0\.0)'
$leftNic   = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Name -like "$TunName*" }

# ---------------- result ----------------
Say "RESULT"
Write-Host "  direct  : $direct"
Write-Host "  via TUN : $($seen -join ' , ')"
$distinct = @($seen | Sort-Object -Unique)
Write-Host "  distinct egress IPs: $($distinct.Count)"

if ($seen.Count -eq 0) {
    Bad "FAIL: nothing got through the TUN path."
} elseif ($distinct.Count -ge 2) {
    Ok "PASS: traffic went through TUN and egressed via two different links."
} else {
    Warn "PARTIAL: traffic went through TUN but only one egress IP showed up."
}

if ($leftRoute) { Warn "RESIDUE routes:"; $leftRoute }
if ($leftNic)   { Warn "RESIDUE adapter: $($leftNic.Name -join ', ')" }
if (-not $leftRoute -and -not $leftNic) { Ok "clean: no routes or adapter left behind" }

Say "tun2socks log (tail)"
foreach ($f in @($logT2s, "$logT2s.err")) { if (Test-Path $f) { Get-Content $f -Encoding UTF8 -Tail 10 } }

Say "proxy log (tail)"
# runtime logs go to stderr (unbuffered); startup banner goes to stdout
foreach ($f in @($logProxy, "$logProxy.err")) {
    if (Test-Path $f) {
        $c = Get-Content $f -Encoding UTF8 -Tail 14
        if ($c) { $c }
    }
}
