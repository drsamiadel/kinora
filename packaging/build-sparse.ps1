<#
.SYNOPSIS
  Build (and sign) Kinora's sparse package for the Windows 11 first-level context menu.

.DESCRIPTION
  Developer helper. Kinora builds, signs and registers the same package by itself when the user
  turns on "Show Kinora in the new Windows 11 menu" (kinora-explorer, module `modern`), so end
  users never need this script or the Windows SDK. Use it to check the manifest with the SDK
  tools, or to produce a signed .msix by hand.

  Build the binaries first (kinora_shellext.dll must sit next to kinora.exe):
      cargo build --release -p kinora -p kinora-shellext

  The package holds only AppxManifest.xml and the logos. kinora.exe and kinora_shellext.dll stay
  in their folder, which is given as the external location when the package is added:
      Add-AppxPackage -Path <msix> -ExternalLocation <folder of kinora.exe>
  Windows only accepts the package when its signing certificate is trusted on this machine
  (LocalMachine\TrustedPeople), which Kinora's installer arranges after asking the user.

.PARAMETER Out
  Output .msix. Default: <target dir>\release\Kinora.ShellExtension.msix.

.PARAMETER NoSign
  Only pack (no signing).

.PARAMETER CertName
  Subject (CN) of the signing certificate in CurrentUser\My. Default "Kinora Local" (the one
  Kinora creates); it must match the manifest Publisher "CN=Kinora Local".

.PARAMETER Sdk
  Windows SDK bin folder holding makeappx.exe and signtool.exe.
#>
param(
  [string]$Out,
  [switch]$NoSign,
  [string]$CertName = "Kinora Local",
  [string]$Sdk = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64",
  [ValidateSet("x64", "arm64")][string]$Arch = "x64"
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$here = $PSScriptRoot

$makeappx = Join-Path $Sdk "makeappx.exe"
$signtool = Join-Path $Sdk "signtool.exe"
if (-not (Test-Path $makeappx)) { throw "makeappx.exe not found in $Sdk (install the Windows SDK or pass -Sdk)" }

# Version from the workspace (x.y.z -> x.y.z.0; pre-release suffixes dropped).
$cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargo -notmatch '(?ms)\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw "no workspace version in Cargo.toml" }
$parts = @(($Matches[1] -replace '[-+].*$', '').Split('.') | ForEach-Object { [int]$_ })
while ($parts.Count -lt 4) { $parts += 0 }
$version = ($parts[0..3] -join '.')

# CLSIDs from the one source of truth (crates/kinora-shellext/src/ids.rs).
$ids = Get-Content (Join-Path $root "crates\kinora-shellext\src\ids.rs") -Raw
function Get-Clsid([string]$name) {
  if ($ids -notmatch "pub const ${name}: u128 = 0x([0-9a-fA-F_]+);") { throw "$name not found in ids.rs" }
  $h = ($Matches[1] -replace '_', '').ToUpper().PadLeft(32, '0')
  return "{0}-{1}-{2}-{3}-{4}" -f $h.Substring(0, 8), $h.Substring(8, 4), $h.Substring(12, 4), $h.Substring(16, 4), $h.Substring(20, 12)
}
$clsidItems = Get-Clsid "CLSID_ITEMS"
$clsidBackground = Get-Clsid "CLSID_BACKGROUND"

if (-not $Out) {
  $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
  $Out = Join-Path $target "release\Kinora.ShellExtension.msix"
}
New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null

# Stage: manifest + logos.
$stage = Join-Path ([IO.Path]::GetTempPath()) ("kinora-sparse-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force (Join-Path $stage "Assets") | Out-Null
try {
  Copy-Item (Join-Path $here "Assets\*.png") (Join-Path $stage "Assets")
  $manifest = (Get-Content (Join-Path $here "AppxManifest.xml") -Raw -Encoding UTF8).
    Replace("{{NAME}}", "Kinora.ShellExtension").
    Replace("{{PUBLISHER}}", "CN=$CertName").
    Replace("{{VERSION}}", $version).
    Replace("{{ARCH}}", $Arch).
    Replace("{{CLSID_ITEMS}}", $clsidItems).
    Replace("{{CLSID_BACKGROUND}}", $clsidBackground).
    Replace("{{DLL}}", "kinora_shellext.dll").
    Replace("{{EXE}}", "kinora.exe")
  [IO.File]::WriteAllText((Join-Path $stage "AppxManifest.xml"), $manifest, (New-Object Text.UTF8Encoding $false))

  # /nv: no semantic validation (the exe and DLL are external content, not in the package).
  & $makeappx pack /d $stage /p $Out /nv /o
  if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($LASTEXITCODE)" }

  if (-not $NoSign) {
    if (-not (Test-Path $signtool)) { throw "signtool.exe not found in $Sdk" }
    & $signtool sign /fd SHA256 /s My /n $CertName $Out
    if ($LASTEXITCODE -ne 0) { throw "signtool failed ($LASTEXITCODE): is the '$CertName' certificate in CurrentUser\My? Turn the option on in Kinora once, or create it with New-SelfSignedCertificate." }
  }
}
finally {
  Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}

Write-Host "Package: $Out (version $version, $Arch)"
Write-Host "Install (certificate must be trusted): Add-AppxPackage -Path `"$Out`" -ExternalLocation `"<folder of kinora.exe>`""
