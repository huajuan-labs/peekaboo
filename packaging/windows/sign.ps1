# Authenticode signing for the Windows release binaries (UXH-01).
#
# Signs every Peekaboo executable with signtool so SmartScreen no longer warns
# on first run. Requires an Authenticode certificate (.pfx): an EV certificate
# establishes SmartScreen reputation immediately, an OV certificate must
# accumulate downloads first (see docs/DISTRIBUTION.md).
#
# Usage (CI passes a temporary .pfx decoded from secrets):
#   packaging/windows/sign.ps1 `
#     -CertificatePath peekaboo-signing.pfx `
#     -CertificatePassword $env:WINDOWS_CERT_PASSWORD `
#     -Targets @("dist/Peekaboo/peekaboo.exe", ...)
# Environment variables:
#   PEEKABOO_TIMESTAMP_URL (default http://timestamp.digicert.com)
#   PEEKABOO_CERT_SHA1     select a certificate already in the store instead of -CertificatePath
[CmdletBinding()]
param(
  [Parameter(Mandatory = $false)] [string]$CertificatePath,
  [Parameter(Mandatory = $false)] [string]$CertificatePassword,
  [Parameter(Mandatory = $true)]  [string[]]$Targets
)

$ErrorActionPreference = "Stop"

if (-not $CertificatePath -and -not $env:PEEKABOO_CERT_SHA1) {
  throw "Provide -CertificatePath (a .pfx file) or set PEEKABOO_CERT_SHA1 to a store certificate thumbprint"
}
if ($CertificatePath -and -not (Test-Path $CertificatePath)) {
  throw "Signing certificate not found: $CertificatePath"
}

# Locate signtool from the Windows SDK installed on GitHub runners / dev boxes.
$signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
  Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
if (-not $signtool) { throw "signtool.exe not found; install the Windows SDK" }

$timestamp = if ($env:PEEKABOO_TIMESTAMP_URL) { $env:PEEKABOO_TIMESTAMP_URL } else { "http://timestamp.digicert.com" }
$common = @("/tr", $timestamp, "/td", "sha256", "/fd", "sha256")

foreach ($target in $Targets) {
  if (-not (Test-Path $target)) { throw "Missing binary to sign: $target" }
  if ($CertificatePath) {
    & $signtool sign /f $CertificatePath /p $CertificatePassword @common $target
  } else {
    & $signtool sign /sha1 $env:PEEKABOO_CERT_SHA1 @common $target
  }
  if ($LASTEXITCODE -ne 0) { throw "signtool sign failed for $target (exit $LASTEXITCODE)" }
}

# Verify every signature with the default Authenticode policy.
foreach ($target in $Targets) {
  & $signtool verify /pa /all $target
  if ($LASTEXITCODE -ne 0) { throw "signtool verify failed for $target (exit $LASTEXITCODE)" }
  Write-Host "Signed and verified: $target"
}

# Signing changes the archive bytes: regenerate SHA256SUMS and refresh
# packaging/releases.json, the Scoop manifest hash and the winget
# InstallerSha256 together (python3 packaging/validate.py), per docs/DISTRIBUTION.md.
