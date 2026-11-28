# Build zero-dependency native Android APK using Android SDK CLI tools (aapt2 + javac + d8 + zipalign + apksigner).
# Signing credentials are supplied via parameters or environment variables (never hardcoded):
#   $env:PB_KEYSTORE_PATH  (default: $env:LOCALAPPDATA\PhoneBridge\phonebridge-release.jks)
#   $env:PB_KEYSTORE_PASS  (required)
#   $env:PB_KEY_PASS       (default: same as PB_KEYSTORE_PASS)
#   $env:PB_KEY_ALIAS      (default: phonebridge)
param(
    [string]$Sdk = $(if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }),
    [string]$BuildToolsVersion = "35.0.0",
    [string]$CompileSdk = "35",
    [string]$JavaBin = $(if ($env:JAVA_HOME) { Join-Path $env:JAVA_HOME "bin" } else { Split-Path -Parent (Get-Command javac.exe -ErrorAction Stop).Source }),
    [string]$Keystore = $(if ($env:PB_KEYSTORE_PATH) { $env:PB_KEYSTORE_PATH } else { Join-Path $env:LOCALAPPDATA "PhoneBridge\phonebridge-release.jks" }),
    [string]$KeyAlias = $(if ($env:PB_KEY_ALIAS) { $env:PB_KEY_ALIAS } else { "phonebridge" }),
    [string]$KeystorePass = $env:PB_KEYSTORE_PASS,
    [string]$KeyPass = $(if ($env:PB_KEY_PASS) { $env:PB_KEY_PASS } else { $env:PB_KEYSTORE_PASS }),
    [string]$Work = (Join-Path $env:TEMP "phone-bridge-apk-build")
)
$ErrorActionPreference = "Stop"

if (-not $KeystorePass) {
    throw "Missing signing password. Set `$env:PB_KEYSTORE_PASS (or pass -KeystorePass) before running build-apk.ps1."
}
if (-not $KeyPass) { $KeyPass = $KeystorePass }

$RepoRoot   = Split-Path -Parent $PSScriptRoot
$Root       = Join-Path $RepoRoot "android"
$DistDir    = Join-Path $RepoRoot "dist"
$BuildTools = Join-Path $Sdk "build-tools\$BuildToolsVersion"
$AndroidJar = Join-Path $Sdk "platforms\android-$CompileSdk\android.jar"
$KeystoreDir = Split-Path -Parent $Keystore

if (-not (Test-Path -LiteralPath $AndroidJar)) {
    throw "Android platform jar not found: $AndroidJar (install Android SDK Platform $CompileSdk)"
}
if (-not (Test-Path -LiteralPath (Join-Path $BuildTools "aapt2.exe"))) {
    throw "Android Build Tools $BuildToolsVersion not found under $BuildTools"
}

New-Item -ItemType Directory -Force -Path $Work, "$Work\res-flat", "$Work\gen", "$Work\classes", "$Work\dex", $DistDir, $KeystoreDir | Out-Null

# 1. Create persistent signing keystore once (so APK updates preserve permissions/data)
if (-not (Test-Path -LiteralPath $Keystore)) {
    & (Join-Path $JavaBin "keytool.exe") -genkeypair -v `
        -keystore $Keystore `
        -storepass $KeystorePass `
        -keypass $KeyPass `
        -alias $KeyAlias `
        -keyalg RSA -keysize 2048 -validity 10000 `
        -dname "CN=PhoneBridge,O=Local,C=US"
    if ($LASTEXITCODE -ne 0) { throw "keytool failed" }
}

# Stage resources/manifest into $Work so aapt2 succeeds even when the repo path contains non-ASCII characters.
$StageAndroid = Join-Path $Work "android-stage"
if (Test-Path -LiteralPath $StageAndroid) { Remove-Item -LiteralPath $StageAndroid -Recurse -Force }
Copy-Item -LiteralPath $Root -Destination $StageAndroid -Recurse -Force

# 2. Compile resources with aapt2
& (Join-Path $BuildTools "aapt2.exe") compile --dir "$StageAndroid\res" -o "$Work\res.zip"
if ($LASTEXITCODE -ne 0) { throw "aapt2 compile failed" }

# 3. Link resources + generate R.java + base APK
& (Join-Path $BuildTools "aapt2.exe") link `
    -I $AndroidJar `
    --manifest "$StageAndroid\AndroidManifest.xml" `
    --java "$Work\gen" `
    -o "$Work\unaligned.apk" `
    "$Work\res.zip"
if ($LASTEXITCODE -ne 0) { throw "aapt2 link failed" }

# 4. Compile Java sources (target 11 bytecode for d8)
$JavaFiles = @(Get-ChildItem -Recurse -Path "$StageAndroid\src", "$Work\gen" -Filter "*.java" | ForEach-Object { $_.FullName })
& (Join-Path $JavaBin "javac.exe") --release 11 -encoding UTF-8 -classpath $AndroidJar -d "$Work\classes" @JavaFiles
if ($LASTEXITCODE -ne 0) { throw "javac failed" }

# 5. Convert .class -> classes.dex with d8
$ClassFiles = @(Get-ChildItem -Recurse -Path "$Work\classes" -Filter "*.class" | ForEach-Object { $_.FullName })
& (Join-Path $BuildTools "d8.bat") --min-api 26 --lib $AndroidJar --output "$Work\dex" @ClassFiles
if ($LASTEXITCODE -ne 0) { throw "d8 failed" }

# 6. Inject classes.dex into APK zip
Add-Type -AssemblyName System.IO.Compression.FileSystem
$Zip = [System.IO.Compression.ZipFile]::Open("$Work\unaligned.apk", 'Update')
try {
    $existing = $Zip.GetEntry("classes.dex")
    if ($existing) { $existing.Delete() }
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($Zip, "$Work\dex\classes.dex", "classes.dex", [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
} finally {
    $Zip.Dispose()
}

# 7. Align & Sign APK
& (Join-Path $BuildTools "zipalign.exe") -f -p 4 "$Work\unaligned.apk" "$Work\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }

& (Join-Path $BuildTools "apksigner.bat") sign `
    --ks $Keystore `
    --ks-key-alias $KeyAlias `
    --ks-pass "pass:$KeystorePass" `
    --key-pass "pass:$KeyPass" `
    --out "$DistDir\PhoneBridge.apk" `
    "$Work\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "apksigner failed" }

$sz = (Get-Item -LiteralPath "$DistDir\PhoneBridge.apk").Length
Write-Output "SUCCESS: Built $DistDir\PhoneBridge.apk ($([math]::Round($sz/1KB, 1)) KB)"
