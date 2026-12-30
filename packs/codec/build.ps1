# Build and install the optional codec sidecar as a local Peekaboo pack (Windows).
#
# HEIC / AVIF decoding comes from heifer, JPEG XL from jxl-oxide, and PSD/PSB merged-composite
# preview from a pure-Rust parser, and static SVG/SVGZ from resvg; all are MIT/Apache-2.0.
# The sidecar is a separate process,
# never linked into the core viewer.
# macOS / Linux use packs/codec/build.sh.
#
# Usage (from the repository root):
#   powershell -File packs\codec\build.ps1
#   $env:PEEKABOO_PACKS_DIR='C:\tmp\packs'; powershell -File packs\codec\build.ps1

$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$buildDir = if ($env:PEEKABOO_CODEC_BUILD_DIR) { $env:PEEKABOO_CODEC_BUILD_DIR } else { Join-Path $root 'target' }
$targetDir = Join-Path $buildDir 'codec-pack'
$packsDir = if ($env:PEEKABOO_PACKS_DIR) { $env:PEEKABOO_PACKS_DIR } else { Join-Path $env:LOCALAPPDATA 'Peekaboo\packs' }
$manifest = if ($env:PEEKABOO_PACKS_MANIFEST) { $env:PEEKABOO_PACKS_MANIFEST } else { Join-Path $packsDir 'packs.json' }
$bin = if ($env:PEEKABOO_BIN) { $env:PEEKABOO_BIN } else { Join-Path $root 'target\release\peekaboo.exe' }
$version = if ($env:PEEKABOO_CODEC_VERSION) { $env:PEEKABOO_CODEC_VERSION } else { '0.1.0' }

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Error 'packs/codec/build.ps1: cargo not found on PATH'
    exit 1
}

New-Item -ItemType Directory -Force -Path $packsDir | Out-Null
& cargo build --release --manifest-path (Join-Path $root 'packs\codec\Cargo.toml') --target-dir $targetDir
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$built = Join-Path $targetDir 'release\peekaboo-codec.exe'
if (-not (Test-Path -LiteralPath $built)) {
    Write-Error "built sidecar not found at $built"
    exit 1
}
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $built).Hash.ToLowerInvariant()

# Merge the codec entry into an existing manifest so other declared packs survive.
$packs = @()
if (Test-Path -LiteralPath $manifest) {
    $existing = Get-Content -Raw -Encoding utf8 -LiteralPath $manifest | ConvertFrom-Json
    if ($existing.packs) {
        $packs = @($existing.packs | Where-Object { $_.name -ne 'codec' })
    }
}
$entry = [pscustomobject][ordered]@{
    name        = 'codec'
    version     = $version
    sha256      = $sha
    binary      = 'peekaboo-codec.exe'
    idle_secs   = 15
    timeout_secs = 120
    description = 'Optional HEIC/AVIF/JPEG XL/PSD-PSB/SVG codec sidecar (heifer + jxl-oxide + pure-Rust PSD + resvg)'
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
& $bin pack install codec --allow-writes --from-local $built
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "Codec pack ready: $packsDir\codec\$version\peekaboo-codec.exe"
Write-Host 'Try: peekaboo pack run codec --request ''{"op":"ping"}'''