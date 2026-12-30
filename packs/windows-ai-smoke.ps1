# Fixture + smoke verification for the Windows offline AI sidecars (M4-07).
#
# Usage (Windows 10/11, after `cargo build --release -p peekaboo-cli`):
#   powershell -File packs\windows-ai-smoke.ps1
#   $env:PEEKABOO_PACKS_DIR='C:\tmp\packs'; powershell -File packs\windows-ai-smoke.ps1
#
# Builds/installs both packs through the existing M4-04 lifecycle, checks
# `peekaboo pack status`, then drives the line-JSON protocol on a deterministic
# 16x12 fixture (blue border, red centre square) for every mode and background.

$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    Write-Error 'packs/windows-ai-smoke.ps1 requires Windows 10/11'
    exit 1
}

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$packsDir = if ($env:PEEKABOO_PACKS_DIR) { $env:PEEKABOO_PACKS_DIR } else { Join-Path $root 'target\smoke-packs' }
$manifest = Join-Path $packsDir 'packs.json'
$bin = if ($env:PEEKABOO_BIN) { $env:PEEKABOO_BIN } else { Join-Path $root 'target\release\peekaboo.exe' }
$fixtureDir = Join-Path $root 'target\smoke-ai'
New-Item -ItemType Directory -Force -Path $packsDir, $fixtureDir | Out-Null

$env:PEEKABOO_PACKS_DIR = $packsDir
$env:PEEKABOO_PACKS_MANIFEST = $manifest
$env:PEEKABOO_BIN = $bin

& (Join-Path $root 'packs\upscale-windows\build.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& (Join-Path $root 'packs\bgremove-windows\build.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$status = & $bin pack status | ConvertFrom-Json
foreach ($name in @('upscale', 'bgremove')) {
    $pack = @($status.packs | Where-Object { $_.name -eq $name })
    if ($pack.Count -ne 1 -or -not $pack[0].available) {
        Write-Error "pack status does not report '$name' as available: $($status | ConvertTo-Json -Depth 6)"
        exit 1
    }
}

Add-Type -AssemblyName System.Drawing
$fixture = Join-Path $fixtureDir 'solid-bg.png'
$bmp = New-Object System.Drawing.Bitmap 16, 12
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.Clear([System.Drawing.Color]::FromArgb(255, 20, 60, 180))
$brush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 220, 40, 30))
$g.FillRectangle($brush, 6, 4, 4, 4)
$g.Dispose()
$brush.Dispose()
$bmp.Save($fixture, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()

$upscaleExe = Join-Path $packsDir 'upscale\0.1.0\peekaboo-upscale.exe'
$bgremoveExe = Join-Path $packsDir 'bgremove\0.1.0\peekaboo-bgremove.exe'

function Invoke-Sidecar([string] $exe, [object] $request) {
    $line = ($request | ConvertTo-Json -Compress -Depth 6)
    $out = @($line | & $exe)
    if ($LASTEXITCODE -ne 0) {
        Write-Error "$exe failed ($LASTEXITCODE): $($out -join ' ')"
        exit 1
    }
    $events = @($out | ForEach-Object { $_ | ConvertFrom-Json })
    $result = @($events | Where-Object { $_.event -eq 'result' })
    if ($result.Count -ne 1) {
        Write-Error "$exe did not emit one result event: $($out -join ' ')"
        exit 1
    }
    return $result[0]
}

function Assert-Png([string] $path, [int] $width, [int] $height, [int] $cornerAlpha, [int] $centerAlpha) {
    $img = [System.Drawing.Bitmap]::FromFile($path)
    try {
        if ($img.Width -ne $width -or $img.Height -ne $height) {
            Write-Error "unexpected PNG dimensions $($img.Width)x$($img.Height) for $path"
            exit 1
        }
        $corner = $img.GetPixel(0, 0)
        $center = $img.GetPixel($width / 2, $height / 2)
        if ($corner.A -ne $cornerAlpha -or $center.A -ne $centerAlpha) {
            Write-Error "unexpected alpha corner=$($corner.A) center=$($center.A) for $path"
            exit 1
        }
        return @($corner, $center)
    } finally {
        $img.Dispose()
    }
}

foreach ($mode in @('denoise', 'upscale', 'deblur')) {
    $outPath = Join-Path $fixtureDir "$mode.png"
    if (Test-Path -LiteralPath $outPath) { Remove-Item -LiteralPath $outPath }
    $req = [ordered]@{
        schema_version = 1; id = "smoke-$mode"; op = 'enhance'; mode = $mode
        image = $fixture; output = $outPath; width = 16; height = 12
    }
    if ($mode -eq 'upscale') { $req['scale'] = 2 } else { $req['scale'] = 1 }
    $result = Invoke-Sidecar $upscaleExe $req
    if ($result.gpu -ne $false -or $result.output -ne $outPath) {
        Write-Error "invalid upscale result: $($result | ConvertTo-Json -Compress)"
        exit 1
    }
    $expectedW = if ($mode -eq 'upscale') { 32 } else { 16 }
    $expectedH = if ($mode -eq 'upscale') { 24 } else { 12 }
    Assert-Png $outPath $expectedW $expectedH 255 255 | Out-Null
    Write-Host "ok  upscale mode=$mode -> ${expectedW}x${expectedH}"
}

foreach ($background in @('transparent', 'white', 'black')) {
    $outPath = Join-Path $fixtureDir "bg-$background.png"
    if (Test-Path -LiteralPath $outPath) { Remove-Item -LiteralPath $outPath }
    $req = [ordered]@{
        schema_version = 1; id = "smoke-bg-$background"; op = 'remove_bg'
        image = $fixture; output = $outPath; background = $background
        width = 16; height = 12
    }
    $result = Invoke-Sidecar $bgremoveExe $req
    if ($result.gpu -ne $false -or $result.output -ne $outPath) {
        Write-Error "invalid bgremove result: $($result | ConvertTo-Json -Compress)"
        exit 1
    }
    $cornerAlpha = if ($background -eq 'transparent') { 0 } else { 255 }
    $pixels = Assert-Png $outPath 16 12 $cornerAlpha 255
    if ($background -eq 'white' -and $pixels[0].R -ne 255) {
        Write-Error "white background corner was not white: $($pixels[0])"
        exit 1
    }
    if ($background -eq 'transparent' -and $pixels[1].R -lt 180) {
        Write-Error "foreground red was not preserved: $($pixels[1])"
        exit 1
    }
    Write-Host "ok  bgremove background=$background"
}

# Error contract: an existing output is refused without overwriting it.
# Keep this file outside target/ and create it with .NET APIs so CI cleanup or
# PowerShell path resolution cannot make the protected output disappear.
$existing = Join-Path $env:TEMP 'peekaboo-smoke-protected.png'
[System.IO.File]::Copy($fixture, $existing, $true)
if (-not [System.IO.File]::Exists($existing)) {
    Write-Error "failed to create protected output at $existing"
    exit 1
}
$before = [System.Convert]::ToBase64String(
    [System.Security.Cryptography.SHA256]::Create().ComputeHash([System.IO.File]::ReadAllBytes($existing)))
$errOut = @((@{
    schema_version = 1; id = 'smoke-error'; op = 'enhance'; mode = 'denoise'
    image = $fixture; output = $existing; scale = 1
} | ConvertTo-Json -Compress) | & $upscaleExe)
if ($LASTEXITCODE -eq 0) { Write-Error 'expected non-zero exit on existing output'; exit 1 }
$err = @($errOut | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.event -eq 'error' })
$after = [System.Convert]::ToBase64String(
    [System.Security.Cryptography.SHA256]::Create().ComputeHash([System.IO.File]::ReadAllBytes($existing)))
if ($err.Count -ne 1 -or $after -ne $before) {
    Write-Error "error contract failed: $($errOut -join ' ')"
    exit 1
}
Write-Host 'ok  error contract preserves existing output'
Write-Host 'Windows AI sidecars smoke test passed'
