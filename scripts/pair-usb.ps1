# 1-Click USB Setup for any Android phone (installs PhoneBridge.apk, grants permissions, pairs & connects)
param(
    [string]$Serial = ""
)
$ErrorActionPreference = "Stop"

$InstallDir = "$env:LOCALAPPDATA\PhoneBridge"
$TokenPath = "$InstallDir\api.token"
$DaemonExe = "$InstallDir\phone-bridge-daemon.exe"

# Ensure daemon is running
$healthy = $false
try {
    $r = Invoke-RestMethod -Uri "http://127.0.0.1:47821/health" -TimeoutSec 1
    if ($r.ok) { $healthy = $true }
} catch {}

if (-not $healthy) {
    if (-not (Test-Path $DaemonExe)) { throw "Daemon not found at $DaemonExe" }
    Start-Process -FilePath $DaemonExe -WindowStyle Hidden
    Start-Sleep -Milliseconds 600
}

$Token = (Get-Content -LiteralPath $TokenPath -Raw).Trim()
$Headers = @{ "X-PB-Token" = $Token }

$Body = if ($Serial) { @{ serial = $Serial } | ConvertTo-Json } else { "{}" }
$Res = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:47821/api/usb/setup" -Headers $Headers -ContentType "application/json" -Body $Body -TimeoutSec 60
Write-Output "OK: $($Res.message)"
