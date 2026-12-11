#requires -RunAsAdministrator
# HyperNet Performance Benchmark（v4.66 任务 6）
#
# 把设计目标「聚合效率 >=80%」从口号变成可复现测量的数据。
# 用同一测试 URL，分别测：单出口 A、单出口 B、双出口 A+B 的多连接下载吞吐，
# 计算聚合效率 eta = 双链路吞吐 / (A 吞吐 + B 吞吐) * 100%。
#
# 运行（管理员 PowerShell，需 Core 已安装/可连管道）：
#   powershell -ExecutionPolicy Bypass -File scripts\performance-benchmark.ps1 `
#       -Url "https://<your-vps>/bench.bin" `
#       -IfIndexA 11 -IfIndexB 14 -NameA LAN -NameB WLAN
#
# 可选：
#   -Core         hypernet-core.exe 路径（默认 target\release）
#   -Port         内置代理端口（默认 18080，避开常用 8080）
#   -Streams      每个场景并发连接数（默认 8）
#   -DurationSec  每个场景下载时长上限（默认 20）
#   -Iterations   每场景重复次数取中位数（默认 3）
#   -OutPath      JSON 结果路径（默认 $env:TEMP\hypernet-benchmark.json）
#
# 重要前提（否则 eta 无意义）：
#   1. 两条出口应有独立可用容量（不是同一路由器共享一条宽带）；
#   2. 测试服务器带宽充足且不限速，建议自建 VPS；
#   3. 每次切换出口后留出链路预热时间，避免冷启动偏差。

param(
    [Parameter(Mandatory = $true)][string]$Url,
    [Parameter(Mandatory = $true)][int]$IfIndexA,
    [Parameter(Mandatory = $true)][int]$IfIndexB,
    [string]$NameA = 'WAN-A',
    [string]$NameB = 'WAN-B',
    [string]$Core = '',
    [int]$Port = 18080,
    [int]$Streams = 8,
    [int]$DurationSec = 20,
    [int]$Iterations = 3,
    [string]$OutPath = "$env:TEMP\hypernet-benchmark.json"
)

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$root = Split-Path -Parent $PSScriptRoot
if (-not $Core) { $Core = Join-Path $root 'target\release\hypernet-core.exe' }
if (-not (Test-Path -LiteralPath $Core)) { throw "找不到 hypernet-core.exe: $Core" }

function Invoke-Core {
    param([Parameter(Mandatory = $true)][string[]]$CoreArgs)
    (& $Core @CoreArgs 2>&1 | ForEach-Object { [string]$_ } | Out-String).Trim()
}

# 用 curl 经指定 HTTP 代理下载固定时长，返回本次吞吐（MB/s）。
# 每个 Stream 一个 curl 进程，--max-time 限定总时长，统计实际下载字节。
function Measure-Throughput {
    param([int]$ProxyPort, [int]$Count)
    $jobs = @()
    for ($i = 0; $i -lt $Count; $i++) {
        $tmp = Join-Path $env:TEMP "hn-bench-$PID-$i.bin"
        $jobs += Start-Job -ScriptBlock {
            param($u, $p, $sec, $out)
            $curl = "$env:WINDIR\System32\curl.exe"
            if (-not (Test-Path $curl)) { $curl = 'curl.exe' }
            & $curl -s --noproxy '' --proxy "http://127.0.0.1:$p" `
                --max-time $sec -o $out "$u?bench=$PID" 2>$null | Out-Null
            if (Test-Path -LiteralPath $out) {
                $size = (Get-Item -LiteralPath $out).Length
                Remove-Item -LiteralPath $out -Force -ErrorAction SilentlyContinue
                return $size
            }
            return 0
        } -ArgumentList $Url, $ProxyPort, $DurationSec, $tmp
    }
    $bytes = ($jobs | Wait-Job | Receive-Job | Measure-Object -Sum).Sum
    $jobs | Remove-Job -Force -ErrorAction SilentlyContinue
    return [math]::Round(($bytes / 1MB) / $DurationSec, 2)
}

function Measure-Scenario {
    param([string]$Label, [int[]]$Indices)
    $idxArgs = @("--proxy-start", "$Port") + $Indices
    Write-Host "  [$Label] 启动代理: $($idxArgs -join ' ')"
    Invoke-Core -CoreArgs @("--proxy-stop") | Out-Null
    Start-Sleep -Seconds 1
    $r = Invoke-Core -CoreArgs $idxArgs
    if ($r -match '失败|error') { throw "代理启动失败: $r" }
    Start-Sleep -Seconds 2  # 链路预热
    $samples = @()
    for ($k = 0; $k -lt $Iterations; $k++) {
        $mbps = Measure-Throughput -ProxyPort $Port -Count $Streams
        $samples += $mbps
        Write-Host "    iter $($k + 1): $mbps MB/s"
    }
    $sorted = $samples | Sort-Object
    $median = $sorted[[int][math]::Floor($sorted.Count / 2)]
    Write-Host "  [$Label] 中位吞吐: $median MB/s"
    return $median
}

Write-Host "===== HyperNet Performance Benchmark ====="
Write-Host "URL=$Url  Streams=$Streams  Duration=${DurationSec}s  Iterations=$Iterations"
Write-Host "A=$NameA(IfIdx $IfIndexA)  B=$NameB(IfIdx $IfIndexB)"

$a = Measure-Scenario -Label "单出口 $NameA" -Indices @($IfIndexA)
$b = Measure-Scenario -Label "单出口 $NameB" -Indices @($IfIndexB)
$ab = Measure-Scenario -Label "双出口 $NameA+$NameB" -Indices @($IfIndexA, $IfIndexB)

$eta = 0.0
if (($a + $b) -gt 0) { $eta = [math]::Round($ab / ($a + $b) * 100, 1) }
Write-Host ""
Write-Host "聚合效率 eta = $ab / ($a + $b) = $eta%"
Write-Host "设计目标 80% : $(if ($eta -ge 80) { 'PASS' } else { '未达标（检查链路独立性/服务器限速/调度）' })"

$result = [ordered]@{
    timestamp      = (Get-Date).ToString('o')
    url            = $Url
    streams        = $Streams
    duration_sec   = $DurationSec
    iterations     = $Iterations
    single_a_mbps  = $a
    single_b_mbps  = $b
    dual_mbps      = $ab
    efficiency_pct = $eta
    pass_80        = ($eta -ge 80)
    link_a         = @{ name = $NameA; if_index = $IfIndexA }
    link_b         = @{ name = $NameB; if_index = $IfIndexB }
}
$result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutPath -Encoding UTF8
Write-Host "结果已写入: $OutPath"
