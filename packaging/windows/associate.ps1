# Optional per-user file associations for the Peekaboo Windows zip release.
# The zip has no installer, so associations are opt-in and need no admin rights.
#
# Usage (after extracting Peekaboo-windows-x86_64.zip):
#   powershell -ExecutionPolicy Bypass -File .\Peekaboo\associate.ps1
#
# Note: the Windows peekaboo-gui.exe is currently a stub (the GPUI shell is
# macOS-only). Registering associations prepares the launch contract for when
# the Windows shell ships; until then use the CLI (`peekaboo.exe info …`).
$ErrorActionPreference = "Stop"

$exe = Join-Path $PSScriptRoot "peekaboo.exe"
if (-not (Test-Path -LiteralPath $exe)) {
    throw "peekaboo.exe not found next to associate.ps1"
}

$progId = "Peekaboo.Image"
$classes = "HKCU:\Software\Classes"
New-Item -Path "$classes\$progId\shell\open\command" -Force | Out-Null
Set-ItemProperty -Path "$classes\$progId" -Name "(default)" -Value "Peekaboo Image"
$command = '"' + $exe + '" "%1"'
Set-ItemProperty -Path "$classes\$progId\shell\open\command" -Name "(default)" -Value $command

foreach ($ext in @(".jpg", ".jpeg", ".png", ".gif", ".bmp", ".webp", ".tif", ".tiff")) {
    $key = "$classes\$ext\OpenWithProgids"
    New-Item -Path $key -Force | Out-Null
    New-ItemProperty -Path $key -Name $progId -Value "" -PropertyType String -Force | Out-Null
}

Write-Host "Registered $progId for image files (per-user, no admin required)."
