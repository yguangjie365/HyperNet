# P0-3 end-to-end verification: TUN -> tun2socks -> local proxy -> dual-NIC egress.
#
# Requires: Administrator (Wintun adapter creation + /1 routes are system-wide)
# Prereq:   target\release\hypernet-probe-tun.exe
#           target\release\hypernet-proxy-probe.exe
#           %USERPROFILE%\go\bin\tun2socks.exe  (+ wintun.dll next to it)
#
# Flow:
#   1. local HTTP CONNECT proxy, round-robin egress over two physical NICs
#   2. create TUN + IP + /1 routes, hold, session left to tun2socks (--no-session)
#   3. tun2socks reads the same adapter, upstream = local proxy
#   4. curl https://1.1.1.1/cdn-cgi/trace (IP-direct: no DNS involved)
#   5. teardown, then confirm no route/adapter residue
#
# ASCII-only on purpose: Windows PowerShell 5.1 mis-decodes UTF-8 without BOM.

param(
    [string]$Root      = "D:\MyProject\Rust\HyPerNet",
    [string]$Tun2socks = "",
    [int]$ProxyPort    = 8080,
    [string]$IfIndexes = "11,14",
    [int]$HoldSeconds  = 90,
    [int]$Rounds       = 6
)

$ErrorActionPreference = 'Continue'
$Error.Clear()

function Say($msg) { Write-Host ""; Write-Host "=== $msg ===" -ForegroundColor Cyan }
function Ok($msg)  { Write-Host $msg -ForegroundColor Green }
function Warn($msg){ Write-Host $msg -ForegroundColor Yellow }
function Bad($msg) { Write-Host $msg -ForegroundColor Red }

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
foreach ($l in @($logTun, $logProxy, $logT2s)) { Remove-Item $l -Force -ErrorAction SilentlyContinue }

# ---------------- probe target ----------------
Say "Resolve probe target BEFORE touching the network"
# HTTP echo service returning the caller's public IP as plain text.
# Resolve now and pin with --resolve: once the /1 routes are in place DNS goes
# through the TUN too, and an HTTP proxy cannot carry UDP/53.
$probeHost = "ip.3322.net"
try {
    $probeIp = ([System.Net.Dns]::GetHostAddresses($probeHost) |
        Where-Object { $_.AddressFamily -eq 'InterNetwork' } |
        Select-Object -First 1).IPAddressToString
} catch { $probeIp = $null }
if (-not $probeIp) {
    # fallback target
    $probeHost = "httpbin.org"
    try {
        $probeIp = ([System.Net.Dns]::GetHostAddresses($probeHost) |
            Where-Object { $_.AddressFamily -eq 'InterNetwork' } |
            Select-Object -First 1).IPAddressToString
    } catch { Bad "cannot resolve any probe target"; exit 2 }
}
Write-Host "  $probeHost -> $probeIp"

$probeUrl  = "http://$probeHost"
$probePath = "/"
# --noproxy "*": a stray HTTP_PROXY in the shell would otherwise tunnel curl
# away from the TUN entirely and invalidate the whole test.
$curlBase = @("-s", "--noproxy", "*", "--max-time", "10",
              "--resolve", "${probeHost}:80:${probeIp}", "$probeUrl$probePath")

# ---------------- baseline ----------------
Say "Baseline (direct, no TUN)"
$direct = (& curl.exe @curlBase 2>$null | Select-Object -First 1)
Write-Host "  direct egress IP: $direct"

# ---------------- 1. proxy ----------------
Say "1/5 start proxy :$ProxyPort  egress pool = $IfIndexes"
$proxy = Start-Process -FilePath $proxyExe -ArgumentList @("$ProxyPort", $IfIndexes, "network") `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $logProxy -RedirectStandardError "$logProxy.err"
Start-Sleep -Seconds 2
if ($proxy.HasExited) {
    Bad "proxy exited immediately (code $($proxy.ExitCode))"
    if (Test-Path "$logProxy.err") { Get-Content "$logProxy.err" -Encoding UTF8 -Tail 10 }
    exit 3
}
Ok "proxy pid=$($proxy.Id)"

# ---------------- 2. TUN + routes ----------------
Say "2/5 create TUN (no session) and hold $HoldSeconds s"
$holdMs = $HoldSeconds * 1000
$tun = Start-Process -FilePath $exe `
    -ArgumentList @("route", "HyPerNet", "--hold", "$holdMs", "--no-session") `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $logTun -RedirectStandardError "$logTun.err"

$ready = $false
for ($i = 0; $i -lt 60; $i++) {
    Start-Sleep -Milliseconds 500
    if (Test-Path $logTun) {
        $c = Get-Content $logTun -Encoding UTF8 -Raw -ErrorAction SilentlyContinue
        if ($c -and $c.Contains("128.0.0.0/1")) { $ready = $true; break }
    }
    if ($tun.HasExited) { break }
}
if (-not $ready) {
    Bad "TUN did not come up. probe-tun output:"
    if (Test-Path $logTun) { Get-Content $logTun -Encoding UTF8 -Tail 25 }
    if (Test-Path "$logTun.err") { Get-Content "$logTun.err" -Encoding UTF8 -Tail 10 }
    if (-not $tun.HasExited) { $tun.WaitForExit($holdMs + 15000) | Out-Null }
    Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue
    exit 4
}
Ok "TUN ready after ~$([math]::Round(($i+1)*0.5,1))s"

# ---------------- 3. tun2socks ----------------
Say "3/5 tun2socks: wintun://HyPerNet -> http://127.0.0.1:$ProxyPort"
$t2s = Start-Process -FilePath $Tun2socks `
    -ArgumentList @("-device", "wintun://HyPerNet", "-proxy", "http://127.0.0.1:$ProxyPort", "-loglevel", "info") `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $logT2s -RedirectStandardError "$logT2s.err"
Start-Sleep -Seconds 5
if ($t2s.HasExited) {
    Bad "tun2socks exited (code $($t2s.ExitCode)) - cannot open the adapter?"
    foreach ($f in @($logT2s, "$logT2s.err")) { if (Test-Path $f) { Get-Content $f -Encoding UTF8 -Tail 15 } }
    $t2s = $null
} else {
    Ok "tun2socks pid=$($t2s.Id)"
}

# ---------------- 4. verify ----------------
Say "4/5 request through TUN ($Rounds rounds, IP pinned so DNS is not involved)"
$seen = @()
for ($r = 1; $r -le $Rounds; $r++) {
    $out = (& curl.exe @curlBase 2>$null | Select-Object -First 1)
    if ($out) {
        $ip = "$out".Trim()
        $seen += $ip
        Write-Host ("  round {0}: {1}" -f $r, $ip)
    } else {
        Write-Host ("  round {0}: FAILED" -f $r) -ForegroundColor Yellow
    }
}

# ---------------- 5. teardown ----------------
Say "5/5 teardown"
if ($t2s -and -not $t2s.HasExited) { Stop-Process -Id $t2s.Id -Force -ErrorAction SilentlyContinue }
Start-Sleep -Seconds 2
Write-Host "  waiting for probe-tun to roll back (hold expires)..."
$tun.WaitForExit($holdMs + 25000) | Out-Null
Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

$leftRoute = route print -4 | Select-String -Pattern '^\s+(0\.0\.0\.0\s+128\.0\.0\.0|128\.0\.0\.0\s+128\.0\.0\.0)'
$leftNic   = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'HyPerNet*' }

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
    Warn "         (check proxy round-robin / whether both NICs are usable)"
}

if ($leftRoute) { Warn "RESIDUE routes:"; $leftRoute }
if ($leftNic)   { Warn "RESIDUE adapter: $($leftNic.Name -join ', ')" }
if (-not $leftRoute -and -not $leftNic) { Ok "clean: no routes or adapter left behind" }

Say "tun2socks log (tail)"
if (Test-Path $logT2s) { Get-Content $logT2s -Encoding UTF8 -Tail 12 }
if (Test-Path "$logT2s.err") { Get-Content "$logT2s.err" -Encoding UTF8 -Tail 6 }

Say "proxy log (tail)"
if (Test-Path $logProxy) { Get-Content $logProxy -Encoding UTF8 -Tail 12 }
