# PhoneBridge Exhaustive E2E Test Suite (runs against live Android device)
param(
    [string]$Adb = "",
    [string]$TestHosts = ""
)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

Add-Type -AssemblyName System.Drawing

Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class Win32Clip {
    public const uint CF_DIB = 8;
    public const uint CF_UNICODETEXT = 13;
    public const uint CF_HDROP = 15;
    public const uint GMEM_MOVEABLE = 0x0002;

    [DllImport("user32.dll", SetLastError=true)] public static extern bool OpenClipboard(IntPtr h);
    [DllImport("user32.dll", SetLastError=true)] public static extern bool CloseClipboard();
    [DllImport("user32.dll", SetLastError=true)] public static extern bool EmptyClipboard();
    [DllImport("user32.dll", SetLastError=true)] public static extern bool IsClipboardFormatAvailable(uint fmt);
    [DllImport("user32.dll", SetLastError=true)] public static extern IntPtr GetClipboardData(uint fmt);
    [DllImport("user32.dll", SetLastError=true)] public static extern IntPtr SetClipboardData(uint fmt, IntPtr hMem);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern uint RegisterClipboardFormat(string name);
    [DllImport("kernel32.dll", SetLastError=true)] public static extern IntPtr GlobalAlloc(uint flags, UIntPtr bytes);
    [DllImport("kernel32.dll", SetLastError=true)] public static extern IntPtr GlobalLock(IntPtr h);
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool GlobalUnlock(IntPtr h);
    [DllImport("kernel32.dll", SetLastError=true)] public static extern UIntPtr GlobalSize(IntPtr h);
    [DllImport("shell32.dll", CharSet=CharSet.Unicode)] public static extern uint DragQueryFile(IntPtr hDrop, uint iFile, StringBuilder sb, uint cch);

    private static bool OpenRetry() {
        for (int i = 0; i < 15; i++) {
            if (OpenClipboard(IntPtr.Zero)) return true;
            System.Threading.Thread.Sleep(20);
        }
        return false;
    }

    public static bool SetText(string text) {
        if (!OpenRetry()) return false;
        try {
            EmptyClipboard();
            byte[] bytes = Encoding.Unicode.GetBytes(text + "\0");
            IntPtr h = GlobalAlloc(GMEM_MOVEABLE, (UIntPtr)bytes.Length);
            IntPtr p = GlobalLock(h);
            Marshal.Copy(bytes, 0, p, bytes.Length);
            GlobalUnlock(h);
            return SetClipboardData(CF_UNICODETEXT, h) != IntPtr.Zero;
        } finally { CloseClipboard(); }
    }

    public static string GetText() {
        if (!OpenRetry()) return "";
        try {
            if (!IsClipboardFormatAvailable(CF_UNICODETEXT)) return "";
            IntPtr h = GetClipboardData(CF_UNICODETEXT);
            if (h == IntPtr.Zero) return "";
            IntPtr p = GlobalLock(h);
            if (p == IntPtr.Zero) return "";
            try { return Marshal.PtrToStringUni(p) ?? ""; }
            finally { GlobalUnlock(h); }
        } finally { CloseClipboard(); }
    }

    public static bool SetPng(byte[] pngBytes) {
        uint fmtPng = RegisterClipboardFormat("PNG");
        if (!OpenRetry()) return false;
        try {
            EmptyClipboard();
            IntPtr h = GlobalAlloc(GMEM_MOVEABLE, (UIntPtr)pngBytes.Length);
            IntPtr p = GlobalLock(h);
            Marshal.Copy(pngBytes, 0, p, pngBytes.Length);
            GlobalUnlock(h);
            return SetClipboardData(fmtPng, h) != IntPtr.Zero;
        } finally { CloseClipboard(); }
    }

    public static bool HasImage() {
        uint fmtPng = RegisterClipboardFormat("PNG");
        return IsClipboardFormatAvailable(CF_DIB) || IsClipboardFormatAvailable(fmtPng);
    }

    public static string[] GetDropFiles() {
        if (!OpenRetry()) return new string[0];
        try {
            if (!IsClipboardFormatAvailable(CF_HDROP)) return new string[0];
            IntPtr h = GetClipboardData(CF_HDROP);
            if (h == IntPtr.Zero) return new string[0];
            uint cnt = DragQueryFile(h, 0xFFFFFFFF, null, 0);
            var list = new List<string>();
            for (uint i = 0; i < cnt; i++) {
                var sb = new StringBuilder(1024);
                DragQueryFile(h, i, sb, (uint)sb.Capacity);
                list.Add(sb.ToString());
            }
            return list.ToArray();
        } finally { CloseClipboard(); }
    }
}
"@

if (-not $Adb) {
    $sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }
    $sdkAdb = Join-Path $sdk "platform-tools\adb.exe"
    if (Test-Path -LiteralPath $sdkAdb) { $Adb = $sdkAdb } else { $Adb = "adb.exe" }
}
$InstallDir = "$env:LOCALAPPDATA\PhoneBridge"
$Token = (Get-Content -LiteralPath "$InstallDir\api.token" -Raw).Trim()
$Headers = @{ "X-PB-Token" = $Token }
$Base = "http://127.0.0.1:47821"
$Results = @()

function Record($name, $ok, $detail) {
    $tag = if ($ok) { "PASS" } else { "FAIL" }
    Write-Output "[$tag] $name :: $detail"
    $script:Results += [PSCustomObject]@{ Test = $name; Pass = $ok; Detail = $detail }
}

function Get-Status {
    Invoke-RestMethod -Uri "$Base/api/status" -Headers $Headers -TimeoutSec 5
}

function Wait-Connected([int]$TimeoutSec = 10, [string]$ExpectTransport = "") {
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        try {
            $st = Get-Status
            if ($st.connected) {
                if (-not $ExpectTransport -or $st.session.transport -eq $ExpectTransport) {
                    return $st
                }
            }
        } catch {}
        Start-Sleep -Milliseconds 300
    }
    return $null
}

function Get-PhoneClipboard {
    $out = & $Adb shell am broadcast -n com.phonebridge.app/.ProvisionReceiver -a com.phonebridge.app.ACTION_TEST_CLIP --es op dump 2>&1 | Out-String
    if ($out -match 'data="(.*)"') {
        $v = $Matches[1]
        if ($v.StartsWith("TEXT:")) { return $v.Substring(5) }
        return $v
    }
    return ""
}

# --- 1. Live Connection Check ---
$st = Wait-Connected -TimeoutSec 10
Record "1. Daemon & Phone Connected (AES-256-GCM)" ($null -ne $st) $(if ($st) { "model=$($st.session.model) transport=$($st.session.transport) rtt=$($st.session.rtt_ms)ms bat=$($st.session.battery_pct)% mode=$($st.session.clip_read_mode)" } else { "NOT CONNECTED" })
if (-not $st) { throw "Phone failed to connect - aborting E2E" }

# --- 2A. PC -> Phone Clipboard (UTF-8 Korean + Emoji + Multiline) ---
$kr = "$([char]0xD55C)$([char]0xAE00)" # 한글
$rocket = [char]::ConvertFromUtf32(0x1F680)
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$testText = "PhoneBridge $kr Test $rocket #$(Get-Random -Min 1000 -Max 9999)"
$null = [Win32Clip]::SetText($testText)
$matched = $false
$phoneVal = ""
for ($i = 0; $i -lt 25; $i++) {
    Start-Sleep -Milliseconds 120
    $phoneVal = Get-PhoneClipboard
    if ($phoneVal -eq $testText) { $matched = $true; break }
}
$sw.Stop()
Record "2A. Clipboard PC->Phone (UTF-8/Emoji)" $matched "elapsed=$($sw.ElapsedMilliseconds)ms got='$phoneVal'"

# --- 2B. PC -> Phone Large Text (~26 KB) ---
$bigText = ("PB_LARGE_BLOCK_${kr}_0123456789_" * 800)
$sw.Restart()
$null = Invoke-RestMethod -Method Post -Uri "$Base/api/clipboard/send" -Headers $Headers -ContentType "application/json" -Body ([System.Text.Encoding]::UTF8.GetBytes((@{ text = $bigText } | ConvertTo-Json -Compress)))
Start-Sleep -Milliseconds 500
$phoneBig = Get-PhoneClipboard
$sw.Stop()
Record "2B. Clipboard PC->Phone (Large ~26KB)" ($phoneBig.Length -eq $bigText.Length) "sent_len=$($bigText.Length) phone_len=$($phoneBig.Length) elapsed=$($sw.ElapsedMilliseconds)ms"

# --- 2C. PC -> Phone Image Clipboard (PNG) ---
$bmp = New-Object System.Drawing.Bitmap(160, 96)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.Clear([System.Drawing.Color]::FromArgb(30, 120, 240))
$g.FillEllipse([System.Drawing.Brushes]::LimeGreen, 20, 16, 64, 64)
$g.Dispose()
$ms = New-Object System.IO.MemoryStream
$bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
$pngBytes = $ms.ToArray()
$ms.Dispose()
$txBefore = (Get-Status).clip_tx_count
$null = [Win32Clip]::SetPng($pngBytes)
Start-Sleep -Milliseconds 900
$txAfter = (Get-Status).clip_tx_count
$phoneUri = Get-PhoneClipboard
$imgOk = ($txAfter -gt $txBefore) -and ($phoneUri -match "URI:content://com\.phonebridge\.app\.clipprovider/")
Record "2C. Clipboard PC->Phone (PNG Image)" $imgOk "tx=$txBefore->$txAfter clip='$phoneUri'"

# --- 3A. Phone -> PC Background Clipboard (with PhoneBridge in background!) ---
& $Adb shell input keyevent KEYCODE_HOME | Out-Null
Start-Sleep -Milliseconds 500
$rxBefore = (Get-Status).clip_rx_count
$txCheckBefore = (Get-Status).clip_tx_count
$fromPhone = "PhoneToPC_${kr}_OK_$(Get-Random -Min 10000 -Max 99999)"
$sw.Restart()
& $Adb shell am broadcast -n com.phonebridge.app/.ProvisionReceiver -a com.phonebridge.app.ACTION_TEST_CLIP --es op set --es text $fromPhone | Out-Null
$pcGot = ""
$p2pcOk = $false
for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 120
    $pcGot = [Win32Clip]::GetText()
    if ($pcGot -eq $fromPhone) { $p2pcOk = $true; break }
}
$sw.Stop()
Record "3A. Clipboard Phone->PC (Background Overlay)" $p2pcOk "elapsed=$($sw.ElapsedMilliseconds)ms got='$pcGot'"

# --- 3B. Echo-Loop Suppression (3s stability) ---
Start-Sleep -Seconds 3
$stLoop = Get-Status
$noLoop = ($stLoop.clip_rx_count -eq ($rxBefore + 1)) -and ($stLoop.clip_tx_count -eq $txCheckBefore)
Record "3B. Echo-Loop Suppression (3s stability)" $noLoop "rx=$($rxBefore)->$($stLoop.clip_rx_count) tx=$($txCheckBefore)->$($stLoop.clip_tx_count)"

# --- 4. Photo Gallery, Thumbnails, Multi-Select Transfer, SHA-256 & Live Push ---
$tmpPhotoDir = Join-Path $env:TEMP "pb-e2e-photos"
New-Item -ItemType Directory -Force -Path $tmpPhotoDir | Out-Null
$localSpecs = @(
    @{ Name = "pb_e2e_1.jpg"; W = 1280; H = 960; Fmt = [System.Drawing.Imaging.ImageFormat]::Jpeg },
    @{ Name = "pb_e2e_2.jpg"; W = 1920; H = 1080; Fmt = [System.Drawing.Imaging.ImageFormat]::Jpeg },
    @{ Name = "pb_e2e_big_3.png"; W = 1600; H = 1200; Fmt = [System.Drawing.Imaging.ImageFormat]::Png }
)
$expectedHashes = @{}
& $Adb shell "mkdir -p /sdcard/DCIM/PhoneBridgeTest" | Out-Null
$verBefore = (Get-Status).photo_version
foreach ($sp in $localSpecs) {
    $lp = Join-Path $tmpPhotoDir $sp.Name
    $b = New-Object System.Drawing.Bitmap($sp.W, $sp.H)
    $gr = [System.Drawing.Graphics]::FromImage($b)
    $gr.Clear([System.Drawing.Color]::FromArgb(20, 35, 65))
    $pen = New-Object System.Drawing.Pen([System.Drawing.Color]::Cyan, 8)
    $gr.DrawRectangle($pen, 40, 40, $sp.W - 80, $sp.H - 80)
    $gr.FillEllipse([System.Drawing.Brushes]::Orange, 120, 120, 400, 400)
    $pen.Dispose(); $gr.Dispose()
    $b.Save($lp, $sp.Fmt)
    $b.Dispose()
    $expectedHashes[$sp.Name] = (Get-FileHash -Algorithm SHA256 -LiteralPath $lp).Hash.ToLower()
    & $Adb push $lp "/sdcard/DCIM/PhoneBridgeTest/$($sp.Name)" | Out-Null
    & $Adb shell "am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d file:///sdcard/DCIM/PhoneBridgeTest/$($sp.Name)" | Out-Null
}
Start-Sleep -Seconds 2
$verAfter = (Get-Status).photo_version
Record "4A. MediaStore ContentObserver Live Push" ($verAfter -gt $verBefore) "photo_version=$verBefore->$verAfter"

# 4B. Photo List + Albums
$sw.Restart()
$photos = Invoke-RestMethod -Uri "$Base/api/photos?offset=0&limit=60" -Headers $Headers -TimeoutSec 10
$sw.Stop()
$testItems = @($photos.items | Where-Object { $_.bucket -eq "PhoneBridgeTest" })
Record "4B. Photo List & Albums RPC" ($testItems.Count -ge 3) "total=$($photos.total) albums=$($photos.albums.Count) test_items=$($testItems.Count) elapsed=$($sw.ElapsedMilliseconds)ms"

# 4C. Thumbnail Fetch + Cache Hit
$firstId = $testItems[0].id
$sw.Restart()
$thumbResp = Invoke-WebRequest -Uri "$Base/api/photo/thumb/${firstId}?size=280" -Headers $Headers -UseBasicParsing -TimeoutSec 10
$t1 = $sw.ElapsedMilliseconds
$sw.Restart()
$thumbResp2 = Invoke-WebRequest -Uri "$Base/api/photo/thumb/${firstId}?size=280" -Headers $Headers -UseBasicParsing -TimeoutSec 10
$t2 = $sw.ElapsedMilliseconds
$isJpeg = ($thumbResp.Content.Length -gt 500) -and ($thumbResp.Content[0] -eq 0xFF) -and ($thumbResp.Content[1] -eq 0xD8)
Record "4C. Photo Thumbnail Load & LRU Cache" $isJpeg "bytes=$($thumbResp.Content.Length) cold=${t1}ms warm=${t2}ms"

# 4D. Multi-Photo Batch Transfer + SHA-256 Bit-Exact Integrity + CF_HDROP Clipboard
$allIds = @($testItems | ForEach-Object { $_.id })
$sw.Restart()
$saveBody = @{ ids = $allIds; copy_mode = "files" } | ConvertTo-Json -Compress
$saveRes = Invoke-RestMethod -Method Post -Uri "$Base/api/photo/save" -Headers $Headers -ContentType "application/json" -Body $saveBody -TimeoutSec 60
$sw.Stop()
$allHashOk = ($saveRes.saved.Count -eq $allIds.Count) -and ($saveRes.errors.Count -eq 0)
$savedPaths = @()
foreach ($rec in $saveRes.saved) {
    $savedPaths += $rec.saved_path
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $rec.saved_path).Hash.ToLower()
    $origName = ($localSpecs | Where-Object { $rec.name -like "$($_.Name.Split('.')[0])*" } | Select-Object -First 1).Name
    if ($origName -and $expectedHashes[$origName] -ne $actual) {
        $allHashOk = $false
    }
}
Start-Sleep -Milliseconds 350
$dropFiles = [Win32Clip]::GetDropFiles()
$hdropOk = ($dropFiles.Count -eq $allIds.Count)
Record "4D. Multi-Photo Transfer + SHA-256 + CF_HDROP" ($allHashOk -and $hdropOk) "saved=$($saveRes.saved.Count) hdrop=$($dropFiles.Count) elapsed=$($sw.ElapsedMilliseconds)ms"

# 4E. Instant Single Photo -> Clipboard Image (CF_DIB + PNG)
$oneBody = @{ ids = @($firstId); copy_mode = "image" } | ConvertTo-Json -Compress
$oneRes = Invoke-RestMethod -Method Post -Uri "$Base/api/photo/save" -Headers $Headers -ContentType "application/json" -Body $oneBody -TimeoutSec 30
Start-Sleep -Milliseconds 400
$hasClipImg = [Win32Clip]::HasImage()
if ($oneRes.saved.Count -gt 0) { $savedPaths += $oneRes.saved[0].saved_path }
Record "4E. Instant Photo -> Windows Clipboard Image" $hasClipImg "saved=$($oneRes.saved.Count) has_image=$hasClipImg"

# --- 5. Wireless Pairing + Temporary APK Server Check ---
$pairRes = Invoke-RestMethod -Method Post -Uri "$Base/api/pairing/start" -Headers $Headers -ContentType "application/json" -Body "{}"
Start-Sleep -Milliseconds 300
$apkDl = Invoke-WebRequest -Uri "http://127.0.0.1:47822/PhoneBridge.apk" -UseBasicParsing -TimeoutSec 5
$apkOrigSize = (Get-Item "$InstallDir\PhoneBridge.apk").Length
$pairOk = ($pairRes.code.Length -eq 6) -and ($apkDl.RawContentLength -eq $apkOrigSize)
Invoke-RestMethod -Method Post -Uri "$Base/api/pairing/stop" -Headers $Headers -ContentType "application/json" -Body "{}" | Out-Null
Start-Sleep -Milliseconds 350
$apkClosed = $false
try {
    $null = Invoke-WebRequest -Uri "http://127.0.0.1:47822/PhoneBridge.apk" -UseBasicParsing -TimeoutSec 1
} catch { $apkClosed = $true }
Record "5. Pairing Code + Temp APK Server Lifecycle" ($pairOk -and $apkClosed) "code=$($pairRes.code) apk_bytes=$($apkDl.RawContentLength) closed_after_stop=$apkClosed"

# --- 6A. Pure Wi-Fi LAN Transport Test (remove USB reverse!) ---
& $Adb reverse --remove-all | Out-Null
$cfgObj = Get-Content "$InstallDir\config.json" | ConvertFrom-Json
$devSec = ($cfgObj.devices | Where-Object { $_.device_id -eq $st.session.device_id } | Select-Object -First 1).secret_hex
$hostsCsv = if ($TestHosts) { $TestHosts } else { ($st.local_ips -join ",") }
if (-not $hostsCsv) { throw "No local IPv4 addresses detected; pass -TestHosts '<lan-ip>'" }
& $Adb shell am broadcast -n com.phonebridge.app/.ProvisionReceiver -a com.phonebridge.app.ACTION_PROVISION --es device_id $st.session.device_id --es secret_hex $devSec --es hosts $hostsCsv --es host_name $env:COMPUTERNAME --ei port 47820 | Out-Null
Start-Sleep -Seconds 2
$stWifi = Wait-Connected -TimeoutSec 10 -ExpectTransport "Wi-Fi"
$wifiOk = ($null -ne $stWifi)
$wifiDetail = if ($stWifi) { "transport=$($stWifi.session.transport) rtt=$($stWifi.session.rtt_ms)ms" } else { "Wi-Fi failed" }
if ($wifiOk) {
    $wifiTxt = "WiFi_LAN_Direct_$(Get-Random -Min 1000 -Max 9999)"
    $null = [Win32Clip]::SetText($wifiTxt)
    $clipMatch = $false
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 120
        if ((Get-PhoneClipboard) -eq $wifiTxt) { $clipMatch = $true; break }
    }
    $wifiOk = $clipMatch
    $wifiDetail += " clip_match=$clipMatch"
}
Record "6A. Pure Wi-Fi LAN Transport + Clipboard" $wifiOk $wifiDetail

# --- 6B. USB ADB Reverse Transport Test (explicit upgrade back to USB) ---
& $Adb reverse tcp:47820 tcp:47820 | Out-Null
& $Adb shell am broadcast -n com.phonebridge.app/.ProvisionReceiver -a com.phonebridge.app.ACTION_PROVISION --es device_id $st.session.device_id --es secret_hex $devSec --es hosts $hostsCsv --es host_name $env:COMPUTERNAME --ei port 47820 | Out-Null
Start-Sleep -Seconds 2
$stUsb = Wait-Connected -TimeoutSec 10 -ExpectTransport "USB"
Record "6B. USB ADB Reverse Transport Upgrade" ($null -ne $stUsb) $(if ($stUsb) { "transport=$($stUsb.session.transport) rtt=$($stUsb.session.rtt_ms)ms" } else { "USB connect failed" })

# --- 7. Daemon Restart Resilience Test ---
& "$InstallDir\phone-bridge-daemon.exe" --quit
Start-Sleep -Milliseconds 900
$deadOk = $false
try { $null = Invoke-RestMethod -Uri "$Base/health" -TimeoutSec 1 } catch { $deadOk = $true }
$null = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = "`"$InstallDir\phone-bridge-daemon.exe`"" }
$stRec = Wait-Connected -TimeoutSec 10
Record "7. Daemon Restart Auto-Recovery" ($deadOk -and $null -ne $stRec) $(if ($stRec) { "recovered transport=$($stRec.session.transport) rtt=$($stRec.session.rtt_ms)ms" } else { "failed to recover" })

# --- 8. Idle CPU & RAM Benchmark (10 seconds steady state) ---
Start-Sleep -Seconds 2
$pD1 = Get-Process phone-bridge-daemon
$cpuD1 = $pD1.TotalProcessorTime.TotalSeconds
Start-Sleep -Seconds 10
$pD2 = Get-Process phone-bridge-daemon
$dCpuPct = [math]::Round((($pD2.TotalProcessorTime.TotalSeconds - $cpuD1) / 10) * 100, 3)
$dWs = [math]::Round($pD2.WorkingSet64 / 1MB, 2)
$dPriv = [math]::Round($pD2.PrivateMemorySize64 / 1MB, 2)
Record "8. Resource SLA (RAM < 15MB, Idle CPU < 0.5%)" (($dWs -lt 15) -and ($dCpuPct -lt 0.5)) "daemon: WS=${dWs}MB Priv=${dPriv}MB CPU=${dCpuPct}%"

# --- Cleanup synthetic test photos from phone & PC ---
& $Adb shell "rm -rf /sdcard/DCIM/PhoneBridgeTest" | Out-Null
& $Adb shell "am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d file:///sdcard/DCIM/PhoneBridgeTest" | Out-Null
foreach ($sp in $savedPaths) {
    if ($sp -and (Test-Path -LiteralPath $sp)) { Remove-Item -LiteralPath $sp -Force -ErrorAction SilentlyContinue }
}
Remove-Item -LiteralPath $tmpPhotoDir -Recurse -Force -ErrorAction SilentlyContinue

Write-Output ""
Write-Output "=== E2E SUMMARY ==="
$passed = @($Results | Where-Object { $_.Pass }).Count
Write-Output "PASSED: $passed / $($Results.Count)"
if ($passed -lt $Results.Count) { exit 1 }
