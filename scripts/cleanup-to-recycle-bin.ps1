# Moves rebuildable temporary build caches and E2E scratch outputs to the Windows Recycle Bin.
# Never permanently deletes anything.
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName Microsoft.VisualBasic

$Targets = @(
    (Join-Path $env:TEMP "phone-bridge-apk-build"),
    (Join-Path $env:TEMP "pb-e2e-photos"),
    (Join-Path $env:TEMP "phone-bridge-captures")
)
if ($env:CARGO_TARGET_DIR -and (Test-Path -LiteralPath $env:CARGO_TARGET_DIR)) {
    $Targets += $env:CARGO_TARGET_DIR
}

foreach ($path in $Targets) {
    if ($path -and (Test-Path -LiteralPath $path)) {
        $item = Get-Item -LiteralPath $path
        if ($item.PSIsContainer) {
            [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory(
                $path,
                [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs,
                [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin
            )
            Write-Output "RECYCLED DIR: $path"
        } else {
            [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile(
                $path,
                [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs,
                [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin
            )
            Write-Output "RECYCLED FILE: $path"
        }
    }
}
