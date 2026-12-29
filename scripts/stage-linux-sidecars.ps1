# Build or stage the Linux x86_64-musl Agent, server, daemon and CLI sidecars
# used by the Windows GUI for Linux deployment and WSL remote-daemon control.
param(
    [string]$OutDir = "",
    [string]$WslDistro = "kali",
    [string]$TargetTriple = "x86_64-unknown-linux-musl",
    [string]$WslTargetDir = "/root/skein-musl-target",
    [string]$AgentBinary = "",
    [string]$ServerBinary = "",
    [string]$DaemonBinary = "",
    [string]$CliBinary = "",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$RootDir = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RootDir "crates\skein-gui\tauri-resources\linux"
}
$OutDir = [System.IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

function ConvertTo-BashSingleQuoted {
    param([string]$Value)
    return "'" + $Value.Replace("'", "'\''") + "'"
}

function Assert-LinuxX64Elf {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "missing Linux sidecar: $Path"
    }
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 20) {
        throw "Linux sidecar is too small to be an ELF binary: $Path"
    }
    if ($bytes[0] -ne 0x7f -or $bytes[1] -ne 0x45 -or $bytes[2] -ne 0x4c -or $bytes[3] -ne 0x46) {
        throw "Linux sidecar is not an ELF binary: $Path"
    }
    if ($bytes[4] -ne 2 -or $bytes[5] -ne 1) {
        throw "Linux sidecar is not a 64-bit little-endian ELF binary: $Path"
    }
    if ([BitConverter]::ToUInt16($bytes, 18) -ne 0x3e) {
        throw "Linux sidecar is not an x86_64 ELF binary: $Path"
    }
}

$stagedAgent = Join-Path $OutDir "skein-agent"
$stagedServer = Join-Path $OutDir "skein-server"
$stagedDaemon = Join-Path $OutDir "skein-daemon"
$stagedCli = Join-Path $OutDir "skein"
$hasAgent = -not [string]::IsNullOrWhiteSpace($AgentBinary)
$hasServer = -not [string]::IsNullOrWhiteSpace($ServerBinary)
$hasDaemon = -not [string]::IsNullOrWhiteSpace($DaemonBinary)
$hasCli = -not [string]::IsNullOrWhiteSpace($CliBinary)
$prebuiltCount = @($hasAgent, $hasServer, $hasDaemon, $hasCli) | Where-Object { $_ } | Measure-Object | Select-Object -ExpandProperty Count

if ($prebuiltCount -gt 0) {
    if ($prebuiltCount -ne 4) {
        throw "provide -AgentBinary, -ServerBinary, -DaemonBinary and -CliBinary together, or none"
    }
    Copy-Item -Force -LiteralPath $AgentBinary -Destination $stagedAgent
    Copy-Item -Force -LiteralPath $ServerBinary -Destination $stagedServer
    Copy-Item -Force -LiteralPath $DaemonBinary -Destination $stagedDaemon
    Copy-Item -Force -LiteralPath $CliBinary -Destination $stagedCli
} else {
    $wsl = Get-Command wsl -ErrorAction SilentlyContinue
    if ($null -eq $wsl) {
        throw "wsl is required to build Linux sidecars; pass all four prebuilt binary paths or install WSL"
    }
    $wslRootLines = & wsl -d $WslDistro -- wslpath -a ($RootDir.Replace('\', '/'))
    if ($LASTEXITCODE -ne 0) {
        throw "cannot resolve the repository path inside WSL distro '$WslDistro'"
    }
    $wslRoot = ($wslRootLines | Select-Object -First 1)
    if ([string]::IsNullOrWhiteSpace($wslRoot)) {
        throw "WSL returned an empty repository path for '$WslDistro'"
    }
    $wslRoot = $wslRoot.Trim()
    $wslOutLines = & wsl -d $WslDistro -- wslpath -a ($OutDir.Replace('\', '/'))
    if ($LASTEXITCODE -ne 0) {
        throw "cannot resolve the staging directory inside WSL distro '$WslDistro'"
    }
    $wslOut = ($wslOutLines | Select-Object -First 1)
    if ([string]::IsNullOrWhiteSpace($wslOut)) {
        throw "WSL returned an empty staging directory for '$WslDistro'"
    }
    $wslOut = $wslOut.Trim()

    if (-not $SkipBuild) {
        $qRoot = ConvertTo-BashSingleQuoted $wslRoot
        $qTargetDir = ConvertTo-BashSingleQuoted $WslTargetDir
        $qTriple = ConvertTo-BashSingleQuoted $TargetTriple
        $build = "cd $qRoot && CARGO_TARGET_DIR=$qTargetDir cargo build --release --locked -p skein-agent -p skein-server -p skein-daemon -p skein-cli --target $qTriple"
        & wsl -d $WslDistro -- bash -lc $build
        if ($LASTEXITCODE -ne 0) {
            throw "Linux sidecar build failed in WSL; ensure the $TargetTriple target is installed (rustup target add $TargetTriple)"
        }
    }

    $qTargetDir = ConvertTo-BashSingleQuoted $WslTargetDir
    $qTriple = ConvertTo-BashSingleQuoted $TargetTriple
    $qOut = ConvertTo-BashSingleQuoted $wslOut
    $install = "install -m 0755 $qTargetDir/$qTriple/release/skein-agent $qOut/skein-agent && install -m 0755 $qTargetDir/$qTriple/release/skein-server $qOut/skein-server && install -m 0755 $qTargetDir/$qTriple/release/skein-daemon $qOut/skein-daemon && install -m 0755 $qTargetDir/$qTriple/release/skein $qOut/skein"
    & wsl -d $WslDistro -- bash -lc $install
    if ($LASTEXITCODE -ne 0) {
        throw "cannot copy Linux sidecars from $WslTargetDir/$TargetTriple/release; run without -SkipBuild or check the WSL build output"
    }
}

Assert-LinuxX64Elf -Path $stagedAgent
Assert-LinuxX64Elf -Path $stagedServer
Assert-LinuxX64Elf -Path $stagedDaemon
Assert-LinuxX64Elf -Path $stagedCli

Write-Host "staged Linux sidecars:"
Write-Host "  $stagedAgent"
Write-Host "  $stagedServer"
Write-Host "  $stagedDaemon"
Write-Host "  $stagedCli"
