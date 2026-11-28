# Registers Windows Explorer "Send To" & per-user right-click context menu for PhoneBridge (PC -> Phone).
# Idempotent and reversible (HKCU + user SendTo only; no admin privileges required).
$ErrorActionPreference = "Stop"

$installDir = Join-Path $env:LOCALAPPDATA "PhoneBridge"
$daemonExe  = Join-Path $installDir "phone-bridge-daemon.exe"
$uiExe      = Join-Path $installDir "PhoneBridge.exe"

if (-not (Test-Path -LiteralPath $daemonExe)) {
    throw "Missing installed daemon: $daemonExe"
}

# Build Korean display labels safely via Unicode code points (PS 5.1 codepage-proof)
$lblSendTo = "PhoneBridge (" + ([string]::new([char[]]@(0xD734,0xB300,0xD3F0,0xC73C,0xB85C,0x0020,0xBCF4,0xB0B4,0xAE30))) + ")"
$lblCtx    = "PhoneBridge" + ([string]::new([char[]]@(0xB85C,0x0020,0xBCF4,0xB0B4,0xAE30,0x0020,0x0028,0xD734,0xB300,0xD3F0,0x0029)))

# 1. Windows Explorer SendTo shortcut (supports multi-select files in a single call!)
$sendToDir = Join-Path $env:APPDATA "Microsoft\Windows\SendTo"
New-Item -ItemType Directory -Force -Path $sendToDir | Out-Null
$lnkPath = Join-Path $sendToDir "$lblSendTo.lnk"
$wsh = New-Object -ComObject WScript.Shell
$sc = $wsh.CreateShortcut($lnkPath)
$sc.TargetPath = $daemonExe
$sc.Arguments = "--send-file"
$sc.WorkingDirectory = $installDir
$sc.Description = $lblSendTo
if (Test-Path -LiteralPath $uiExe) {
    $sc.IconLocation = "$uiExe,0"
}
$sc.Save()
Write-Output "REGISTERED SENDTO: $lnkPath"

# 2. Per-user Explorer right-click menu for any file (HKCU\Software\Classes\*\shell\PhoneBridgeSend)
$regBase = "HKCU:\Software\Classes\*\shell\PhoneBridgeSend"
$regCmd  = Join-Path $regBase "command"
New-Item -Path $regCmd -Force | Out-Null
Set-ItemProperty -Path $regBase -Name "(default)" -Value $lblCtx
if (Test-Path -LiteralPath $uiExe) {
    Set-ItemProperty -Path $regBase -Name "Icon" -Value "`"$uiExe`",0"
}
Set-ItemProperty -Path $regCmd -Name "(default)" -Value "`"$daemonExe`" --send-file `"%1`""
Write-Output "REGISTERED CONTEXT MENU: $regBase"
