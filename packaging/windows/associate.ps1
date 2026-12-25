# Opt-in per-user file associations for the Peekaboo Windows zip release.
# The zip has no installer, so nothing is registered at install time and no admin rights
# are needed. This script only adds a ProgID under HKCU\Software\Classes and
# OpenWithProgids entries for formats the current build can decode; it never sets a
# default handler. Use Windows Settings (or Peekaboo's Settings > File associations
# button) to make Peekaboo the default viewer for a format.
#
# Usage (after extracting Peekaboo-windows-x86_64.zip):
#   powershell -ExecutionPolicy Bypass -File .\Peekaboo\associate.ps1 -DryRun
#   powershell -ExecutionPolicy Bypass -File .\Peekaboo\associate.ps1
#   powershell -ExecutionPolicy Bypass -File .\Peekaboo\associate.ps1 -Remove -DryRun
#   powershell -ExecutionPolicy Bypass -File .\Peekaboo\associate.ps1 -Remove
param(
    [switch]$DryRun,
    [switch]$Remove
)

$ErrorActionPreference = "Stop"

$exe = Join-Path $PSScriptRoot "peekaboo.exe"
if (-not (Test-Path -LiteralPath $exe)) {
    throw "peekaboo.exe not found next to associate.ps1"
}
$gui = Join-Path $PSScriptRoot "peekaboo-gui.exe"
if (-not (Test-Path -LiteralPath $gui)) {
    throw "peekaboo-gui.exe not found next to associate.ps1 (use a full Windows zip release)"
}

$cliArgs = @("assoc")
if ($Remove) {
    $cliArgs += "remove"
} else {
    $cliArgs += "install"
}
if ($DryRun) {
    $cliArgs += "--dry-run"
} else {
    $cliArgs += "--allow-writes"
}

& $exe @cliArgs
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}