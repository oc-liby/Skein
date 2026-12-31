# One-click Windows administrator acceptance for the three checks that cannot
# run in a non-elevated session:
#   1. real Wintun adapter / virtual IP / route / cleanup
#   2. MSI perMachine install / uninstall
#   3. WinSW service install / start / stop / uninstall
#
# Run from an elevated PowerShell in the repository root:
#   .\scripts\verify-windows-admin.ps1
#
# The script writes a per-item PASS/FAIL/SKIP report, residual checks and all
# command output to dist\windows\windows-admin-verification.log by default.

param(
    [string]$DistDir = "",
    [string]$WinswPath = $env:WINSW_EXE,
    [string]$LogPath = "",
    [switch]$SkipWintun,
    [switch]$SkipMsi,
    [switch]$SkipWinsw,
    [switch]$KeepTemp
)

$ErrorActionPreference = "Stop"
$RootDir = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($DistDir)) {
    $DistDir = Join-Path $RootDir "dist\windows"
}
$DistDir = [System.IO.Path]::GetFullPath($DistDir)
if ([string]::IsNullOrWhiteSpace($LogPath)) {
    $LogPath = Join-Path $DistDir "windows-admin-verification.log"
}
$LogPath = [System.IO.Path]::GetFullPath($LogPath)

try {
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $LogPath) | Out-Null
    Set-Content -LiteralPath $LogPath -Value "" -Encoding UTF8
} catch {
    $LogPath = Join-Path $env:TEMP ("skein-admin-verify-" + (Get-Date -Format "yyyyMMdd-HHmmss") + ".log")
    Set-Content -LiteralPath $LogPath -Value "" -Encoding UTF8
}

$script:Results = New-Object System.Collections.Generic.List[object]

function Write-Log {
    param([string]$Message, [string]$Level = "INFO")
    $line = "[{0}] [{1}] {2}" -f (Get-Date -Format "yyyy-MM-dd HH:mm:ss"), $Level, $Message
    Add-Content -LiteralPath $LogPath -Value $line -Encoding UTF8
    Write-Host $line
}

function Add-Result {
    param([string]$Item, [string]$Status, [string]$Detail = "")
    $script:Results.Add([pscustomobject]@{ Item = $Item; Status = $Status; Detail = $Detail }) | Out-Null
    Write-Log ("RESULT {0}: {1} {2}" -f $Item, $Status, $Detail) $Status
}

function Get-Sha256 {
    param([string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [System.IO.File]::OpenRead($Path)
        try {
            return ([System.BitConverter]::ToString($sha.ComputeHash($stream))).Replace("-", "").ToLowerInvariant()
        } finally {
            $stream.Dispose()
        }
    } finally {
        $sha.Dispose()
    }
}

function Invoke-Cli {
    param([string]$Executable, [string[]]$Arguments)
    $raw = & $Executable @Arguments 2>&1
    $code = $LASTEXITCODE
    $text = (($raw | ForEach-Object { $_.ToString() }) -join "`n").Trim()
    return [pscustomobject]@{ ExitCode = $code; Text = $text }
}

function Start-HiddenProcess {
    param([string]$FilePath, [string[]]$Arguments, [string]$StdOut, [string]$StdErr)
    return Start-Process -FilePath $FilePath -ArgumentList $Arguments -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $StdOut -RedirectStandardError $StdErr
}

function Stop-ProcessSafe {
    param($Process)
    if ($null -eq $Process) { return }
    try {
        if (-not $Process.HasExited) {
            Stop-Process -Id $Process.Id -Force -ErrorAction SilentlyContinue
            [void]$Process.WaitForExit(5000)
        }
    } catch {
    }
}

function Wait-Condition {
    param([scriptblock]$Condition, [int]$TimeoutSeconds = 15, [int]$IntervalMs = 250)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    do {
        try {
            if (& $Condition) { return $true }
        } catch {
        }
        Start-Sleep -Milliseconds $IntervalMs
    } while ((Get-Date) -lt $deadline)
    return $false
}

function Get-FreeTcpPort {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try {
        return ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    } finally {
        $listener.Stop()
    }
}

function Get-FreeTcpPorts {
    param([int]$Count)
    $ports = @()
    while ($ports.Count -lt $Count) {
        $port = Get-FreeTcpPort
        if ($ports -notcontains $port) { $ports += $port }
    }
    return $ports
}

function Wait-HttpOk {
    param([string]$Url, [int]$TimeoutSeconds = 15)
    return Wait-Condition -TimeoutSeconds $TimeoutSeconds -Condition {
        $response = Invoke-WebRequest -UseBasicParsing -Uri $Url -TimeoutSec 2
        return $response.StatusCode -eq 200
    }
}

function Get-SkeinMachineUninstallEntries {
    $roots = @(
        "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*",
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*"
    )
    return Get-ItemProperty -Path $roots -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName -eq "Skein" }
}

function Get-RegistryDefaultValue {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    return (Get-ItemPropertyValue -LiteralPath $Path -Name "(default)" -ErrorAction SilentlyContinue)
}

function Invoke-SystemTool {
    param([string]$FilePath, [string[]]$Arguments)
    $id = [guid]::NewGuid().ToString("N")
    $stdout = Join-Path $TempRoot "tool-$id.out"
    $stderr = Join-Path $TempRoot "tool-$id.err"
    $process = Start-Process -FilePath $FilePath -ArgumentList $Arguments -PassThru -Wait -WindowStyle Hidden `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    $parts = @()
    foreach ($file in @($stdout, $stderr)) {
        if (Test-Path -LiteralPath $file) {
            $text = Get-Content -Raw -LiteralPath $file -ErrorAction SilentlyContinue
            if (-not [string]::IsNullOrWhiteSpace($text)) { $parts += $text.Trim() }
        }
    }
    return [pscustomobject]@{ ExitCode = $process.ExitCode; Output = ($parts -join " | ") }
}

function Invoke-RegExe {
    param([string[]]$Arguments)
    return Invoke-SystemTool -FilePath (Join-Path $env:SystemRoot "System32\reg.exe") -Arguments $Arguments
}

function Clear-VerifyTempRoot {
    param([string]$Path)
    $target = [System.IO.Path]::GetFullPath($Path)
    $allowedRoot = [System.IO.Path]::GetFullPath((Join-Path $env:ProgramData "SkeinAdminVerify"))
    if (-not $target.StartsWith($allowedRoot + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
        return $false
    }
    for ($attempt = 0; $attempt -lt 6; $attempt++) {
        if (-not (Test-Path -LiteralPath $target)) { return $true }
        try {
            Get-ChildItem -LiteralPath $target -Recurse -Force -File -ErrorAction SilentlyContinue | ForEach-Object {
                try { [System.IO.File]::Delete($_.FullName) } catch {}
            }
            Get-ChildItem -LiteralPath $target -Recurse -Force -Directory -ErrorAction SilentlyContinue |
                Sort-Object { $_.FullName.Length } -Descending | ForEach-Object {
                    try { [System.IO.Directory]::Delete($_.FullName, $false) } catch {}
                }
            if (Test-Path -LiteralPath $target) {
                try { [System.IO.Directory]::Delete($target, $false) } catch {}
            }
        } catch {}
        if (-not (Test-Path -LiteralPath $target)) { return $true }
        Start-Sleep -Milliseconds 500
    }
    return (-not (Test-Path -LiteralPath $target))
}

function Get-ProcessesByPath {
    param([string]$Path)
    $full = [System.IO.Path]::GetFullPath($Path)
    return Get-CimInstance Win32_Process -Filter "Name='skein-daemon.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -ieq $full) }
}

function Get-ItemCount {
    param($Items)
    if ($null -eq $Items) { return 0 }
    return @($Items).Count
}

function Get-DefaultRoutesSnapshot {
    $routes = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.DestinationPrefix -eq "0.0.0.0/0" } |
        ForEach-Object { "{0}|{1}|{2}" -f $_.InterfaceAlias, $_.NextHop, $_.RouteMetric } |
        Sort-Object
    return ($routes -join ";")
}

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
$isAdmin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
Write-Log ("IsAdmin={0}; user={1}; log={2}" -f $isAdmin, (whoami), $LogPath)
if (-not $isAdmin) {
    Add-Result "AdministratorCheck" "FAIL" "IsAdmin=False; run this script from an elevated PowerShell (Run as Administrator)."
    Write-Host "LOG_PATH=$LogPath"
    exit 2
}
Add-Result "AdministratorCheck" "PASS" "IsAdmin=True"

$timestamp = Get-Date -Format "yyyyMMdd-HHmmss"
$TempRoot = Join-Path $env:ProgramData ("SkeinAdminVerify\" + $timestamp)
New-Item -ItemType Directory -Force -Path $TempRoot | Out-Null
Write-Log ("temp_root={0}" -f $TempRoot)

$portableZip = Get-ChildItem -LiteralPath $DistDir -Filter "skein-*-windows-x86_64.zip" -File -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
$AppDir = $null
if ($portableZip) {
    try {
        $portableDir = Join-Path $TempRoot "portable"
        Expand-Archive -LiteralPath $portableZip.FullName -DestinationPath $portableDir -Force
        $candidate = Get-ChildItem -LiteralPath $portableDir -Directory -ErrorAction SilentlyContinue |
            Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName "skein-daemon.exe") } |
            Select-Object -First 1
        if ($candidate) { $AppDir = $candidate.FullName }
    } catch {
        Write-Log ("portable extraction failed: {0}" -f $_.Exception.Message) "ERROR"
    }
}
if ($AppDir) {
    Write-Log ("portable_app_dir={0}" -f $AppDir)
} else {
    Write-Log "portable zip with skein-daemon.exe was not found in dist directory" "ERROR"
}

function Invoke-WintunVerification {
    if ($SkipWintun) {
        Add-Result "Wintun" "SKIP" "Skipped by -SkipWintun"
        return
    }
    if (-not $AppDir) {
        Add-Result "Wintun" "FAIL" "Portable binaries are unavailable"
        return
    }
    $serverExe = Join-Path $AppDir "skein-server.exe"
    $daemonExe = Join-Path $AppDir "skein-daemon.exe"
    $skeinExe = Join-Path $AppDir "skein.exe"
    if (-not (Test-Path -LiteralPath $serverExe) -or -not (Test-Path -LiteralPath $daemonExe) -or -not (Test-Path -LiteralPath $skeinExe)) {
        Add-Result "Wintun" "FAIL" "Portable server/daemon/CLI binaries are incomplete"
        return
    }
    $existingAdapter = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
    $existingRoute = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" }
    if ($existingAdapter -or $existingRoute) {
        Add-Result "WintunPrecondition" "FAIL" "Adapter Skein or route 10.233.0.0/24 already exists; clean it before running"
        return
    }

    $defaultBefore = Get-DefaultRoutesSnapshot
    $ports = Get-FreeTcpPorts -Count 5
    $coordPort = $ports[0]
    $relayPort = $ports[1]
    $adminPort = $ports[2]
    $healthPort = $ports[3]
    $metricsPort = $ports[4]
    $networkId = "net_00000000000000000000000000000002"
    $serverData = Join-Path $TempRoot "wintun\server"
    $daemonData = Join-Path $TempRoot "wintun\daemon"
    $serverConfig = Join-Path $TempRoot "wintun\server-config.json"
    $tokenFile = Join-Path $TempRoot "wintun\token.txt"
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $serverConfig), $daemonData | Out-Null

    $serverProcess = $null
    $daemonProcess = $null
    $connected = $false
    try {
        $initArgs = @(
            "init", "--data-dir", $serverData, "--config-out", $serverConfig,
            "--network-id", $networkId, "--network-name", "admin-verify",
            "--cidr", "10.233.0.0/24", "--mtu", "1380", "--metric", "5300",
            "--listen", ("127.0.0.1:" + $coordPort),
            "--relay-listen", ("127.0.0.1:" + $relayPort),
            "--admin-listen", ("127.0.0.1:" + $adminPort),
            "--health-listen", ("127.0.0.1:" + $healthPort),
            "--metrics-listen", ("127.0.0.1:" + $metricsPort),
            "--json"
        )
        $init = Invoke-Cli -Executable $serverExe -Arguments $initArgs
        if ($init.ExitCode -ne 0) {
            Add-Result "WintunServerInit" "FAIL" ("exit={0}: {1}" -f $init.ExitCode, $init.Text)
            return
        }
        Add-Result "WintunServerInit" "PASS" ("ports coord={0} relay={1} health={2}" -f $coordPort, $relayPort, $healthPort)

        $serverProcess = Start-HiddenProcess -FilePath $serverExe `
            -Arguments @("run", "--config", $serverConfig, "--json") `
            -StdOut (Join-Path $TempRoot "wintun\server.out") -StdErr (Join-Path $TempRoot "wintun\server.err")
        if (-not (Wait-HttpOk -Url ("http://127.0.0.1:{0}/livez" -f $healthPort) -TimeoutSeconds 20)) {
            Add-Result "WintunServerStart" "FAIL" "server /livez did not become ready"
            return
        }
        Add-Result "WintunServerStart" "PASS" "server /livez ready"

        $tokenResult = Invoke-Cli -Executable $serverExe -Arguments @(
            "token", "create", "--config", $serverConfig, "--json", "--node-name", "admin-verify"
        )
        if ($tokenResult.ExitCode -ne 0) {
            Add-Result "WintunToken" "FAIL" ("exit={0}: {1}" -f $tokenResult.ExitCode, $tokenResult.Text)
            return
        }
        $tokenJson = $tokenResult.Text | ConvertFrom-Json
        if (-not $tokenJson.ok) {
            Add-Result "WintunToken" "FAIL" $tokenResult.Text
            return
        }
        [System.IO.File]::WriteAllText($tokenFile, $tokenJson.result.token, [System.Text.Encoding]::ASCII)

        $daemonProcess = Start-HiddenProcess -FilePath $daemonExe `
            -Arguments @("--data-dir", $daemonData, "--log", "info") `
            -StdOut (Join-Path $TempRoot "wintun\daemon.out") -StdErr (Join-Path $TempRoot "wintun\daemon.err")
        $healthReady = Wait-Condition -TimeoutSeconds 15 -Condition {
            $health = Invoke-Cli -Executable $skeinExe -Arguments @("--data-dir", $daemonData, "--json", "health")
            if ($health.ExitCode -ne 0) { return $false }
            $parsed = $health.Text | ConvertFrom-Json
            return ($parsed.ok -eq $true -and $parsed.result.status -eq "ok")
        }
        if (-not $healthReady) {
            Add-Result "WintunDaemonStart" "FAIL" "portable daemon IPC health did not become ready"
            return
        }

        $connectArgs = @(
            "--data-dir", $daemonData, "--json", "--timeout-ms", "60000",
            "network", "connect",
            "--network-id", $networkId,
            "--node-name", "admin-verify",
            "--coordination-url", ("quic://127.0.0.1:" + $coordPort),
            "--relay-url", ("quic://127.0.0.1:" + $relayPort),
            "--ca-file", (Join-Path $serverData "ca.crt"),
            "--token-file", $tokenFile,
            "--wait-timeout-ms", "30000",
            "--interface-name", "Skein"
        )
        $connect = Invoke-Cli -Executable $skeinExe -Arguments $connectArgs
        $connectJson = $null
        try { $connectJson = $connect.Text | ConvertFrom-Json } catch {}
        if ($connect.ExitCode -ne 0 -or (-not $connectJson) -or (-not $connectJson.ok) -or ($connectJson.result.status -ne "succeeded")) {
            Add-Result "WintunConnect" "FAIL" ("exit={0}: {1}" -f $connect.ExitCode, $connect.Text)
            return
        }
        $connected = $true
        Add-Result "WintunConnect" "PASS" ("runtime={0}" -f $connectJson.result.result.runtime)

        $adapterOk = Wait-Condition -TimeoutSeconds 10 -Condition {
            return [bool](Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue)
        }
        $adapter = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
        Add-Result "WintunAdapter" $(if ($adapterOk) { "PASS" } else { "FAIL" }) $(if ($adapter) { "name=$($adapter.Name) desc=$($adapter.InterfaceDescription) status=$($adapter.Status)" } else { "adapter Skein not found" })

        $ipOk = Wait-Condition -TimeoutSeconds 10 -Condition {
            $found = Get-NetIPAddress -InterfaceAlias "Skein" -AddressFamily IPv4 -ErrorAction SilentlyContinue |
                Where-Object { $_.IPAddress -like "10.233.0.*" }
            return [bool]$found
        }
        $ips = Get-NetIPAddress -InterfaceAlias "Skein" -AddressFamily IPv4 -ErrorAction SilentlyContinue |
            Where-Object { $_.IPAddress -like "10.233.0.*" } |
            ForEach-Object { "{0}/{1}" -f $_.IPAddress, $_.PrefixLength }
        Add-Result "WintunAddress" $(if ($ipOk) { "PASS" } else { "FAIL" }) ("ips=" + ($ips -join ","))

        $route = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue |
            Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" -and $_.InterfaceAlias -eq "Skein" }
        Add-Result "WintunRoute" $(if ($route) { "PASS" } else { "FAIL" }) $(if ($route) { "prefix=$($route.DestinationPrefix) if=$($route.InterfaceAlias) metric=$($route.RouteMetric)" } else { "route 10.233.0.0/24 via Skein not found" })

        $iface = Get-NetIPInterface -InterfaceAlias "Skein" -AddressFamily IPv4 -ErrorAction SilentlyContinue | Select-Object -First 1
        $mtuOk = $iface -and ([int]$iface.NlMtu -eq 1380)
        $metricOk = $iface -and ([int]$iface.InterfaceMetric -eq 5300)
        $routeMetricOk = $route -and ([int]$route.RouteMetric -eq 5300)
        $adapterMtu = if ($adapter) { $adapter.MtuSize } else { $null }
        Add-Result "WintunMtuMetric" $(if ($mtuOk -and $metricOk -and $routeMetricOk) { "PASS" } else { "FAIL" }) ("mtu={0} adapterMtu={1} ifaceMetric={2} routeMetric={3}" -f $iface.NlMtu, $adapterMtu, $iface.InterfaceMetric, ($route | Select-Object -First 1).RouteMetric)

        $defaultDuring = Get-DefaultRoutesSnapshot
        Add-Result "WintunDefaultRoute" $(if ($defaultDuring -eq $defaultBefore) { "PASS" } else { "FAIL" }) ("before=[{0}] during=[{1}]" -f $defaultBefore, $defaultDuring)

        $disconnect = Invoke-Cli -Executable $skeinExe -Arguments @("--data-dir", $daemonData, "--json", "network", "disconnect")
        $disconnectOk = $false
        try {
            $disconnectJson = $disconnect.Text | ConvertFrom-Json
            $disconnectOk = ($disconnect.ExitCode -eq 0 -and $disconnectJson.ok -and $disconnectJson.result.runtime -eq "disconnected")
        } catch {}
        Add-Result "WintunDisconnect" $(if ($disconnectOk) { "PASS" } else { "FAIL" }) ("exit={0}: {1}" -f $disconnect.ExitCode, $disconnect.Text)
        $connected = $false

        $cleanupOk = Wait-Condition -TimeoutSeconds 15 -Condition {
            $adapterLeft = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
            $ipLeft = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like "10.233.0.*" }
            $routeLeft = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" }
            return (-not $adapterLeft) -and (-not $ipLeft) -and (-not $routeLeft)
        }
        $adapterLeft = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
        $ipLeft = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like "10.233.0.*" }
        $routeLeft = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" }
        Add-Result "WintunCleanup" $(if ($cleanupOk) { "PASS" } else { "FAIL" }) ("adapterLeft={0} ipLeft={1} routeLeft={2}" -f [bool]$adapterLeft, [bool]$ipLeft, [bool]$routeLeft)

        $defaultAfter = Get-DefaultRoutesSnapshot
        Add-Result "WintunDefaultRouteAfterCleanup" $(if ($defaultAfter -eq $defaultBefore) { "PASS" } else { "FAIL" }) ("before=[{0}] after=[{1}]" -f $defaultBefore, $defaultAfter)
    } catch {
        Add-Result "WintunException" "FAIL" $_.Exception.Message
    } finally {
        if ($connected) {
            try { [void](Invoke-Cli -Executable $skeinExe -Arguments @("--data-dir", $daemonData, "--json", "network", "disconnect")) } catch {}
        }
        Stop-ProcessSafe $daemonProcess
        Stop-ProcessSafe $serverProcess
        [void](Wait-Condition -TimeoutSeconds 5 -Condition {
            $a = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
            $i = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like "10.233.0.*" }
            $r = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" }
            return (-not $a) -and (-not $i) -and (-not $r)
        })
        $adapterResidual = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
        $ipResidual = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like "10.233.0.*" }
        $routeResidual = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" }
        Add-Result "WintunResidualAfterStop" $(if ((-not $adapterResidual) -and (-not $ipResidual) -and (-not $routeResidual)) { "PASS" } else { "FAIL" }) ("adapter={0} ip={1} route={2}" -f [bool]$adapterResidual, [bool]$ipResidual, [bool]$routeResidual)
    }
}

function Invoke-MsiVerification {
    if ($SkipMsi) {
        Add-Result "Msi" "SKIP" "Skipped by -SkipMsi"
        return
    }
    $msi = Get-ChildItem -LiteralPath $DistDir -Filter "Skein_*_windows-x86_64_zh-CN.msi" -File -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $msi) {
        Add-Result "Msi" "FAIL" "MSI installer not found in dist directory"
        return
    }
    $installDir = Join-Path $env:ProgramFiles "Skein"
    if ((Test-Path -LiteralPath $installDir) -or (Get-SkeinMachineUninstallEntries)) {
        Add-Result "MsiPrecondition" "FAIL" "C:\Program Files\Skein or a machine-wide Skein MSI is already installed; uninstall it before running"
        return
    }
    $legacyKey = "HKCU:\Software\Skein\Skein"
    $legacyKeyNative = "HKCU\Software\Skein\Skein"
    $legacyBackup = Join-Path $TempRoot "hkcu-software-skein.reg"
    $legacyExisted = Test-Path -LiteralPath $legacyKey
    $legacyDefault = if ($legacyExisted) { Get-RegistryDefaultValue -Path $legacyKey } else { $null }
    $legacyBackedUp = $false
    $installed = $false
    try {
        if ($legacyExisted) {
            $export = Invoke-RegExe -Arguments @("export", $legacyKeyNative, ('"{0}"' -f $legacyBackup), "/y")
            if ($export.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $legacyBackup)) {
                Add-Result "MsiRegistryIsolation" "FAIL" ("backup {0} failed (exit={1}): {2}" -f $legacyKey, $export.ExitCode, $export.Output)
                return
            }
            Remove-Item -LiteralPath $legacyKey -Recurse -Force
            if (Test-Path -LiteralPath $legacyKey) {
                Add-Result "MsiRegistryIsolation" "FAIL" ("could not temporarily remove {0}" -f $legacyKey)
                return
            }
            $legacyBackedUp = $true
            Write-Log ("backed up and temporarily removed {0} (default={1}); backup={2}" -f $legacyKey, $legacyDefault, $legacyBackup)
        } else {
            Write-Log ("{0} not present before MSI verification; testing with clean perMachine defaults" -f $legacyKey)
        }

        $installLog = Join-Path $TempRoot "msi-install.log"
        $install = Start-Process -FilePath "msiexec.exe" -ArgumentList @(
            "/i", ('"{0}"' -f $msi.FullName), "/qn", "/norestart", "/L*v", ('"{0}"' -f $installLog)
        ) -PassThru -Wait
        $installOk = ($install.ExitCode -eq 0 -or $install.ExitCode -eq 3010)
        Add-Result "MsiInstall" $(if ($installOk) { "PASS" } else { "FAIL" }) ("exit={0}; log={1}" -f $install.ExitCode, $installLog)
        if (-not $installOk) { return }
        $installed = $true

        $required = @("skein-gui.exe", "skein-daemon.exe", "skein.exe", "wintun.dll", "wintun-LICENSE.txt")
        $missing = @()
        foreach ($name in $required) {
            if (-not (Test-Path -LiteralPath (Join-Path $installDir $name))) { $missing += $name }
        }
        Add-Result "MsiFiles" $(if ($missing.Count -eq 0) { "PASS" } else { "FAIL" }) $(if ($missing.Count -eq 0) { "all payload files present under $installDir" } else { "missing: " + ($missing -join ",") })

        $entries = Get-SkeinMachineUninstallEntries
        $registryOk = [bool]($entries | Where-Object { $_.DisplayVersion -eq "0.1.2" -and $_.InstallLocation -like "*Program Files*" })
        Add-Result "MsiRegistry" $(if ($registryOk) { "PASS" } else { "FAIL" }) ("entries=" + (($entries | ForEach-Object { $_.DisplayName + "@" + $_.DisplayVersion + "@" + $_.InstallLocation }) -join "; "))

        $uninstallLog = Join-Path $TempRoot "msi-uninstall.log"
        $uninstall = Start-Process -FilePath "msiexec.exe" -ArgumentList @(
            "/x", ('"{0}"' -f $msi.FullName), "/qn", "/norestart", "/L*v", ('"{0}"' -f $uninstallLog)
        ) -PassThru -Wait
        $uninstallOk = ($uninstall.ExitCode -eq 0 -or $uninstall.ExitCode -eq 3010)
        $installed = $false
        Add-Result "MsiUninstall" $(if ($uninstallOk) { "PASS" } else { "FAIL" }) ("exit={0}; log={1}" -f $uninstall.ExitCode, $uninstallLog)

        $residualOk = Wait-Condition -TimeoutSeconds 15 -Condition {
            return (-not (Test-Path -LiteralPath $installDir)) -and (-not (Get-SkeinMachineUninstallEntries))
        }
        Add-Result "MsiResidual" $(if ($residualOk) { "PASS" } else { "FAIL" }) ("installDirExists={0} machineUninstallEntries={1}" -f (Test-Path -LiteralPath $installDir), [bool](Get-SkeinMachineUninstallEntries))
    } catch {
        Add-Result "MsiException" "FAIL" $_.Exception.Message
        if ($installed) {
            try {
                [void](Start-Process -FilePath "msiexec.exe" -ArgumentList @("/x", ('"{0}"' -f $msi.FullName), "/qn", "/norestart") -PassThru -Wait)
            } catch {}
        }
    } finally {
        try {
            if ($legacyBackedUp -and (Test-Path -LiteralPath $legacyBackup)) {
                if (Test-Path -LiteralPath $legacyKey) {
                    Remove-Item -LiteralPath $legacyKey -Recurse -Force -ErrorAction SilentlyContinue
                }
                $import = Invoke-RegExe -Arguments @("import", ('"{0}"' -f $legacyBackup))
                $restoredDefault = Get-RegistryDefaultValue -Path $legacyKey
                $restored = ($import.ExitCode -eq 0) -and (Test-Path -LiteralPath $legacyKey) -and ($restoredDefault -eq $legacyDefault)
                if ($restored) {
                    Write-Log ("restored {0} (default={1})" -f $legacyKey, $restoredDefault)
                } else {
                    Add-Result "MsiRegistryRestore" "FAIL" ("restore {0} failed (exit={1}, default={2}): {3}" -f $legacyKey, $import.ExitCode, $restoredDefault, $import.Output)
                }
            } elseif (-not $legacyExisted -and (Test-Path -LiteralPath $legacyKey)) {
                Remove-Item -LiteralPath $legacyKey -Recurse -Force -ErrorAction SilentlyContinue
            }
        } catch {
            Add-Result "MsiRegistryRestore" "FAIL" ("restore threw: " + $_.Exception.Message)
        }
    }
}

function Invoke-WinswVerification {
    if ($SkipWinsw) {
        Add-Result "WinSW" "SKIP" "Skipped by -SkipWinsw"
        return
    }
    if (-not $AppDir) {
        Add-Result "WinSW" "FAIL" "Portable binaries are unavailable"
        return
    }
    $daemonExe = Join-Path $AppDir "skein-daemon.exe"
    $installScript = Join-Path $RootDir "scripts\install-daemon.ps1"
    if (-not (Test-Path -LiteralPath $installScript)) {
        Add-Result "WinSW" "FAIL" "scripts\install-daemon.ps1 not found"
        return
    }
    if (Get-Service -Name "SkeinDaemon" -ErrorAction SilentlyContinue) {
        Add-Result "WinSWPrecondition" "FAIL" "Service SkeinDaemon already exists; uninstall it before running"
        return
    }

    $winswExe = $WinswPath
    if ([string]::IsNullOrWhiteSpace($winswExe) -or -not (Test-Path -LiteralPath $winswExe)) {
        $winswExe = Join-Path $TempRoot "WinSW.NET462.exe"
        $winswUrl = "https://github.com/winsw/winsw/releases/download/v2.15.0/WinSW.NET462.exe"
        $winswSha = "ebe20e08107b2bb0b27125d22aee432018b1a55f33fb2f4d9acc678328d0515b"
        try {
            $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
            if ($curl) {
                & $curl.Source -sS -L --retry 2 --connect-timeout 20 --max-time 240 -o $winswExe $winswUrl
                if ($LASTEXITCODE -ne 0) { throw "curl exit $LASTEXITCODE" }
            } else {
                Invoke-WebRequest -UseBasicParsing -Uri $winswUrl -OutFile $winswExe
            }
            $actualSha = Get-Sha256 -Path $winswExe
            if ($actualSha -ne $winswSha) {
                throw ("WinSW SHA-256 mismatch: expected {0}, got {1}" -f $winswSha, $actualSha)
            }
            Write-Log ("downloaded and verified WinSW v2.15.0 NET462 at {0}" -f $winswExe)
        } catch {
            Add-Result "WinSWDownload" "FAIL" ("could not obtain verified WinSW (pass -WinswPath): " + $_.Exception.Message)
            return
        }
    } else {
        Write-Log ("using WinSW: {0}" -f $winswExe)
    }

    $netRelease = (Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full" -ErrorAction SilentlyContinue).Release
    if (-not $netRelease -or [int]$netRelease -lt 394802) {
        Add-Result "WinSWPrerequisite" "FAIL" ("WinSW.NET462 requires .NET Framework 4.6.2+; Release={0}" -f $netRelease)
        return
    }

    $installDir = Join-Path $TempRoot "winsw\install"
    $dataDir = Join-Path $TempRoot "winsw\data"
    $logDir = Join-Path $TempRoot "winsw\logs"
    $serviceExe = Join-Path $installDir "skein-daemon-service.exe"
    $serviceXml = [System.IO.Path]::ChangeExtension($serviceExe, ".xml")
    try {
        $installOutput = & $installScript -Action install -WinswPath $winswExe -SkeinDaemonPath $daemonExe `
            -InstallDir $installDir -DataDir $dataDir -LogDir $logDir 2>&1 | ForEach-Object { $_.ToString() }
        $installExit = $LASTEXITCODE
        Write-Log ("WinSW install output: " + ($installOutput -join " | "))
        if ($installExit -ne 0) {
            Add-Result "WinSWInstall" "FAIL" ("exit={0}: {1}" -f $installExit, ($installOutput -join " | "))
            return
        }
        Add-Result "WinSWInstall" "PASS" ("installed service via {0}" -f $winswExe)

        $configPresent = Test-Path -LiteralPath $serviceXml
        Add-Result "WinSWConfig" $(if ($configPresent) { "PASS" } else { "FAIL" }) ("config={0}" -f $serviceXml)

        $running = Wait-Condition -TimeoutSeconds 20 -Condition {
            $service = Get-Service -Name "SkeinDaemon" -ErrorAction SilentlyContinue
            return ($service -and $service.Status -eq "Running")
        }
        $serviceNow = Get-Service -Name "SkeinDaemon" -ErrorAction SilentlyContinue
        Add-Result "WinSWServiceRunning" $(if ($running) { "PASS" } else { "FAIL" }) $(if ($serviceNow) { "status=$($serviceNow.Status)" } else { "service SkeinDaemon missing" })

        $processes = Get-ProcessesByPath -Path $daemonExe
        $dbExists = Test-Path -LiteralPath (Join-Path $dataDir "skein.db")
        $tokenExists = Test-Path -LiteralPath (Join-Path $dataDir "run\ipc.token")
        $daemonStarted = [bool]$processes -and $dbExists -and $tokenExists
        Add-Result "WinSWDaemonStarted" $(if ($daemonStarted) { "PASS" } else { "FAIL" }) ("processCount={0} db={1} token={2}" -f (Get-ItemCount $processes), $dbExists, $tokenExists)

        $statusOutput = & $installScript -Action status -InstallDir $installDir -SkeinDaemonPath $daemonExe `
            -DataDir $dataDir -LogDir $logDir 2>&1 | ForEach-Object { $_.ToString() }
        $statusExit = $LASTEXITCODE
        $statusText = ($statusOutput -join " | ").Trim()
        Write-Log ("WinSW status output: " + $statusText + " (exit=" + $statusExit + ")")
        $statusOk = ($statusExit -eq 0) -and ($statusText -notmatch "Stopped") -and ($statusText -match "SkeinDaemon|Running|running|Started")
        Add-Result "WinSWStatus" $(if ($statusOk) { "PASS" } else { "FAIL" }) ("exit={0}: {1}" -f $statusExit, $statusText)

        $uninstallOutput = & $installScript -Action uninstall -InstallDir $installDir -SkeinDaemonPath $daemonExe `
            -DataDir $dataDir -LogDir $logDir 2>&1 | ForEach-Object { $_.ToString() }
        $uninstallExit = $LASTEXITCODE
        Write-Log ("WinSW uninstall output: " + ($uninstallOutput -join " | "))
        Add-Result "WinSWUninstall" $(if ($uninstallExit -eq 0) { "PASS" } else { "FAIL" }) ("exit={0}: {1}" -f $uninstallExit, ($uninstallOutput -join " | "))

        $residualOk = Wait-Condition -TimeoutSeconds 20 -Condition {
            $svc = Get-Service -Name "SkeinDaemon" -ErrorAction SilentlyContinue
            $procs = Get-ProcessesByPath -Path $daemonExe
            $files = @($serviceExe, $serviceXml) | Where-Object { Test-Path -LiteralPath $_ }
            return (-not $svc) -and (-not $procs) -and (@($files).Count -eq 0)
        }
        $svcLeft = Get-Service -Name "SkeinDaemon" -ErrorAction SilentlyContinue
        $procsLeft = Get-ProcessesByPath -Path $daemonExe
        $filesLeft = @(@($serviceExe, $serviceXml) | Where-Object { Test-Path -LiteralPath $_ })
        Add-Result "WinSWResidual" $(if ($residualOk -and $filesLeft.Count -eq 0) { "PASS" } else { "FAIL" }) ("serviceExists={0} daemonProcessCount={1} leftoverFiles={2}" -f [bool]$svcLeft, (Get-ItemCount $procsLeft), ($filesLeft -join ","))
    } catch {
        Add-Result "WinSWException" "FAIL" $_.Exception.Message
        try {
            & $installScript -Action uninstall -InstallDir $installDir -SkeinDaemonPath $daemonExe -DataDir $dataDir -LogDir $logDir 2>&1 | Out-Null
        } catch {}
    }
}

try {
    Invoke-WintunVerification
    Invoke-MsiVerification
    Invoke-WinswVerification

    $adapterFinal = Get-NetAdapter -IncludeHidden -Name "Skein" -ErrorAction SilentlyContinue
    $ipFinal = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like "10.233.0.*" }
    $routeFinal = Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -eq "10.233.0.0/24" }
    Add-Result "GlobalWintunResidual" $(if ((-not $adapterFinal) -and (-not $ipFinal) -and (-not $routeFinal)) { "PASS" } else { "FAIL" }) ("adapter={0} ip={1} route={2}" -f [bool]$adapterFinal, [bool]$ipFinal, [bool]$routeFinal)

    $programFilesSkein = Join-Path $env:ProgramFiles "Skein"
    $msiEntries = Get-SkeinMachineUninstallEntries
    Add-Result "GlobalMsiResidual" $(if ((-not (Test-Path -LiteralPath $programFilesSkein)) -and (-not $msiEntries)) { "PASS" } else { "FAIL" }) ("programFiles={0} entries={1}" -f (Test-Path -LiteralPath $programFilesSkein), [bool]$msiEntries)

    $serviceFinal = Get-Service -Name "SkeinDaemon" -ErrorAction SilentlyContinue
    if ($AppDir) {
        $daemonFinal = Get-ProcessesByPath -Path (Join-Path $AppDir "skein-daemon.exe")
    } else {
        $daemonFinal = @()
    }
    Add-Result "GlobalServiceResidual" $(if ((-not $serviceFinal) -and (-not $daemonFinal)) { "PASS" } else { "FAIL" }) ("service={0} daemonProcesses={1}" -f [bool]$serviceFinal, (Get-ItemCount $daemonFinal))
} catch {
    Add-Result "GlobalException" "FAIL" $_.Exception.Message
} finally {
    $preFail = @($script:Results | Where-Object { $_.Status -eq "FAIL" }).Count
    $preSkip = @($script:Results | Where-Object { $_.Status -eq "SKIP" }).Count
    if ($preFail -eq 0 -and $preSkip -eq 0 -and -not $KeepTemp) {
        if (-not (Clear-VerifyTempRoot -Path $TempRoot)) {
            Add-Result "TempCleanup" "FAIL" ("could not remove temporary verification directory {0}" -f $TempRoot)
        }
    }
    $failCount = @($script:Results | Where-Object { $_.Status -eq "FAIL" }).Count
    $skipCount = @($script:Results | Where-Object { $_.Status -eq "SKIP" }).Count
    $passCount = @($script:Results | Where-Object { $_.Status -eq "PASS" }).Count
    $overall = if ($failCount -gt 0) { "FAIL" } elseif ($skipCount -gt 0) { "INCOMPLETE" } else { "PASS" }
    Write-Log ("SUMMARY: overall={0} pass={1} fail={2} skip={3}" -f $overall, $passCount, $failCount, $skipCount) $(if ($overall -eq "PASS") { "PASS" } else { "FAIL" })
    foreach ($line in ($script:Results | Format-Table -AutoSize | Out-String -Width 240) -split "`r?`n") {
        if ($line.Trim().Length -gt 0) { Write-Log $line }
    }
    if ($overall -eq "PASS" -and -not $KeepTemp) {
        Write-Log ("temp_root={0} cleaned on PASS (use -KeepTemp to retain)" -f $TempRoot)
    } else {
        Write-Log ("temp_root={0} retained for inspection" -f $TempRoot)
    }
    Write-Host ("LOG_PATH=" + $LogPath)
    Write-Host ("OVERALL=" + $overall)
    if ($overall -eq "PASS") { exit 0 } else { exit 1 }
}
