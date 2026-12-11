<#
.SYNOPSIS
  注册 HyperNet Native Messaging host 到 Chrome / Edge（HKCU，无需管理员）。

.EXAMPLE
  .\scripts\register-native-host.ps1 -BridgeExe "D:\MyProject\Rust\HyperNet\target\debug\hypernet-bridge.exe" -ExtensionDir "D:\MyProject\Rust\HyperNet\extension"

.EXAMPLE
  .\scripts\register-native-host.ps1 -SyncPath -BridgeExe "C:\Program Files\HyperNet\hypernet-bridge.exe" -ExtensionDir "C:\Program Files\HyperNet\extension"

.NOTES
  - Manifest 写到 %LOCALAPPDATA%\HyperNet\native-host\，注册表键写到 HKCU。
  - 未打包扩展的 ID 由加载目录绝对路径决定（UTF-16LE SHA256 前 16 字节映射 a-p）。
    脚本按 -ExtensionDir 推算，并从 Chrome/Edge 的 Secure Preferences 回读已安装 ID，
    无需用户手工在 chrome://extensions 抄 ID。
  - -ExtensionId 仍可手工指定（适用于打包/其他加载方式）；发现到的多个 ID 会同时写入
    allowed_origins，兼容用户在不同目录间切换。
#>
param(
    [string]$BridgeExe,

    [string]$ExtensionId = "",

    [string]$ExtensionDir = "",

    [switch]$Unregister,

    [switch]$SyncPath
)

$ErrorActionPreference = "Stop"

$roots = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts"
)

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

function Register-HostRegistry {
    param([Parameter(Mandatory = $true)][string]$ManifestPath)

    foreach ($root in $roots) {
        # Chrome/Edge 要求 host 名是 NativeMessagingHosts 下的【子键】，
        # manifest 路径放在该子键的【默认值】。写成父键下的命名值会导致
        # 浏览器报 "Specified native messaging host not found."（本机实测）。
        # 干净机器上父链往往不存在，逐级创建。
        Ensure-RegistryKey -Path $root
        $hostKey = Join-Path $root "com.hypernet.bridge"

        # 清理早期误写的同名命名值（若存在）。
        if ((Get-Item -LiteralPath $root).GetValueNames() -contains "com.hypernet.bridge") {
            Remove-ItemProperty -LiteralPath $root -Name "com.hypernet.bridge" -Force
            Write-Output "CLEANED:  $root\com.hypernet.bridge (命名值)"
        }

        Ensure-RegistryKey -Path $hostKey
        Set-ItemProperty -LiteralPath $hostKey -Name '(default)' -Value $ManifestPath -Type String
        Write-Output "REGISTERED: $hostKey (default) -> $ManifestPath"
    }
}

# Chrome/Edge 对未打包扩展的 ID：目录绝对路径 UTF-16LE 字节的 SHA256，
# 取前 16 字节，每个 nibble 映射到 'a'..'p'。
function Get-ExtensionIdFromPath {
    param([Parameter(Mandatory = $true)][string]$Directory)

    $full = [System.IO.Path]::GetFullPath($Directory).TrimEnd('\', '/')
    $bytes = [System.Text.Encoding]::Unicode.GetBytes($full)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash($bytes)
    } finally {
        $sha.Dispose()
    }
    $id = New-Object System.Text.StringBuilder 32
    foreach ($byte in $hash[0..15]) {
        [void]$id.Append([char]([int][char]'a' + ($byte -shr 4)))
        [void]$id.Append([char]([int][char]'a' + ($byte -band 15)))
    }
    return $id.ToString()
}

# 三处来源：显式 -ExtensionId、-ExtensionDir 推算、浏览器配置里回读。
function Get-HyperNetExtensionIds {
    $ids = [System.Collections.Generic.List[string]]::new()

    if (-not [string]::IsNullOrWhiteSpace($ExtensionId) -and
        $ExtensionId -ne "REPLACE_WITH_EXTENSION_ID") {
        $ids.Add($ExtensionId)
    }

    if (-not [string]::IsNullOrWhiteSpace($ExtensionDir)) {
        $extensionManifest = Join-Path $ExtensionDir "manifest.json"
        if (Test-Path -LiteralPath $extensionManifest -PathType Leaf) {
            $ids.Add((Get-ExtensionIdFromPath -Directory $ExtensionDir))
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        $userDataRoots = @(
            (Join-Path $env:LOCALAPPDATA "Google\Chrome\User Data"),
            (Join-Path $env:LOCALAPPDATA "Microsoft\Edge\User Data")
        )
        foreach ($userData in $userDataRoots) {
            if (-not (Test-Path -LiteralPath $userData -PathType Container)) {
                continue
            }
            foreach ($profile in Get-ChildItem -LiteralPath $userData -Directory) {
                foreach ($name in @("Secure Preferences", "Preferences")) {
                    $prefsPath = Join-Path $profile.FullName $name
                    if (-not (Test-Path -LiteralPath $prefsPath -PathType Leaf)) {
                        continue
                    }
                    try {
                        $prefs = Get-Content -LiteralPath $prefsPath -Raw | ConvertFrom-Json
                    } catch {
                        continue
                    }
                    $settings = $prefs.extensions.settings
                    if (-not $settings) {
                        continue
                    }
                    foreach ($prop in $settings.PSObject.Properties) {
                        $id = $prop.Name
                        if ($id -notmatch '^[a-p]{32}$') {
                            continue
                        }
                        $value = $prop.Value
                        $manifestName = [string]$value.manifest.name
                        $path = [string]$value.path
                        if ($manifestName -like "*HyperNet*" -or
                            $path -like "*\HyperNet\extension*" -or
                            $path -like "*/HyperNet/extension*") {
                            $ids.Add($id)
                        }
                    }
                }
            }
        }
    }

    return @($ids | Where-Object { $_ -match '^[a-p]{32}$' } | Select-Object -Unique)
}

# P3 卸载路径：删除 Chrome/Edge 的 host 子键与 manifest 文件。
# 只删 HyperNet 自己的项，不动用户其他 Native Messaging host。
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
        $manifest = Join-Path $localAppData "HyperNet\native-host\com.hypernet.bridge.json"
        if (Test-Path -LiteralPath $manifest) {
            Remove-Item -LiteralPath $manifest -Force
            Write-Output "REMOVED: $manifest"
        }
    }
    Write-Output "Native Messaging host 已注销。"
    exit 0
}

if ([string]::IsNullOrWhiteSpace($BridgeExe)) {
    throw "注册模式需要 -BridgeExe 参数；卸载请加 -Unregister。"
}

if (-not (Test-Path -LiteralPath $BridgeExe -PathType Leaf)) {
    throw "找不到 Bridge 可执行文件: $BridgeExe"
}
$newPath = (Resolve-Path -LiteralPath $BridgeExe).Path

if ([System.IO.Path]::GetFileName($newPath) -ne "hypernet-bridge.exe") {
    Write-Warning "文件名不是 hypernet-bridge.exe，请确认传入的是正确的桥接程序。"
}

# 提权会话 USERPROFILE 可能为空（交接踩坑记录 #2），这里显式兜底。
$localAppData = $env:LOCALAPPDATA
if ([string]::IsNullOrWhiteSpace($localAppData) -and $env:USERPROFILE) {
    $localAppData = Join-Path $env:USERPROFILE "AppData\Local"
}
if ([string]::IsNullOrWhiteSpace($localAppData)) {
    throw "无法确定 LOCALAPPDATA，请在普通用户会话中运行本脚本。"
}

$manifestDir = Join-Path $localAppData "HyperNet\native-host"
$manifestPath = Join-Path $manifestDir "com.hypernet.bridge.json"
$discovered = @(Get-HyperNetExtensionIds)

# P3 安装/升级路径：更新 bridge path，并把当前扩展 ID 同步进 allowed_origins。
# 旧 ID 保留，避免用户重新加载旧目录后又被拒绝；发现不到 ID 时保持原样。
if ($SyncPath) {
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        if ($discovered.Count -eq 0) {
            Write-Output "SKIP: native host 尚未注册且未发现扩展 ID，请用 -ExtensionDir 或 -ExtensionId 指定。"
            exit 0
        }
        # 有 ID 但无 manifest：落到下面的完整注册流程。
    } else {
        $existing = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        $oldPath = $existing.path
        $existing.path = $newPath

        $origins = [System.Collections.Generic.List[string]]::new()
        foreach ($origin in @($existing.allowed_origins)) {
            if ($origin -match '^chrome-extension://[a-p]{32}/?$') {
                $origins.Add($origin)
            }
        }
        foreach ($id in $discovered) {
            $origin = "chrome-extension://$id/"
            if (-not $origins.Contains($origin)) {
                $origins.Add($origin)
            }
        }
        if ($origins.Count -gt 0) {
            $existing.allowed_origins = @($origins)
        }

        $json = $existing | ConvertTo-Json -Depth 4
        [System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))
        Register-HostRegistry -ManifestPath $manifestPath
        Write-Output "SYNCED: $oldPath"
        Write-Output "     -> $newPath"
        Write-Output "ORIGINS: $($existing.allowed_origins -join ', ')"
        exit 0
    }
}

if ($discovered.Count -eq 0) {
    throw "无法确定扩展 ID。请传入 -ExtensionDir（未打包扩展目录）或 -ExtensionId。"
}

$origins = @($discovered | ForEach-Object { "chrome-extension://$_/" })

New-Item -ItemType Directory -Force -Path $manifestDir | Out-Null

$manifest = [ordered]@{
    name            = "com.hypernet.bridge"
    description     = "HyperNet Native Messaging Bridge"
    path            = $newPath
    type            = "stdio"
    allowed_origins = $origins
}
$json = $manifest | ConvertTo-Json -Depth 4
[System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))

Register-HostRegistry -ManifestPath $manifestPath

Write-Output "MANIFEST: $manifestPath"
Write-Output "BRIDGE:   $newPath"
Write-Output "ORIGINS:  $($origins -join ', ')"
Write-Output ""
Write-Output "验证: 触发下载后查看 %LOCALAPPDATA%\HyperNet\bridge.log 是否出现 recv type=takeOver。"
