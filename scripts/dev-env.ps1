# HyperNet Windows dev environment bootstrap (P0-0 verified).
# Usage (in PowerShell, from repo root):
#   . .\scripts\dev-env.ps1        # dot-source: inject env into current shell
# Then: cargo check --workspace ; cargo build --workspace
#
# WHY THIS EXISTS:
#   1. Git Bash resolves `link` to GNU coreutils, not MSVC link.exe -> use PowerShell.
#   2. A plain PowerShell PATH has no MSVC/SDK dirs -> inject PATH/INCLUDE/LIB.
#   3. Windows SDK here lacks dbghelp.lib (Debugging Tools optional component).
#      Rust links build scripts against it, so we generate an empty stub on demand.
#      The stub only satisfies the linker; build scripts make no dbghelp calls.
#      If your SDK has the real dbghelp.lib, this script will not override it.
# ASCII-only on purpose (avoids GBK/UTF-8 mojibake in Windows PowerShell 5.1).

# Do NOT set $ErrorActionPreference here: this script is dot-sourced, and a
# global 'Stop' would make cargo's normal stderr progress abort the caller's shell.

function Write-Ok($msg)   { Write-Host "[OK] $msg" -ForegroundColor Green }
function Write-Warn($msg) { Write-Host "[WARN] $msg" -ForegroundColor Yellow }
function Write-Err($msg)  { Write-Host "[ERR] $msg" -ForegroundColor Red }

# ---- 1. Locate MSVC toolchain (VS 2022 Build Tools) -------------------------
$vsWhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vsRoot = $null
if (Test-Path $vsWhere) {
    $vsRoot = & $vsWhere -latest -products * -property installationPath 2>$null | Select-Object -First 1
}
$msvc = $null
if ($vsRoot) {
    $msvcRoot = Join-Path $vsRoot 'VC\Tools\MSVC'
    if (Test-Path $msvcRoot) {
        $ver = Get-ChildItem $msvcRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
        if ($ver) { $msvc = $ver.FullName }
    }
}
if (-not $msvc) {
    # Fallback: known default install path
    $msvc = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207"
}
if (-not (Test-Path (Join-Path $msvc 'bin\Hostx64\x64\link.exe'))) {
    Write-Err "MSVC link.exe not found under: $msvc"
    Write-Err "Install Visual Studio 2022 Build Tools with the 'C++ build tools' workload."
    throw "MSVC toolchain missing"
}
Write-Ok "MSVC: $msvc"

# ---- 2. Locate Windows SDK --------------------------------------------------
$sdkRoot = $null
foreach ($p in @("C:\Program Files (x86)\Windows Kits\10", "C:\Program Files\Windows Kits\10")) {
    if (Test-Path (Join-Path $p 'Lib')) { $sdkRoot = $p; break }
}
if (-not $sdkRoot) { Write-Err "Windows SDK not found"; throw "Windows SDK missing" }
$sdkVer = Get-ChildItem (Join-Path $sdkRoot 'Lib') -Directory |
    Where-Object { $_.Name -match '^10\.' } |
    Sort-Object Name -Descending | Select-Object -First 1
if (-not $sdkVer) { Write-Err "No Windows SDK version under $sdkRoot\Lib"; throw "SDK version missing" }
$sdkVer = $sdkVer.Name
Write-Ok "Windows SDK: $sdkRoot ($sdkVer)"

# ---- 3. Ensure dbghelp.lib stub (only if SDK lacks it) ----------------------
$umLib = Join-Path $sdkRoot "Lib\$sdkVer\um\x64"
$realDbghelp = Join-Path $umLib 'dbghelp.lib'
$stubDir = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\stub-lib'
if (-not (Test-Path $realDbghelp)) {
    New-Item -ItemType Directory -Force -Path $stubDir | Out-Null
    $stubLib = Join-Path $stubDir 'dbghelp.lib'
    if (-not (Test-Path $stubLib)) {
        $def = Join-Path $stubDir 'dbghelp.def'
        Set-Content -Path $def -Value "LIBRARY dbghelp`nEXPORTS`n" -Encoding ascii
        $libexe = Join-Path $msvc 'bin\HostX64\x64\lib.exe'
        & $libexe /nologo /MACHINE:X64 /DEF:$def /OUT:$stubLib | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Err "Failed to generate dbghelp.lib stub"; throw "stub generation failed" }
    }
    Write-Warn "SDK lacks dbghelp.lib; using stub at $stubLib (install 'Debugging Tools for Windows' to remove this)"
} else {
    Write-Ok "SDK has real dbghelp.lib"
}

# ---- 4. Inject environment --------------------------------------------------
$env:PATH = "$msvc\bin\Hostx64\x64;$sdkRoot\bin\$sdkVer\x64;$env:PATH"
$env:INCLUDE = "$msvc\include;$sdkRoot\Include\$sdkVer\um;$sdkRoot\Include\$sdkVer\shared;$sdkRoot\Include\$sdkVer\ucrt;$env:INCLUDE"
$libPrefix = ""
if (Test-Path (Join-Path $stubDir 'dbghelp.lib')) { $libPrefix = "$stubDir;" }
$env:LIB = "$libPrefix$msvc\lib\x64;$sdkRoot\Lib\$sdkVer\ucrt\x64;$sdkRoot\Lib\$sdkVer\um\x64;$env:LIB"
Write-Ok "Environment injected (PATH/INCLUDE/LIB). Run cargo commands now."
Write-Host "  e.g.  cargo check --workspace"
