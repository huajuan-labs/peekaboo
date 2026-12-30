# Headless smoke verification for the Windows print sidecar (PRINT-02).
# Compiles and installs the pack, checks `pack status`, and drives the line-JSON
# error contract without opening a modal print dialog.

$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    Write-Error 'packs/print-windows/smoke.ps1 requires Windows 10/11'
    exit 1
}

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$packsDir = if ($env:PEEKABOO_PACKS_DIR) { $env:PEEKABOO_PACKS_DIR } else { Join-Path $root 'target\smoke-packs' }
$manifest = Join-Path $packsDir 'packs.json'
$bin = if ($env:PEEKABOO_BIN) { $env:PEEKABOO_BIN } else { Join-Path $root 'target\release\peekaboo.exe' }
$env:PEEKABOO_PACKS_DIR = $packsDir
$env:PEEKABOO_PACKS_MANIFEST = $manifest
$env:PEEKABOO_BIN = $bin

& (Join-Path $root 'packs\print-windows\build.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$status = & $bin pack status | ConvertFrom-Json
$pack = @($status.packs | Where-Object { $_.name -eq 'print' })
if ($pack.Count -ne 1 -or -not $pack[0].available) {
    Write-Error "pack status does not report 'print' as available: $($status | ConvertTo-Json -Depth 6)"
    exit 1
}

$exe = Join-Path $packsDir 'print\0.1.0\peekaboo-print.exe'
$reply = @((@{
    schema_version = 1; op = 'print'; image = 'C:\definitely-missing-print-fixture.png'
    title = 'missing.png'; width = 8; height = 8; fit = $true
} | ConvertTo-Json -Compress) | & $exe)
if ($LASTEXITCODE -eq 0) { Write-Error 'expected non-zero exit on missing image'; exit 1 }
$errorEvent = @($reply | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.event -eq 'error' })
if ($errorEvent.Count -ne 1) {
    Write-Error "print sidecar did not emit a structured error: $($reply -join ' ')"
    exit 1
}
Write-Host 'ok  print pack status available and structured error contract'
