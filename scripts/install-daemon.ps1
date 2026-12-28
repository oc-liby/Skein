# Install, uninstall, or inspect the Skein daemon as a regular Windows service
# using WinSW (https://github.com/winsw/winsw). This is a standard local
# service wrapper, not a C2 or hidden persistence mechanism.
param(
    [ValidateSet("install", "uninstall", "status")]
    [string]$Action = "install",
    [string]$WinswPath = $env:WINSW_EXE,
    [string]$SkeinDaemonPath = "",
    [string]$InstallDir = "$env:ProgramFiles\Skein",
    [string]$DataDir = "$env:ProgramData\Skein\Daemon",
    [string]$LogDir = "$env:ProgramData\Skein\Logs",
    [switch]$NoStart,
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
$RootDir = Split-Path -Parent $PSScriptRoot
$TemplatePath = Join-Path $RootDir "deploy\windows\skein-daemon-service.xml"
$ServiceExe = Join-Path $InstallDir "skein-daemon-service.exe"
$ServiceConfig = [System.IO.Path]::ChangeExtension($ServiceExe, ".xml")

if ([string]::IsNullOrWhiteSpace($SkeinDaemonPath)) {
    $SkeinDaemonPath = Join-Path $InstallDir "skein-daemon.exe"
}

if ($Action -eq "install" -and [string]::IsNullOrWhiteSpace($WinswPath)) {
    throw "WinSW is required. Download WinSW v2, verify its SHA-256, and pass -WinswPath or set WINSW_EXE."
}

switch ($Action) {
    "install" {
        if (-not (Test-Path -LiteralPath $SkeinDaemonPath)) {
            throw "skein-daemon executable not found: $SkeinDaemonPath"
        }
        if (-not (Test-Path -LiteralPath $WinswPath)) {
            throw "WinSW executable not found: $WinswPath"
        }
        if (-not (Test-Path -LiteralPath $TemplatePath)) {
            throw "Service template not found: $TemplatePath"
        }
        $xml = Get-Content -Raw -LiteralPath $TemplatePath
        $xml = $xml.Replace("@@SKEIN_DAEMON_EXE@@", $SkeinDaemonPath)
        $xml = $xml.Replace("@@DATA_DIR@@", $DataDir)
        $xml = $xml.Replace("@@INSTALL_DIR@@", $InstallDir)
        $xml = $xml.Replace("@@LOG_DIR@@", $LogDir)
        if ($DryRun) {
            Write-Host "dry-run: would install service files to $InstallDir"
            Write-Host $xml
            exit 0
        }
        New-Item -ItemType Directory -Force -Path $InstallDir, $DataDir, $LogDir | Out-Null
        Copy-Item -Force -LiteralPath $WinswPath -Destination $ServiceExe
        Set-Content -Encoding UTF8 -LiteralPath $ServiceConfig -Value $xml
        & $ServiceExe install
        if ($LASTEXITCODE -ne 0) { throw "WinSW install failed with exit code $LASTEXITCODE" }
        if (-not $NoStart) {
            & $ServiceExe start
            if ($LASTEXITCODE -ne 0) { throw "WinSW start failed with exit code $LASTEXITCODE" }
        }
        Write-Host "installed SkeinDaemon (data directory: $DataDir)"
    }
    "uninstall" {
        if ($DryRun) {
            Write-Host "dry-run: would stop and remove SkeinDaemon"
            exit 0
        }
        if (Test-Path -LiteralPath $ServiceExe) {
            & $ServiceExe stop | Out-Null
            & $ServiceExe uninstall | Out-Null
        } else {
            sc.exe stop SkeinDaemon | Out-Null
            sc.exe delete SkeinDaemon | Out-Null
        }
        for ($attempt = 0; $attempt -lt 20; $attempt++) {
            Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $ServiceExe, $ServiceConfig
            if ((-not (Test-Path -LiteralPath $ServiceExe)) -and (-not (Test-Path -LiteralPath $ServiceConfig))) {
                break
            }
            Start-Sleep -Milliseconds 250
        }
        $leftovers = @(@($ServiceExe, $ServiceConfig) | Where-Object { Test-Path -LiteralPath $_ })
        if ($leftovers.Count -gt 0) {
            throw ("failed to remove WinSW service files: " + ($leftovers -join ", "))
        }
        Write-Host "removed SkeinDaemon (data and logs are preserved)"
    }
    "status" {
        if (Test-Path -LiteralPath $ServiceExe) {
            & $ServiceExe status
            exit $LASTEXITCODE
        } else {
            sc.exe query SkeinDaemon
            exit $LASTEXITCODE
        }
    }
}
