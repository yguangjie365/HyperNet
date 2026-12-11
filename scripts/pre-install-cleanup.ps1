#requires -RunAsAdministrator
# 安装前清理：停掉测试期提权的 console Core、停/卸旧服务，避免安装包 [Run] --install 冲突。
# 在管理员终端运行本脚本，然后再运行 HyperNet-*-setup.exe。

$ErrorActionPreference = 'Continue'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

Write-Host "=== 停止测试用 console Core (PID 28556) ===" -ForegroundColor Cyan
$core = Get-CimInstance Win32_Process -Filter "Name='hypernet-core.exe'" -ErrorAction SilentlyContinue
foreach ($p in $core) {
    Write-Host "  Stop-Process PID=$($p.ProcessId)"
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}
$t2s = Get-CimInstance Win32_Process -Filter "Name='tun2socks.exe'" -ErrorAction SilentlyContinue
foreach ($p in $t2s) {
    Write-Host "  Stop-Process tun2socks PID=$($p.ProcessId)"
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Seconds 1

Write-Host "=== 停止并卸载旧服务（若存在）===" -ForegroundColor Cyan
$svc = Get-Service -Name 'HyperNetCore' -ErrorAction SilentlyContinue
if ($svc) {
    if ($svc.Status -ne 'Stopped') { Stop-Service -Name 'HyperNetCore' -Force -ErrorAction SilentlyContinue }
    sc.exe delete HyperNetCore 2>&1 | ForEach-Object { Write-Host "  $_" }
} else { Write-Host "  服务未安装，跳过" }

Write-Host "=== 验证 /1 路由与适配器残留 ===" -ForegroundColor Cyan
$route = route print -4 | Select-String '128\.0\.0\.0\s+128\.0\.0\.0'
if ($route) { Write-Host "  警告：仍有 /1 路由残留（Core 强杀会由作业对象清理，若持续存在请手动检查）" -ForegroundColor Yellow } else { Write-Host "  无 /1 残留" }
$nic = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'HyperNet*' }
if ($nic) { Write-Host "  警告：仍有 HyperNet 适配器残留" -ForegroundColor Yellow } else { Write-Host "  无适配器残留" }

Write-Host "`n清理完成，可以运行安装包了。" -ForegroundColor Green
