# MiConnectLite GPUI shell build script (Windows).
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File build.ps1                 # debug build (host arch)
#   powershell -ExecutionPolicy Bypass -File build.ps1 -Release        # release build (host arch)
#   powershell -ExecutionPolicy Bypass -File build.ps1 -Release -Arch arm64
#   powershell -ExecutionPolicy Bypass -File build.ps1 -Test           # build + unit tests
#
# Output: C:\mcl-target\<profile>\MiConnectLite.exe (or <target>\<profile> when cross-compiling)
#
# Why this script exists: with a non-ASCII repo path, aws-lc-sys NASM/CMake
# fails on source/artifact paths, so all C-toolchain artifacts go to the
# ASCII-only C:\mcl-target. x86_64 Release needs NASM on PATH (debug uses C
# fallback); arm64 needs clang and clang-cl on PATH for ring and aws-lc-sys.
param(
    [switch]$Release,
    [switch]$Test,
    [switch]$Clean,
    [ValidateSet("", "x86_64", "arm64")]
    [string]$Arch = ""
)

$ErrorActionPreference = "Stop"

$hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }
if (-not $Arch) { $Arch = $hostArch }
$isArm64 = ($Arch -eq "arm64")
$isCross = ($Arch -ne $hostArch)
$rustTarget = if ($isArm64) { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }

# --- MSVC 环境初始化（INCLUDE/LIB/PATH）---
# Prefer vswhere so both local Visual Studio installs and GitHub's windows
# runners work; keep the 18 Enterprise path as a fallback.
$vcvars = $null
$vcvarsArgs = ""
$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
$vsRoot = $null
if (Test-Path $vswhere) {
    $vsReq = if ($isArm64) { "Microsoft.VisualStudio.Component.VC.Tools.ARM64" } else { "Microsoft.VisualStudio.Component.VC.Tools.x86.x64" }
    $vsRoot = & $vswhere -latest -prerelease -products * -requires $vsReq -property installationPath | Select-Object -First 1
    if (-not $vsRoot) {
        $vsRoot = & $vswhere -latest -prerelease -products * -property installationPath | Select-Object -First 1
    }
}
if ($vsRoot) {
    $vsRoot = $vsRoot.Trim()
    if ($isArm64) {
        $armScript = if ($hostArch -eq "arm64") { "vcvarsarm64.bat" } else { "vcvarsamd64_arm64.bat" }
        $candidate = Join-Path $vsRoot ("VC\Auxiliary\Build\" + $armScript)
        if (Test-Path $candidate) {
            $vcvars = $candidate
        } else {
            $allBat = Join-Path $vsRoot "VC\Auxiliary\Build\vcvarsall.bat"
            if (Test-Path $allBat) {
                $vcvars = $allBat
                $vcvarsArgs = if ($hostArch -eq "arm64") { " arm64" } else { " amd64_arm64" }
            }
        }
    } else {
        $candidate = Join-Path $vsRoot "VC\Auxiliary\Build\vcvars64.bat"
        if (Test-Path $candidate) { $vcvars = $candidate }
    }
}
if (-not $vcvars -and -not $isArm64) {
    $candidate = "C:\Program Files\Microsoft Visual Studio\18\Enterprise\VC\Auxiliary\Build\vcvars64.bat"
    if (Test-Path $candidate) { $vcvars = $candidate }
}
if (-not $vcvars) { throw ("Visual Studio C++ build tools not found for arch " + $Arch) }
Write-Host ("Using " + $vcvars + $vcvarsArgs)
$marker = [System.IO.Path]::GetTempFileName()
$q = [char]34
$cmdline = $q + $vcvars + $q + $vcvarsArgs + " && set > " + $q + $marker + $q
cmd /c $cmdline | Out-Null
Get-Content $marker | ForEach-Object {
    if ($_ -match "^([^=]+)=(.*)$") {
        $k = $Matches[1]; $v = $Matches[2]
        switch ($k) {
            "INCLUDE" { $env:INCLUDE = $v }
            "LIB" { $env:LIB = $v }
            "LIBPATH" { $env:LIBPATH = $v }
            "PATH" { $env:PATH = $v }
        }
    }
}
Remove-Item $marker -ErrorAction SilentlyContinue
Write-Host ("MSVC env initialized for " + $Arch + " (INCLUDE=" + ($null -ne $env:INCLUDE) + ")")

if ($isArm64) {
    # ring requires clang and aws-lc-sys requires clang-cl on aarch64-pc-windows-msvc.
    $llvmCandidates = @(
        "C:\Program Files\LLVM\bin"
    )
    if ($vsRoot) {
        $llvmCandidates += (Join-Path $vsRoot "VC\Tools\Llvm\ARM64\bin")
        $llvmCandidates += (Join-Path $vsRoot "VC\Tools\Llvm\x64\bin")
        $llvmCandidates += (Join-Path $vsRoot "VC\Tools\Llvm\bin")
    }
    foreach ($dirPath in $llvmCandidates) {
        if ((Test-Path (Join-Path $dirPath "clang-cl.exe")) -and ($env:PATH -notlike ("*" + $dirPath + "*"))) {
            $env:PATH = $dirPath + ";" + $env:PATH
        }
    }
    if (-not (Get-Command clang-cl -ErrorAction SilentlyContinue)) {
        throw "clang-cl not found on PATH; install LLVM or Visual Studio Clang tools for arm64 builds"
    }
    if (-not (Get-Command clang -ErrorAction SilentlyContinue)) {
        throw "clang not found on PATH; install LLVM or Visual Studio Clang tools for arm64 builds"
    }
}

# --- Keep artifacts on an ASCII-only path ---
$env:CARGO_TARGET_DIR = "C:\mcl-target"
$env:RUSTC_WRAPPER = ""
if ($isArm64) {
    Remove-Item Env:CC -ErrorAction SilentlyContinue
} else {
    $env:CC = "cl.exe"
}
if ($Clean) {
    cargo clean
    exit $LASTEXITCODE
}

# --- aws-lc-sys: debug uses C fallback; release enables ASM (NASM on x86_64, clang-cl on arm64) ---
if ($Release) {
    $env:AWS_LC_SYS_NO_ASM = $null
    Remove-Item Env:AWS_LC_SYS_NO_ASM -ErrorAction SilentlyContinue
    if (-not $isArm64 -and -not (Get-Command nasm -ErrorAction SilentlyContinue)) {
        Write-Warning "release build needs NASM (not found on PATH); continuing anyway"
    }
} else {
    $env:AWS_LC_SYS_NO_ASM = "1"
}

Set-Location $PSScriptRoot

# --- Build ---
# Only the target executable can block relinking. Leave other copies running.
$dir = if ($Release) { "release" } else { "debug" }
$targetSubdir = if ($isCross) { Join-Path $rustTarget $dir } else { $dir }
$installedDir = Join-Path "C:\mcl-target" $targetSubdir
$installedExe = Join-Path $installedDir "MiConnectLite.exe"
if (Get-Process MiConnectLite -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $installedExe }) {
    throw "Please exit $installedExe from the tray before rebuilding."
}
$profileArg = if ($Release) { "--release" } else { "" }
$targetArg = if ($isCross) { "--target " + $rustTarget } else { "" }
if ($Test) {
    cmd /c "cargo test --locked --features headless-tests $profileArg $targetArg --config profile.release.package.gpui.debug-assertions=true --config profile.release.package.gpui-macros.debug-assertions=true --config profile.release.package.gpui.opt-level=0 --config profile.release.package.mcl-desktop-gpui.opt-level=0 2>&1"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
cmd /c "cargo build --locked $profileArg $targetArg 2>&1"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$projectArtifact = Join-Path $PSScriptRoot ("target\" + $targetSubdir + "\MiConnectLite.exe")
if ((Test-Path $projectArtifact) -and ((Resolve-Path $projectArtifact).Path -ne $installedExe)) {
    $shouldCopy = (-not (Test-Path $installedExe)) -or ((Get-Item $projectArtifact).LastWriteTimeUtc -gt (Get-Item $installedExe).LastWriteTimeUtc)
    if ($shouldCopy) {
        New-Item -ItemType Directory -Force -Path $installedDir | Out-Null
        Copy-Item $projectArtifact $installedExe -Force
        $projectPdb = Join-Path $PSScriptRoot ("target\" + $targetSubdir + "\MiConnectLite.pdb")
        if (Test-Path $projectPdb) {
            Copy-Item $projectPdb (Join-Path $installedDir "MiConnectLite.pdb") -Force
        }
    }
}
Write-Host ("Done: " + $installedExe)
