# Capture PerMonitorV2 DPI-aware verification screenshots of PhoneBridge desktop UI.
param(
    [string]$OutDir = (Join-Path $env:TEMP "phone-bridge-captures"),
    [string]$UiExe = (Join-Path $env:LOCALAPPDATA "PhoneBridge\PhoneBridge.exe")
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Win32Cap3 {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr dpiContext);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")]
    public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")]
    public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")]
    public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr h, uint msg, IntPtr wp, IntPtr lp);
}
"@

# Enable PerMonitorV2 DPI awareness so GetWindowRect & CopyFromScreen use true physical pixels
[void][Win32Cap3]::SetProcessDpiAwarenessContext([IntPtr](-4))

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$Log = Join-Path $OutDir "cap.log"
"START" | Set-Content $Log

if (-not (Test-Path -LiteralPath $UiExe)) {
    throw "PhoneBridge.exe not found at $UiExe"
}

Start-Process -FilePath $UiExe -WindowStyle Normal
$uiHwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 150
    $uiHwnd = [Win32Cap3]::FindWindow("PhoneBridgeMainWindow", $null)
    if ($uiHwnd -ne [IntPtr]::Zero) { break }
}
"PhoneBridgeHwnd=$uiHwnd" | Add-Content $Log
if ($uiHwnd -ne [IntPtr]::Zero) {
    [void][Win32Cap3]::ShowWindow($uiHwnd, 5)
    [void][Win32Cap3]::SetForegroundWindow($uiHwnd)
    Start-Sleep -Seconds 2
    $r = New-Object Win32Cap3+RECT
    [void][Win32Cap3]::GetWindowRect($uiHwnd, [ref]$r)
    $cr = New-Object Win32Cap3+RECT
    [void][Win32Cap3]::GetClientRect($uiHwnd, [ref]$cr)
    $w = $r.Right - $r.Left
    $h = $r.Bottom - $r.Top
    if ($w -gt 0 -and $h -gt 0) {
        $bmp = New-Object System.Drawing.Bitmap($w, $h)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $hdc = $g.GetHdc()
        [void][Win32Cap3]::PrintWindow($uiHwnd, $hdc, 2)
        $g.ReleaseHdc($hdc)
        $g.Dispose()
        $bmp.Save((Join-Path $OutDir "verify_ui_main.png"), [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        "SAVED verify_ui_main.png (${w}x${h}) client=$($cr.Right)x$($cr.Bottom)" | Add-Content $Log
    }

    # Click pairing button in top-right of client header
    $scale = [Math]::Max(1.0, $cr.Right / 1044.0)
    $cx = [int]($cr.Right - (70 * $scale))
    $cy = [int](28 * $scale)
    $lp = [IntPtr](($cy -shl 16) -bor ($cx -band 0xFFFF))
    [void][Win32Cap3]::PostMessage($uiHwnd, 0x0202, [IntPtr]::Zero, $lp)
    Start-Sleep -Seconds 1
    $bmp2 = New-Object System.Drawing.Bitmap($w, $h)
    $g2 = [System.Drawing.Graphics]::FromImage($bmp2)
    $hdc2 = $g2.GetHdc()
    [void][Win32Cap3]::PrintWindow($uiHwnd, $hdc2, 2)
    $g2.ReleaseHdc($hdc2)
    $g2.Dispose()
    $bmp2.Save((Join-Path $OutDir "verify_ui_pair.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp2.Dispose()
    "SAVED verify_ui_pair.png" | Add-Content $Log

    # Close pairing mode & UI window cleanly
    [void][Win32Cap3]::PostMessage($uiHwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
}
"DONE" | Add-Content $Log
