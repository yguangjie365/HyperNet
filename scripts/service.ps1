#Requires -RunAsAdministrator
<#
.SYNOPSIS
    HyPerNet Core service management (install / uninstall / start / stop / status / restart).

.DESCRIPTION
    Must run in an elevated PowerShell.
    Note: this script calls sc.exe. If sc.exe is blocked by endpoint policy on your
    machine, use the Windows API path instead (see Doc/P0-1 report) or add an
    allow-list entry for C:\Windows\System32\sc.exe.

.EXAMPLE
    .\scripts\service.ps1 install
    .\scripts\service.ps1 status
    .\scripts\service.ps1 restart
#>
param(
    [ValidateSet('install', 'uninstall', 'start', 'stop', 'status', 'restart')]
    [string]$Action = 'status',

    # Path to hypernet-core.exe. Defaults to the release build output.
    [string]$CoreExe = ''
)

$ErrorActionPreference = 'Stop'
$ServiceName = 'HyperNetCore'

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

switch ($Action) {
    'install' {
        $exe = Resolve-CoreExe
        Write-Host "Installing service from: $exe"
        & $exe --install
        if ($LASTEXITCODE -ne 0) { throw "install failed (exit $LASTEXITCODE)" }
        Write-Host ''
        Write-Host "Service installed. Start it with: .\scripts\service.ps1 start"
    }
    'uninstall' {
        $exe = Resolve-CoreExe
        & $exe --uninstall
        if ($LASTEXITCODE -ne 0) { throw "uninstall failed (exit $LASTEXITCODE)" }
    }
    'start' {
        sc.exe start $ServiceName
        Start-Sleep -Milliseconds 800
        sc.exe query $ServiceName
    }
    'stop' {
        sc.exe stop $ServiceName
        Start-Sleep -Milliseconds 800
        sc.exe query $ServiceName
    }
    'restart' {
        sc.exe stop $ServiceName | Out-Null
        Start-Sleep -Seconds 1
        sc.exe start $ServiceName
        Start-Sleep -Milliseconds 800
        sc.exe query $ServiceName
    }
    'status' {
        sc.exe query $ServiceName
        Write-Host ''
        sc.exe qc $ServiceName
        Write-Host ''
        Write-Host '--- recent log ---'
        $log = Join-Path $env:ProgramData 'HyPerNet\logs\core.log'
        if (Test-Path $log) {
            Get-Content $log -Tail 10
        } else {
            Write-Host "(no log yet at $log)"
        }
    }
}
