# 拉取并校验 tun2socks（TUN 全局分流的必需组件）。
#
# 为什么要这个脚本：Core 的 TUN 路径（`tunnel.start`）依赖外部 tun2socks.exe
# 创建 Wintun 适配器。二进制不入库（体积 + 供应链），改为按需拉取并强制校验
# SHA256——版本与哈希都写死在本脚本里，避免"装到哪个版本算哪个"。
#
# 用法：
#   powershell -ExecutionPolicy Bypass -File scripts/fetch-tun2socks.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/fetch-tun2socks.ps1 -Dest <Core 所在目录>
#
# 默认落到 third_party/tun2socks/；指定 -Dest 时同时复制一份到该目录
# （Core 会优先加载同目录的 tun2socks.exe）。

param(
    [string]$Dest = "",
    [switch]$Force
)

$ErrorActionPreference = "Stop"

# 固定版本与校验值：升级时同时改这两行，并重新跑一遍 TUN 实机验收。
$Version = "v2.7.0"
$Sha256  = "C5D46E9452F6C9CC7C15AB9158D6D6A0169CEECD6BCA019CE476B49337D2BE43"
$Url     = "https://github.com/xjasonlyu/tun2socks/releases/download/$Version/tun2socks-windows-amd64.zip"

$Root = Split-Path -Parent $PSScriptRoot
$OutDir = Join-Path $Root "third_party/tun2socks"
$Exe = Join-Path $OutDir "tun2socks.exe"

if ((Test-Path $Exe) -and -not $Force) {
    Write-Host "已存在: $Exe（加 -Force 可重新拉取）"
} else {
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $Zip = Join-Path $env:TEMP "tun2socks-$Version-win-amd64.zip"
    Write-Host "下载 $Url"
    Invoke-WebRequest -Uri $Url -OutFile $Zip -UseBasicParsing

    $actual = (Get-FileHash -Algorithm SHA256 -Path $Zip).Hash
    if ($actual -ne $Sha256) {
        Remove-Item $Zip -Force -ErrorAction SilentlyContinue
        throw "SHA256 不匹配：期望 $Sha256，实际 $actual。已删除下载文件。"
    }
    Write-Host "SHA256 校验通过"

    Expand-Archive -Path $Zip -DestinationPath $OutDir -Force
    Remove-Item $Zip -Force
    # 发布包里的可执行文件名带平台后缀（tun2socks-windows-amd64.exe），
    # 统一改名为 tun2socks.exe，与 Core 的默认查找路径一致。
    $packed = Get-ChildItem -Path $OutDir -Filter "tun2socks*.exe" -File |
        Where-Object { $_.Name -ne "tun2socks.exe" } |
        Select-Object -First 1
    if ($packed) {
        Move-Item -Force $packed.FullName $Exe
    }
    if (-not (Test-Path $Exe)) {
        throw "解压后未找到 tun2socks 可执行文件（压缩包结构可能已变化）"
    }
    Write-Host "已安装: $Exe"
}

if ($Dest -ne "") {
    if (-not (Test-Path $Dest)) {
        throw "目标目录不存在: $Dest"
    }
    Copy-Item $Exe (Join-Path $Dest "tun2socks.exe") -Force
    Write-Host "已复制到: $Dest\tun2socks.exe"
}

& $Exe --version 2>&1 | Select-Object -First 1
