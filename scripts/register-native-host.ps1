<#
.SYNOPSIS
  注册 HyPerNet Native Messaging host 到 Chrome / Edge（HKCU，无需管理员）。

.EXAMPLE
  .\scripts\register-native-host.ps1 -BridgeExe "D:\MyProject\Rust\HyPerNet\target\debug\hypernet-bridge.exe" -ExtensionId "abcdefghijklmnop"

.NOTES
  - Manifest 写到 %LOCALAPPDATA%\HyPerNet\native-host\，注册表键写到 HKCU。
  - ExtensionId 从扩展选项页底部读取；未填写时写入占位符，桥接会被浏览器拒绝。
  - 本脚本只做开发/手动加载验证；生产部署（Program Files 受保护路径）留到 P3。
#>
param(
    [string]$BridgeExe,

    [string]$ExtensionId = "REPLACE_WITH_EXTENSION_ID",

    [switch]$Unregister,

    [switch]$SyncPath
)

$ErrorActionPreference = "Stop"

$roots = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts"
)

# P3 卸载路径：删除 Chrome/Edge 的 host 子键与 manifest 文件。
# 只删 HyPerNet 自己的项，不动用户其他 Native Messaging host。
if ($Unregister) {
    foreach ($root in $roots) {
        $hostKey = Join-Path $root "com.hypernet.bridge"
        if (Test-Path -LiteralPath $hostKey) {
            Remove-Item -LiteralPath $hostKey -Recurse -Force
            Write-Output "UNREGISTERED: $hostKey"
        }
        if (Test-Path -LiteralPath $root) {
            $item = Get-Item -LiteralPath $root
            if ($item.GetValueNames() -contains "com.hypernet.bridge") {
                Remove-ItemProperty -LiteralPath $root -Name "com.hypernet.bridge" -Force
                Write-Output "CLEANED: $root\com.hypernet.bridge (命名值)"
            }
        }
    }
    $localAppData = $env:LOCALAPPDATA
    if ([string]::IsNullOrWhiteSpace($localAppData) -and $env:USERPROFILE) {
        $localAppData = Join-Path $env:USERPROFILE "AppData\Local"
    }
    if ($localAppData) {
        $manifest = Join-Path $localAppData "HyPerNet\native-host\com.hypernet.bridge.json"
        if (Test-Path -LiteralPath $manifest) {
            Remove-Item -LiteralPath $manifest -Force
            Write-Output "REMOVED: $manifest"
        }
    }
    Write-Output "Native Messaging host 已注销。"
    exit 0
}

# P3 安装/升级路径：只把已存在 manifest 的 path 指向新安装的 bridge，
# 保留原有 allowed_origins（扩展 ID 由用户加载扩展时分配，安装器无从得知）。
# 若 manifest 尚不存在则不创建，提示用户按选项页获取 ID 后手动完整注册。
if ($SyncPath) {
    if ([string]::IsNullOrWhiteSpace($BridgeExe)) {
        throw "SyncPath 模式需要 -BridgeExe 参数。"
    }
    if (-not (Test-Path -LiteralPath $BridgeExe -PathType Leaf)) {
        throw "找不到 Bridge 可执行文件: $BridgeExe"
    }
    $newPath = (Resolve-Path -LiteralPath $BridgeExe).Path
    $la = $env:LOCALAPPDATA
    if ([string]::IsNullOrWhiteSpace($la) -and $env:USERPROFILE) {
        $la = Join-Path $env:USERPROFILE "AppData\Local"
    }
    if ([string]::IsNullOrWhiteSpace($la)) {
        throw "无法确定 LOCALAPPDATA，请在普通用户会话中运行本脚本。"
    }
    $manifestPath = Join-Path $la "HyPerNet\native-host\com.hypernet.bridge.json"
    if (-not (Test-Path -LiteralPath $manifestPath)) {
        Write-Output "SKIP: native host 尚未注册（无 manifest），请在扩展选项页获取 ID 后手动注册。"
        exit 0
    }
    $existing = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    $oldPath = $existing.path
    $existing.path = $newPath
    $json = $existing | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))
    foreach ($root in $roots) {
        $hostKey = Join-Path $root "com.hypernet.bridge"
        if (Test-Path -LiteralPath $hostKey) {
            Set-ItemProperty -LiteralPath $hostKey -Name '(default)' -Value $manifestPath -Type String
        }
    }
    Write-Output "SYNCED: $oldPath"
    Write-Output "     -> $newPath"
    Write-Output "ORIGIN (保留): $($existing.allowed_origins -join ', ')"
    exit 0
}

if ([string]::IsNullOrWhiteSpace($BridgeExe)) {
    throw "注册模式需要 -BridgeExe 参数；卸载请加 -Unregister。"
}

if (-not (Test-Path -LiteralPath $BridgeExe -PathType Leaf)) {
    throw "找不到 Bridge 可执行文件: $BridgeExe"
}
$bridgePath = (Resolve-Path -LiteralPath $BridgeExe).Path

if ([System.IO.Path]::GetFileName($bridgePath) -ne "hypernet-bridge.exe") {
    Write-Warning "文件名不是 hypernet-bridge.exe，请确认传入的是正确的桥接程序。"
}

# 提权会话 USERPROFILE 可能为空（交接踩坑记录 #2），这里显式兜底。
$localAppData = $env:LOCALAPPDATA
if ([string]::IsNullOrWhiteSpace($localAppData)) {
    $localAppData = Join-Path $env:USERPROFILE "AppData\Local"
}
if ([string]::IsNullOrWhiteSpace($localAppData)) {
    throw "无法确定 LOCALAPPDATA，请在普通用户会话中运行本脚本。"
}

$manifestDir = Join-Path $localAppData "HyPerNet\native-host"
New-Item -ItemType Directory -Force -Path $manifestDir | Out-Null
$manifestPath = Join-Path $manifestDir "com.hypernet.bridge.json"

$manifest = [ordered]@{
    name           = "com.hypernet.bridge"
    description    = "HyPerNet Native Messaging Bridge"
    path           = $bridgePath
    type           = "stdio"
    allowed_origins = @("chrome-extension://$ExtensionId/")
}
$json = $manifest | ConvertTo-Json -Depth 4
[System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))

# 逐级创建缺失的父键：New-Item -Force 在父键不存在时会尝试删除已存在项，
# 报"该子项不存在，因此无法删除子项目录树"（本机 Chrome 父链不存在时实测）。
function Ensure-RegistryKey {
    param([Parameter(Mandatory = $true)][string]$Path)

    if (Test-Path -LiteralPath $Path) {
        return
    }
    $parent = Split-Path -Path $Path -Parent
    if (-not (Test-Path -LiteralPath $parent)) {
        Ensure-RegistryKey -Path $parent
    }
    New-Item -Path $Path | Out-Null
}

foreach ($root in $roots) {
    # Chrome/Edge 要求 host 名是 NativeMessagingHosts 下的【子键】，
    # manifest 路径放在该子键的【默认值】。写成父键下的命名值会导致
    # 浏览器报 "Specified native messaging host not found."（本机实测）。
    # T-05：先确保父键存在，再读它的命名值；干净机器上 NativeMessagingHosts
    # 往往尚未创建，先 Get-Item 会直接抛错中断注册。
    Ensure-RegistryKey -Path $root
    $hostKey = Join-Path $root "com.hypernet.bridge"

    # 清理早期误写的同名命名值（若存在）。
    if ((Get-Item -LiteralPath $root).GetValueNames() -contains "com.hypernet.bridge") {
        Remove-ItemProperty -LiteralPath $root -Name "com.hypernet.bridge" -Force
        Write-Output "CLEANED:  $root\com.hypernet.bridge (命名值)"
    }

    Ensure-RegistryKey -Path $hostKey
    Set-ItemProperty -LiteralPath $hostKey -Name '(default)' -Value $manifestPath -Type String
    Write-Output "REGISTERED: $hostKey (default) -> $manifestPath"
}

Write-Output "MANIFEST: $manifestPath"
Write-Output "BRIDGE:   $bridgePath"
Write-Output "ORIGIN:   chrome-extension://$ExtensionId/"
Write-Output ""
Write-Output "验证: 在扩展选项页确认扩展 ID 与 ORIGIN 一致；触发下载后查看"
Write-Output "      %LOCALAPPDATA%\HyPerNet\bridge.log 是否出现 recv type=takeOver。"
