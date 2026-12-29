# Download the official Wintun runtime, verify the pinned release and DLL
# SHA-256 hashes, and stage wintun.dll plus its license for Windows packaging.
param(
    [string]$OutDir = (Join-Path $PSScriptRoot "..\crates\skein-gui\tauri-resources"),
    [switch]$Force
)

$ErrorActionPreference = "Stop"
$Version = "0.14.1"
$Uri = "https://www.wintun.net/builds/wintun-$Version.zip"
$ZipSha256 = "07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51"
$DllSha256 = "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce"

$OutDir = [System.IO.Path]::GetFullPath($OutDir)
$DllPath = Join-Path $OutDir "wintun.dll"
$LicensePath = Join-Path $OutDir "wintun-LICENSE.txt"

if ((Test-Path -LiteralPath $DllPath) -and (-not $Force)) {
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $DllPath).Hash.ToLowerInvariant()
    if ($actual -ne $DllSha256) {
        throw "Existing wintun.dll failed SHA-256 verification. Pass -Force to re-download."
    }
    Write-Host "Using verified existing $DllPath"
    exit 0
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("skein-wintun-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null
try {
    $ZipPath = Join-Path $TempDir "wintun-$Version.zip"
    Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $ZipPath
    $zipHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $ZipPath).Hash.ToLowerInvariant()
    if ($zipHash -ne $ZipSha256) {
        throw "Wintun archive SHA-256 mismatch: expected $ZipSha256, got $zipHash"
    }
    Expand-Archive -LiteralPath $ZipPath -DestinationPath $TempDir -Force
    $DownloadedDll = Join-Path $TempDir "wintun\bin\amd64\wintun.dll"
    if (-not (Test-Path -LiteralPath $DownloadedDll)) {
        throw "Wintun archive did not contain wintun\bin\amd64\wintun.dll"
    }
    $dllHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $DownloadedDll).Hash.ToLowerInvariant()
    if ($dllHash -ne $DllSha256) {
        throw "Wintun DLL SHA-256 mismatch: expected $DllSha256, got $dllHash"
    }
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    Copy-Item -Force -LiteralPath $DownloadedDll -Destination $DllPath
    $DownloadedLicense = Join-Path $TempDir "wintun\LICENSE.txt"
    if (Test-Path -LiteralPath $DownloadedLicense) {
        Copy-Item -Force -LiteralPath $DownloadedLicense -Destination $LicensePath
    }
    Write-Host "Verified and staged Wintun $Version at $DllPath"
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue -LiteralPath $TempDir
}
exit 0
