# Build Windows NSIS/Chinese MSI installers, a portable zip, and a standalone
# Windows Agent with bundled sidecars and the verified Wintun runtime. Run on
# Windows with Rust, Node.js, and `cargo tauri` (tauri-cli v2) installed.
param(
    [switch]$SkipBuild,
    [switch]$SkipSign,
    [switch]$SkipWintun,
    [switch]$SkipLinuxSidecars,
    [string]$WintunDll = $env:WINTUN_DLL,
    [string]$OutputDir = "",
    [string]$WslDistro = "kali",
    [string]$LinuxTargetTriple = "x86_64-unknown-linux-musl",
    [string]$LinuxTargetDir = "/root/skein-musl-target",
    [string]$LinuxAgentBinary = "",
    [string]$LinuxServerBinary = "",
    [string]$LinuxDaemonBinary = "",
    [string]$LinuxCliBinary = "",
    [switch]$FetchWintun
)

$ErrorActionPreference = "Stop"
if ([System.Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    throw "package-windows.ps1 must run on Windows."
}

$RootDir = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path $RootDir "dist\windows"
}
$OutputDir = [System.IO.Path]::GetFullPath($OutputDir)
Set-Location $RootDir

if ([string]::IsNullOrWhiteSpace($env:VCTOOLS_REDIST_DIR)) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path -LiteralPath $vswhere) {
        $vsInstall = (& $vswhere -latest -products * -property installationPath 2>$null | Select-Object -First 1)
        if (-not [string]::IsNullOrWhiteSpace($vsInstall)) {
            $redistDir = Join-Path $vsInstall.Trim() "VC\Redist\MSVC"
            if (Test-Path -LiteralPath $redistDir) {
                $env:VCTOOLS_REDIST_DIR = $redistDir
            }
        }
    }
}

$ResourceDir = Join-Path $RootDir "crates\skein-gui\tauri-resources"
$WintunStaged = $false
$WintunLicenseStaged = $false
if ($SkipWintun) {
    if (-not $SkipBuild) {
        throw "Windows release builds now embed wintun.dll in skein-agent.exe; remove -SkipWintun or stage wintun.dll with scripts\fetch-wintun.ps1"
    }
} else {
    if (-not [string]::IsNullOrWhiteSpace($WintunDll)) {
        if (-not (Test-Path -LiteralPath $WintunDll)) {
            throw "WintunDll not found: $WintunDll"
        }
        New-Item -ItemType Directory -Force -Path $ResourceDir | Out-Null
        Copy-Item -Force -LiteralPath $WintunDll -Destination (Join-Path $ResourceDir "wintun.dll")
        $licenseCandidate = Join-Path (Split-Path -Parent $WintunDll) "LICENSE.txt"
        if (Test-Path -LiteralPath $licenseCandidate) {
            Copy-Item -Force -LiteralPath $licenseCandidate -Destination (Join-Path $ResourceDir "wintun-LICENSE.txt")
        }
    } else {
        $LASTEXITCODE = 0
        & (Join-Path $RootDir "scripts\fetch-wintun.ps1") -OutDir $ResourceDir
        if (-not $? -or ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0)) {
            throw "fetch-wintun.ps1 failed"
        }
    }
    $WintunStaged = Test-Path -LiteralPath (Join-Path $ResourceDir "wintun.dll")
    $WintunLicenseStaged = Test-Path -LiteralPath (Join-Path $ResourceDir "wintun-LICENSE.txt")
    if (-not $WintunStaged) {
        throw "wintun.dll staging failed; Windows release cannot build a self-contained skein-agent.exe"
    }
    $env:SKEIN_WINTUN_DLL = Join-Path $ResourceDir "wintun.dll"
}

$LinuxResourceDir = Join-Path $ResourceDir "linux"
$LinuxSidecarsStaged = $false
$LinuxSidecarNames = @("skein-agent", "skein-server", "skein-daemon", "skein")
if (-not $SkipLinuxSidecars) {
    New-Item -ItemType Directory -Force -Path $LinuxResourceDir | Out-Null
    if ($SkipBuild) {
        $missingLinux = @()
        foreach ($linuxName in $LinuxSidecarNames) {
            $linuxPath = Join-Path $LinuxResourceDir $linuxName
            if (-not (Test-Path -LiteralPath $linuxPath -PathType Leaf)) {
                $missingLinux += $linuxName
            }
        }
        if ($missingLinux.Count -gt 0) {
            throw "Linux sidecars are missing under $LinuxResourceDir ($($missingLinux -join ', ')); run scripts\stage-linux-sidecars.ps1 before packaging with -SkipBuild or remove -SkipLinuxSidecars"
        }
    } else {
        $LASTEXITCODE = 0
        & (Join-Path $RootDir "scripts\stage-linux-sidecars.ps1") `
            -OutDir $LinuxResourceDir `
            -WslDistro $WslDistro `
            -TargetTriple $LinuxTargetTriple `
            -WslTargetDir $LinuxTargetDir `
            -AgentBinary $LinuxAgentBinary `
            -ServerBinary $LinuxServerBinary `
            -DaemonBinary $LinuxDaemonBinary `
            -CliBinary $LinuxCliBinary
        if (-not $? -or ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0)) {
            throw "stage-linux-sidecars.ps1 failed"
        }
    }
    foreach ($linuxName in $LinuxSidecarNames) {
        $linuxPath = Join-Path $LinuxResourceDir $linuxName
        if (-not (Test-Path -LiteralPath $linuxPath -PathType Leaf)) {
            throw "missing Linux sidecar: $linuxPath"
        }
        $linuxBytes = [System.IO.File]::ReadAllBytes($linuxPath)
        if ($linuxBytes.Length -lt 4 -or $linuxBytes[0] -ne 0x7f -or $linuxBytes[1] -ne 0x45 -or $linuxBytes[2] -ne 0x4c -or $linuxBytes[3] -ne 0x46) {
            throw "Linux sidecar is not an ELF binary: $linuxPath"
        }
    }
    $LinuxSidecarsStaged = $true
}

if (-not $SkipBuild) {
    $Frontend = Join-Path $RootDir "crates\skein-gui\frontend"
    if (-not (Test-Path -LiteralPath (Join-Path $Frontend "node_modules"))) {
        npm ci --prefix $Frontend
        if ($LASTEXITCODE -ne 0) { throw "npm ci failed" }
    }
    npm run build --prefix $Frontend
    if ($LASTEXITCODE -ne 0) { throw "frontend build failed" }
    cargo build --release --locked -p skein-gui -p skein-daemon -p skein-cli -p skein-agent -p skein-server
    if ($LASTEXITCODE -ne 0) { throw "cargo release build failed" }
}

$ReleaseAgentPath = Join-Path $RootDir "target\release\skein-agent.exe"
if (-not (Test-Path -LiteralPath $ReleaseAgentPath -PathType Leaf)) {
    throw "target\release\skein-agent.exe is missing; build release binaries or remove -SkipBuild"
}
$agentBytes = [System.IO.File]::ReadAllBytes($ReleaseAgentPath)
if (-not [System.Text.Encoding]::ASCII.GetString($agentBytes).Contains("SKEIN-WINTUN-EMBEDDED-V1")) {
    throw "target\release\skein-agent.exe does not contain embedded wintun.dll; refusing to package a non-self-contained Agent"
}

$Target = ((& rustc -vV) | Where-Object { $_ -like "host:*" } | Select-Object -First 1).Substring(5).Trim()
if ([string]::IsNullOrWhiteSpace($Target)) { throw "cannot determine Rust host target triple" }

$BinariesDir = Join-Path $RootDir "crates\skein-gui\binaries"
New-Item -ItemType Directory -Force -Path $BinariesDir | Out-Null
Copy-Item -Force -LiteralPath (Join-Path $RootDir "target\release\skein-daemon.exe") `
    -Destination (Join-Path $BinariesDir "skein-daemon-$Target.exe")
Copy-Item -Force -LiteralPath (Join-Path $RootDir "target\release\skein.exe") `
    -Destination (Join-Path $BinariesDir "skein-$Target.exe")
Copy-Item -Force -LiteralPath (Join-Path $RootDir "target\release\skein-agent.exe") `
    -Destination (Join-Path $BinariesDir "skein-agent-$Target.exe")

$OverridePath = Join-Path $RootDir "target\tauri.windows.override.json"
$Override = @{
    build = @{
        beforeBuildCommand = $null
    }
    bundle = @{
        externalBin = @("binaries/skein-daemon", "binaries/skein", "binaries/skein-agent")
    }
}
$resources = @{}
if ($WintunStaged) {
    $resources["tauri-resources/wintun.dll"] = "wintun.dll"
    if ($WintunLicenseStaged) {
        $resources["tauri-resources/wintun-LICENSE.txt"] = "wintun-LICENSE.txt"
    }
}
if ($LinuxSidecarsStaged) {
    $resources["tauri-resources/linux/skein-agent"] = "linux/skein-agent"
    $resources["tauri-resources/linux/skein-server"] = "linux/skein-server"
    $resources["tauri-resources/linux/skein-daemon"] = "linux/skein-daemon"
    $resources["tauri-resources/linux/skein"] = "linux/skein"
}
if ($resources.Count -gt 0) {
    $Override.bundle.resources = $resources
}
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $OverridePath) | Out-Null
$Override | ConvertTo-Json -Depth 10 | Set-Content -Encoding UTF8 -LiteralPath $OverridePath

$Tauri = Get-Command tauri -ErrorAction SilentlyContinue
if ($null -ne $Tauri) {
    & $Tauri.Source build --config $OverridePath --bundles "nsis,msi"
} else {
    cargo tauri build --config $OverridePath --bundles "nsis,msi"
}
if ($LASTEXITCODE -ne 0) { throw "Tauri build failed" }

$Installers = @()
$NsisDir = Join-Path $RootDir "target\release\bundle\nsis"
$MsiDir = Join-Path $RootDir "target\release\bundle\msi"
if (Test-Path -LiteralPath $NsisDir) {
    $Installers += Get-ChildItem -LiteralPath $NsisDir -File | Where-Object { $_.Extension -in ".exe", ".msi" } | ForEach-Object { $_.FullName }
}
if (Test-Path -LiteralPath $MsiDir) {
    $Installers += Get-ChildItem -LiteralPath $MsiDir -File | Where-Object { $_.Extension -eq ".msi" -and $_.Name -like "*_zh-CN.msi" } | ForEach-Object { $_.FullName }
}
if ($Installers.Count -eq 0) {
    throw "Tauri build completed but no NSIS/MSI installer was found under target\release\bundle"
}

if (-not $SkipSign) {
    $LASTEXITCODE = 0
    & (Join-Path $RootDir "scripts\sign-windows.ps1") -Paths ($Installers + $ReleaseAgentPath)
    if (-not $? -or ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0)) {
        throw "Windows signing failed"
    }
}

$Version = (Select-String -Path (Join-Path $RootDir "Cargo.toml") -Pattern '^version = "([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$PortableName = "skein-$Version-windows-x86_64"
$PortableDir = Join-Path $RootDir "target\package-windows\$PortableName"
if (Test-Path -LiteralPath $PortableDir) { Remove-Item -Recurse -Force -LiteralPath $PortableDir }
New-Item -ItemType Directory -Force -Path $PortableDir | Out-Null
foreach ($name in "skein-gui.exe", "skein-daemon.exe", "skein.exe", "skein-agent.exe", "skein-server.exe") {
    Copy-Item -Force -LiteralPath (Join-Path $RootDir "target\release\$name") -Destination $PortableDir
}
if ($WintunStaged) {
    Copy-Item -Force -LiteralPath (Join-Path $RootDir "crates\skein-gui\tauri-resources\wintun.dll") -Destination $PortableDir
    if ($WintunLicenseStaged) {
        Copy-Item -Force -LiteralPath (Join-Path $RootDir "crates\skein-gui\tauri-resources\wintun-LICENSE.txt") -Destination $PortableDir
    }
}
if ($LinuxSidecarsStaged) {
    $PortableLinuxDir = Join-Path $PortableDir "linux"
    New-Item -ItemType Directory -Force -Path $PortableLinuxDir | Out-Null
    foreach ($linuxName in $LinuxSidecarNames) {
        Copy-Item -Force -LiteralPath (Join-Path $LinuxResourceDir $linuxName) -Destination (Join-Path $PortableLinuxDir $linuxName)
    }
}
New-Item -ItemType Directory -Force -Path (Join-Path $PortableDir "scripts"), (Join-Path $PortableDir "deploy\windows") | Out-Null
Copy-Item -Force -LiteralPath (Join-Path $RootDir "scripts\install-daemon.ps1") -Destination (Join-Path $PortableDir "scripts")
Copy-Item -Force -LiteralPath (Join-Path $RootDir "deploy\windows\skein-daemon-service.xml") -Destination (Join-Path $PortableDir "deploy\windows")
Copy-Item -Force -LiteralPath (Join-Path $RootDir "README.md"), (Join-Path $RootDir "THIRD_PARTY_LICENSES.md"), (Join-Path $RootDir "sbom.cdx.json") -Destination $PortableDir
if (Test-Path -LiteralPath (Join-Path $RootDir "docs")) {
    Copy-Item -Recurse -Force -LiteralPath (Join-Path $RootDir "docs") -Destination $PortableDir
}

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$PortableZip = Join-Path $OutputDir "$PortableName.zip"
if (Test-Path -LiteralPath $PortableZip) { Remove-Item -Force -LiteralPath $PortableZip }
Compress-Archive -Path $PortableDir -DestinationPath $PortableZip

$AgentOutput = Join-Path $OutputDir "skein-agent-$Version-windows-x86_64.exe"
Copy-Item -Force -LiteralPath $ReleaseAgentPath -Destination $AgentOutput

$Produced = @($PortableZip, $AgentOutput)
foreach ($installer in $Installers) {
    $leaf = Split-Path -Leaf $installer
    $leaf = $leaf -replace '_x64-setup\.exe$', '_windows-x86_64-setup.exe'
    $leaf = $leaf -replace '_x64_zh-CN\.msi$', '_windows-x86_64_zh-CN.msi'
    $destination = Join-Path $OutputDir $leaf
    Copy-Item -Force -LiteralPath $installer -Destination $destination
    $Produced += $destination
}
$HashLines = foreach ($file in $Produced) {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Leaf $file)"
}
$HashLines | Set-Content -Encoding ASCII -LiteralPath (Join-Path $OutputDir "SHA256SUMS.txt")

Write-Host "built:"
foreach ($file in $Produced) { Write-Host "  $file" }
Write-Host "  $(Join-Path $OutputDir 'SHA256SUMS.txt')"
