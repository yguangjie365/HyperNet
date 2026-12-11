#requires -RunAsAdministrator
# 诊断 hypernet-core --install 的真实失败原因。
# 安装包的 [Run] 用了 runhidden，把 --install 的 stdout/stderr 全吞了；
# 本脚本以可见方式重跑，逐步打印每个阶段的结果，用于定位失败点。
# 在管理员终端运行：
#   powershell -ExecutionPolicy Bypass -File scripts\diag-install.ps1

$ErrorActionPreference = 'Continue'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$exe = 'C:\Program Files\HyperNet\hypernet-core.exe'
if (-not (Test-Path -LiteralPath $exe)) { Write-Host "找不到 $exe" -ForegroundColor Red; exit 2 }

function Say($m) { Write-Host "`n===== $m =====" -ForegroundColor Cyan }

Say '0. 当前服务状态（安装前）'
sc.exe query HyperNetCore 2>&1 | ForEach-Object { Write-Host $_ }
Get-CimInstance Win32_Service -Filter "Name='HyperNetCore'" -ErrorAction SilentlyContinue |
    Select-Object Name,State,StartMode,PathName | Format-List

Say '1. 运行 --install（完整输出，不隐藏）'
& $exe --install 2>&1 | ForEach-Object { Write-Host $_ }
$code = $LASTEXITCODE
Write-Host "--install 退出码: $code" -ForegroundColor $(if ($code -eq 0) { 'Green' } else { 'Red' })

Say '2. 安装后立即查服务'
Start-Sleep -Seconds 2
sc.exe query HyperNetCore 2>&1 | ForEach-Object { Write-Host $_ }
Get-CimInstance Win32_Service -Filter "Name='HyperNetCore'" -ErrorAction SilentlyContinue |
    Select-Object Name,State,StartMode,PathName | Format-List

Say '3. 服务是否处于 pending delete（注册表 DeleteFlag）'
$key = 'HKLM:\SYSTEM\CurrentControlSet\Services\HyperNetCore'
if (Test-Path $key) {
    Get-ItemProperty $key | Select-Object ImagePath,Start,Type,DeleteFlag,ErrorControl | Format-List
} else { Write-Host '服务注册表键不存在' -ForegroundColor Yellow }

Say '4. 尝试启动服务（--svc-start，完整输出）'
& $exe --svc-start 2>&1 | ForEach-Object { Write-Host $_ }
Write-Host "--svc-start 退出码: $LASTEXITCODE"
Start-Sleep -Seconds 2
sc.exe query HyperNetCore 2>&1 | ForEach-Object { Write-Host $_ }

Say '5. --status 完整输出'
& $exe --status 2>&1 | ForEach-Object { Write-Host $_ }

Say '6. 最近 3 小时服务控制管理器事件'
Get-WinEvent -FilterHashtable @{LogName='System'; StartTime=(Get-Date).AddHours(-3)} -ErrorAction SilentlyContinue |
    Where-Object { $_.ProviderName -match 'Service Control Manager' -and $_.Message -match 'HyperNet' } |
    Select-Object -First 15 TimeCreated,Id,@{N='Msg';E={($_.Message -replace "`r`n",' ')}} |
    Format-Table -AutoSize -Wrap

Write-Host "`n诊断完成。请把以上完整输出发回。" -ForegroundColor Green
