# Build and install the local, offline Windows background removal sidecar as a Peekaboo pack.
#
# Usage (from the repository root, Windows 10/11):
#   powershell -File packs\bgremove-windows\build.ps1
#   $env:PEEKABOO_PACKS_DIR='C:\tmp\packs'; powershell -File packs\bgremove-windows\build.ps1
#
# Uses only the Windows-bundled .NET Framework csc.exe and System.Drawing (GDI+).
# Border-connected colour segmentation on uniform / studio backdrops; no model
# download, no network access and no third-party runtime.
# macOS uses packs/bgremove/build.sh.

$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    Write-Error 'packs/bgremove-windows/build.ps1: the GDI+ background removal sidecar requires Windows 10/11'
    exit 1
}

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$buildDir = if ($env:PEEKABOO_BGREMOVE_BUILD_DIR) { $env:PEEKABOO_BGREMOVE_BUILD_DIR } else { Join-Path $root 'target' }
$packsDir = if ($env:PEEKABOO_PACKS_DIR) { $env:PEEKABOO_PACKS_DIR } else { Join-Path $env:LOCALAPPDATA 'Peekaboo\packs' }
$manifest = if ($env:PEEKABOO_PACKS_MANIFEST) { $env:PEEKABOO_PACKS_MANIFEST } else { Join-Path $packsDir 'packs.json' }
$bin = if ($env:PEEKABOO_BIN) { $env:PEEKABOO_BIN } else { Join-Path $root 'target\release\peekaboo.exe' }
$version = if ($env:PEEKABOO_BGREMOVE_VERSION) { $env:PEEKABOO_BGREMOVE_VERSION } else { '0.1.0' }
$source = Join-Path $PSScriptRoot 'peekaboo-bgremove.cs'

$framework = if ([Environment]::Is64BitOperatingSystem) { 'Framework64' } else { 'Framework' }
$dotNetBase = Join-Path $env:WINDIR "Microsoft.NET\$framework\v4.0.30319"
$csc = Join-Path $dotNetBase 'csc.exe'
if (-not (Test-Path -LiteralPath $csc -PathType Leaf)) {
    $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe'
}
if (-not (Test-Path -LiteralPath $csc -PathType Leaf)) {
    Write-Error 'packs/bgremove-windows/build.ps1: cannot find .NET Framework csc.exe'
    exit 1
}

New-Item -ItemType Directory -Force -Path $buildDir, $packsDir | Out-Null
$built = Join-Path $buildDir 'peekaboo-bgremove.exe'
& $csc @('/nologo', '/target:exe', '/optimize+', "/out:$built",
    '/r:System.dll', '/r:System.Core.dll', '/r:System.Drawing.dll', '/r:System.Web.Extensions.dll',
    $source)
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
if (-not (Test-Path -LiteralPath $built)) {
    Write-Error "compiled sidecar not found at $built"
    exit 1
}

$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $built).Hash.ToLowerInvariant()

# Merge the bgremove entry into an existing manifest so other declared packs survive.
$packs = @()
if (Test-Path -LiteralPath $manifest) {
    $existing = Get-Content -Raw -Encoding utf8 -LiteralPath $manifest | ConvertFrom-Json
    if ($existing.packs) {
        $packs = @($existing.packs | Where-Object { $_.name -ne 'bgremove' })
    }
}
$entry = [pscustomobject][ordered]@{
    name         = 'bgremove'
    version      = $version
    sha256       = $sha
    binary       = 'peekaboo-bgremove.exe'
    platforms    = @('windows')
    idle_secs    = 15
    timeout_secs = 180
    description  = 'Local offline GDI+ background removal sidecar (uniform backdrops)'
}
$out = [ordered]@{ schema_version = 1; packs = @($packs) + @($entry) }
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $manifest) | Out-Null
# UTF-8 without a BOM: the pack manifest parser rejects a leading byte-order mark.
$json = ($out | ConvertTo-Json -Depth 6) + "`n"
[System.IO.File]::WriteAllText($manifest, $json, [System.Text.UTF8Encoding]::new($false))

if (-not (Test-Path -LiteralPath $bin)) {
    Write-Error "peekaboo CLI not found at $bin; run 'cargo build --release -p peekaboo-cli' or set PEEKABOO_BIN"
    exit 1
}

$env:PEEKABOO_PACKS_DIR = $packsDir
$env:PEEKABOO_PACKS_MANIFEST = $manifest
& $bin pack install bgremove --allow-writes --from-local $built
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$installed = Join-Path $packsDir "bgremove\$version\peekaboo-bgremove.exe"
Write-Host "Background removal pack ready: $installed"
Write-Host "Set PEEKABOO_BGREMOVE_BIN=$installed for the GUI/MCP sidecar bridge"
