# Sign Windows binaries or installers with Authenticode. Configure
# SKEIN_WINDOWS_CERT_THUMBPRINT (or -Thumbprint) in a trusted signing environment.
param(
    [Parameter(Mandatory = $true)]
    [string[]]$Paths,
    [string]$Thumbprint = $env:SKEIN_WINDOWS_CERT_THUMBPRINT,
    [string]$TimestampUrl = "https://timestamp.digicert.com",
    [string]$Signtool = ""
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($Thumbprint)) {
    Write-Warning "SKEIN_WINDOWS_CERT_THUMBPRINT is not set; skipping Authenticode signing."
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Signtool)) {
    $command = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($null -ne $command) {
        $Signtool = $command.Source
    } else {
        $candidate = Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -like "*\x64\signtool.exe" } |
            Sort-Object FullName -Descending |
            Select-Object -First 1
        if ($null -eq $candidate) {
            throw "signtool.exe was not found. Install the Windows SDK or pass -Signtool."
        }
        $Signtool = $candidate.FullName
    }
}

foreach ($path in $Paths) {
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Signing target not found: $path"
    }
    & $Signtool sign /sha1 $Thumbprint /fd sha256 /tr $TimestampUrl /td sha256 $path
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed for $path with exit code $LASTEXITCODE"
    }
    & $Signtool verify /pa /v $path
    if ($LASTEXITCODE -ne 0) {
        throw "signtool verification failed for $path"
    }
}
