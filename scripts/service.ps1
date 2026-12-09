#Requires -RunAsAdministrator
<#
.SYNOPSIS
    HyPerNet Core service management (install / uninstall / start / stop / restart / status).

.DESCRIPTION
    Must run in an elevated PowerShell.

    All operations go through the Service Control Manager API inside hypernet-core.exe
    (CreateService / StartService / ControlService / DeleteService).
    It does NOT shell out to sc.exe, so it keeps working on machines where sc.exe is
    blocked by endpoint policy.

.EXAMPLE
    .\scripts\service.ps1 install
    .\scripts\service.ps1 start
    .\scripts\service.ps1 status
    .\scripts\service.ps1 restart
    .\scripts\service.ps1 uninstall
#>
param(
    [ValidateSet('install', 'uninstall', 'start', 'stop', 'restart', 'status')]
    [string]$Action = 'status',

    # Path to hypernet-core.exe. Defaults to the release build output.
    [string]$CoreExe = ''
)

$ErrorActionPreference = 'Stop'

function Resolve-CoreExe {
    if ($CoreExe -ne '') {
        if (-not (Test-Path $CoreExe)) { throw "core exe not found: $CoreExe" }
        return (Resolve-Path $CoreExe).Path
    }
    $root = Split-Path -Parent $PSScriptRoot
    foreach ($candidate in @(
        (Join-Path $root 'target\release\hypernet-core.exe'),
        (Join-Path $root 'target\debug\hypernet-core.exe')
    )) {
        if (Test-Path $candidate) { return (Resolve-Path $candidate).Path }
    }
    throw "hypernet-core.exe not found. Build it first: cargo build --release -p hypernet-core"
}

function Test-Admin {
    $p = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'This script must run in an elevated PowerShell (Run as Administrator).'
    }
}

Test-Admin
$exe = Resolve-CoreExe

switch ($Action) {
    'install' {
        Write-Host "Installing service using: $exe"
        & $exe --install
        if ($LASTEXITCODE -ne 0) { throw "install failed (exit $LASTEXITCODE)" }
        Write-Host ''
        Write-Host 'Next: .\scripts\service.ps1 start'
    }
    'uninstall' {
        & $exe --uninstall
        if ($LASTEXITCODE -ne 0) { throw "uninstall failed (exit $LASTEXITCODE)" }
    }
    'start' {
        & $exe --svc-start
        if ($LASTEXITCODE -ne 0) { throw "start failed (exit $LASTEXITCODE)" }
        Write-Host ''
        & $exe --status
    }
    'stop' {
        & $exe --svc-stop
        if ($LASTEXITCODE -ne 0) { throw "stop failed (exit $LASTEXITCODE)" }
        Write-Host ''
        & $exe --status
    }
    'restart' {
        & $exe --svc-restart
        if ($LASTEXITCODE -ne 0) { throw "restart failed (exit $LASTEXITCODE)" }
        Write-Host ''
        & $exe --status
    }
    'status' {
        & $exe --status
        Write-Host ''
        Write-Host '--- recent log ---'
        $log = Join-Path $env:ProgramData 'HyPerNet\logs\core.log'
        if (Test-Path $log) {
            Get-Content $log -Tail 10 -Encoding UTF8
        } else {
            Write-Host "(no log yet at $log)"
        }
    }
}
