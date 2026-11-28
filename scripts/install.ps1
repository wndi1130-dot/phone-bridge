# Install built PhoneBridge binaries + Android APK into %LOCALAPPDATA%\PhoneBridge,
# register login autostart (HKCU\...\Run), create Desktop shortcut, and start the daemon.
param(
    [string]$TargetReleaseDir = "",
    [string]$ApkSrc = "",
    [switch]$SkipDesktopShortcut,
    [switch]$SkipAutoStart
)
$ErrorActionPreference = "Stop"

$RepoRoot   = Split-Path -Parent $PSScriptRoot
$InstallDir = Join-Path $env:LOCALAPPDATA "PhoneBridge"
$Desktop    = [Environment]::GetFolderPath("Desktop")
$SaveDir    = Join-Path $env:USERPROFILE "Pictures\PhoneBridge"

if (-not $TargetReleaseDir) {
    if ($env:CARGO_TARGET_DIR) {
        $TargetReleaseDir = Join-Path $env:CARGO_TARGET_DIR "release"
    } else {
        $TargetReleaseDir = Join-Path $RepoRoot "target\release"
    }
}
if (-not $ApkSrc) {
    $ApkSrc = Join-Path $RepoRoot "dist\PhoneBridge.apk"
}

$DaemonSrc = Join-Path $TargetReleaseDir "phone-bridge-daemon.exe"
$UiSrc     = Join-Path $TargetReleaseDir "PhoneBridge.exe"
if (-not (Test-Path -LiteralPath $DaemonSrc)) { throw "Missing daemon binary: $DaemonSrc (run 'cargo build --release' first)" }
if (-not (Test-Path -LiteralPath $UiSrc))     { throw "Missing UI binary: $UiSrc (run 'cargo build --release' first)" }

New-Item -ItemType Directory -Force -Path $InstallDir, $SaveDir | Out-Null

# 1. Stop existing daemon / UI if running
Get-Process phone-bridge-daemon -ErrorAction SilentlyContinue | ForEach-Object {
    if (Test-Path -LiteralPath "$InstallDir\phone-bridge-daemon.exe") {
        & "$InstallDir\phone-bridge-daemon.exe" --quit 2>$null
    }
}
Start-Sleep -Milliseconds 400
Get-Process phone-bridge-daemon, PhoneBridge -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 250

# 2. Copy release binaries + APK (if built) + helper scripts to AppData
Copy-Item -Force -LiteralPath $DaemonSrc -Destination "$InstallDir\phone-bridge-daemon.exe"
Copy-Item -Force -LiteralPath $UiSrc -Destination "$InstallDir\PhoneBridge.exe"
if (Test-Path -LiteralPath $ApkSrc) {
    Copy-Item -Force -LiteralPath $ApkSrc -Destination "$InstallDir\PhoneBridge.apk"
} else {
    Write-Warning "PhoneBridge.apk not found at $ApkSrc (run scripts/build-apk.ps1 to bundle Android APK)"
}
Copy-Item -Force -LiteralPath (Join-Path $PSScriptRoot "pair-usb.ps1") -Destination "$InstallDir\pair-usb.ps1"

# 3. Register daemon auto-start at Windows login
if (-not $SkipAutoStart) {
    Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "PhoneBridge" -Value "`"$InstallDir\phone-bridge-daemon.exe`""
}

# 4. Create Desktop shortcut for PhoneBridge.exe
if (-not $SkipDesktopShortcut -and $Desktop) {
    $Wsh = New-Object -ComObject WScript.Shell
    $Sc = $Wsh.CreateShortcut((Join-Path $Desktop "PhoneBridge.lnk"))
    $Sc.TargetPath = "$InstallDir\PhoneBridge.exe"
    $Sc.WorkingDirectory = $InstallDir
    $Sc.IconLocation = "$InstallDir\PhoneBridge.exe,0"
    $Sc.Description = "PhoneBridge - Ultra-light Rust Phone Sync & Photo Transfer"
    $Sc.Save()
}

# Helper: launch daemon detached into interactive session so shell job-object exit does not terminate it
function Start-Detached([string]$ExePath) {
    $null = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = "`"$ExePath`"" }
}

# 5. Start PhoneBridge daemon
Start-Detached "$InstallDir\phone-bridge-daemon.exe"
Start-Sleep -Milliseconds 900

# Verify health
$h = Invoke-RestMethod -Uri "http://127.0.0.1:47821/health" -TimeoutSec 3
Write-Output "INSTALLED OK: daemon_pid=$($h.pid) install_dir=$InstallDir"
