# Builds the two release packages from dist\Kinora (kinora.exe, lang\, bin\ with FFmpeg,
# LICENSE, COPYRIGHT):
#   dist\Kinora.zip         full package for new installs (with FFmpeg)
#   dist\Kinora-update.zip  what Kinora's updater downloads (everything except bin\)
# Upload both to the GitHub release.
param([string]$Dist = (Join-Path $PSScriptRoot "..\dist"))
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$Dist = [IO.Path]::GetFullPath($Dist)
$app = Join-Path $Dist "Kinora"
if (-not (Test-Path (Join-Path $app "kinora.exe"))) { throw "kinora.exe is missing in $app" }

$full = Join-Path $Dist "Kinora.zip"
Remove-Item $full -ErrorAction SilentlyContinue
[IO.Compression.ZipFile]::CreateFromDirectory($app, $full, [IO.Compression.CompressionLevel]::Optimal, $true)

$upd = Join-Path $Dist "Kinora-update.zip"
Remove-Item $upd -ErrorAction SilentlyContinue
$zip = [IO.Compression.ZipFile]::Open($upd, [IO.Compression.ZipArchiveMode]::Create)
try {
    Get-ChildItem $app -Recurse -File | Where-Object { $_.FullName.Substring($app.Length + 1) -notlike "bin\*" } | ForEach-Object {
        $rel = "Kinora/" + $_.FullName.Substring($app.Length + 1).Replace('\', '/')
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $_.FullName, $rel, [IO.Compression.CompressionLevel]::Optimal)
    }
} finally { $zip.Dispose() }

foreach ($f in $full, $upd) { "{0}  {1:N1} MB" -f (Split-Path $f -Leaf), ((Get-Item $f).Length / 1MB) }
