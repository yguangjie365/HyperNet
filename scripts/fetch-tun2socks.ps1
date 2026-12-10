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
#
# 同时部署 Wintun 运行库：tun2socks 创建适配器时动态加载 wintun.dll，
# 只放 exe 会在启动时 fatal（"Error loading wintun.dll DLL"）。

param(
    [string]$Dest = "",
    [switch]$Force
)

$ErrorActionPreference = "Stop"

# 固定版本与校验值：升级时同时改这几行，并重新跑一遍 TUN 实机验收。
$Version = "v2.7.0"
$Sha256  = "C5D46E9452F6C9CC7C15AB9158D6D6A0169CEECD6BCA019CE476B49337D2BE43"
# T-04：zip 哈希只保证下载过程，落盘 exe 仍可能被替换。提权 Core 会直接
# 执行该文件，因此已存在的 exe 也必须逐字节复核（与 wintun.dll 同标准）。
$ExeSha256 = "076B3C3D6A372BAE3F49F2B415A4105F70C30A3ED3CAAED7979390E649892559"
$Url     = "https://github.com/xjasonlyu/tun2socks/releases/download/$Version/tun2socks-windows-amd64.zip"

# Wintun 官方签名包（https://www.wintun.net/）及其 amd64 DLL 双重校验。
$WintunVersion    = "0.14.1"
$WintunZipSha256  = "07C256185D6EE3652E09FA55C0B673E2624B565E02C4B9091C79CA7D2F24EF51"
$WintunDllSha256  = "E5DA8447DC2C320EDC0FC52FA01885C103DE8C118481F683643CACC3220DAFCE"
$WintunUrl        = "https://www.wintun.net/builds/wintun-$WintunVersion.zip"

$Root = Split-Path -Parent $PSScriptRoot
$OutDir = Join-Path $Root "third_party/tun2socks"
$Exe = Join-Path $OutDir "tun2socks.exe"
$Dll = Join-Path $OutDir "wintun.dll"

$needExe = $Force -or -not (Test-Path $Exe)
if (-not $needExe) {
    $exeHash = (Get-FileHash -Algorithm SHA256 -Path $Exe).Hash
    if ($exeHash -ne $ExeSha256) {
        Write-Warning "已存在的 tun2socks.exe 校验值不匹配（$exeHash），重新拉取"
        $needExe = $true
    } else {
        Write-Host "已校验通过: $Exe"
    }
}
if ($needExe) {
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
    $exeHash = (Get-FileHash -Algorithm SHA256 -Path $Exe).Hash
    if ($exeHash -ne $ExeSha256) {
        Remove-Item $Exe -Force -ErrorAction SilentlyContinue
        throw "tun2socks.exe SHA256 不匹配：期望 $ExeSha256，实际 $exeHash。已删除可疑文件。"
    }
    Write-Host "已安装并校验: $Exe"
}

# Wintun：tun2socks 只带 exe，运行时才动态加载 wintun.dll。
# 已存在且哈希正确就跳过；哈希错误或 -Force 时重新拉取并双重校验。
$needWintun = $Force -or -not (Test-Path $Dll)
if (-not $needWintun) {
    $current = (Get-FileHash -Algorithm SHA256 -Path $Dll).Hash
    if ($current -ne $WintunDllSha256) {
        Write-Warning "已存在的 wintun.dll 校验值不匹配（$current），重新拉取"
        $needWintun = $true
    } else {
        Write-Host "已校验通过: $Dll"
    }
}
if ($needWintun) {
    $WintunZip = Join-Path $env:TEMP "wintun-$WintunVersion.zip"
    $WintunOut = Join-Path $env:TEMP "wintun-$WintunVersion-extract"
    Write-Host "下载 $WintunUrl"
    Invoke-WebRequest -Uri $WintunUrl -OutFile $WintunZip -UseBasicParsing
    $zipHash = (Get-FileHash -Algorithm SHA256 -Path $WintunZip).Hash
    if ($zipHash -ne $WintunZipSha256) {
        Remove-Item $WintunZip -Force -ErrorAction SilentlyContinue
        throw "Wintun zip SHA256 不匹配：期望 $WintunZipSha256，实际 $zipHash。已删除下载文件。"
    }
    Write-Host "Wintun zip SHA256 校验通过"
    if (Test-Path $WintunOut) { Remove-Item $WintunOut -Recurse -Force }
    Expand-Archive -Path $WintunZip -DestinationPath $WintunOut -Force
    $srcDll = Join-Path $WintunOut "wintun\bin\amd64\wintun.dll"
    if (-not (Test-Path $srcDll)) {
        throw "解压后未找到 amd64\wintun.dll（压缩包结构可能已变化）"
    }
    $dllHash = (Get-FileHash -Algorithm SHA256 -Path $srcDll).Hash
    if ($dllHash -ne $WintunDllSha256) {
        throw "wintun.dll SHA256 不匹配：期望 $WintunDllSha256，实际 $dllHash"
    }
    Copy-Item $srcDll $Dll -Force
    Remove-Item $WintunZip -Force -ErrorAction SilentlyContinue
    Remove-Item $WintunOut -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "已安装: $Dll"
}

if ($Dest -ne "") {
    if (-not (Test-Path $Dest)) {
        throw "目标目录不存在: $Dest"
    }
    $destExe = Join-Path $Dest "tun2socks.exe"
    $destDll = Join-Path $Dest "wintun.dll"
    Copy-Item $Exe $destExe -Force
    Copy-Item $Dll $destDll -Force
    if ((Get-FileHash -Algorithm SHA256 -Path $destExe).Hash -ne $ExeSha256) {
        throw "目标目录 tun2socks.exe 校验失败，拒绝继续"
    }
    if ((Get-FileHash -Algorithm SHA256 -Path $destDll).Hash -ne $WintunDllSha256) {
        throw "目标目录 wintun.dll 校验失败，拒绝继续"
    }
    Write-Host "已复制并校验: $destExe"
    Write-Host "已复制并校验: $destDll"
}

& $Exe --version 2>&1 | Select-Object -First 1
