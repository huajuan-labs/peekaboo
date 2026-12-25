# Build and install the local, offline Windows.Media.Ocr sidecar as a Peekaboo pack.
#
# Usage (from the repository root, Windows 10/11):
#   powershell -File packs\ocr-windows\build.ps1
#   $env:PEEKABOO_PACKS_DIR='C:\tmp\packs'; powershell -File packs\ocr-windows\build.ps1
#
# Uses only the Windows-bundled .NET Framework csc.exe, WinRT metadata and OCR
# language packs already installed on the machine. No model download, no network
# access and no third-party runtime. macOS uses packs/ocr/build.sh.

$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    Write-Error 'packs/ocr-windows/build.ps1: the Windows.Media.Ocr sidecar requires Windows 10/11'
    exit 1
}

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$buildDir = if ($env:PEEKABOO_OCR_BUILD_DIR) { $env:PEEKABOO_OCR_BUILD_DIR } else { Join-Path $root 'target' }
$packsDir = if ($env:PEEKABOO_PACKS_DIR) { $env:PEEKABOO_PACKS_DIR } else { Join-Path $env:LOCALAPPDATA 'Peekaboo\packs' }
$manifest = if ($env:PEEKABOO_PACKS_MANIFEST) { $env:PEEKABOO_PACKS_MANIFEST } else { Join-Path $packsDir 'packs.json' }
$bin = if ($env:PEEKABOO_BIN) { $env:PEEKABOO_BIN } else { Join-Path $root 'target\release\peekaboo.exe' }
$version = if ($env:PEEKABOO_OCR_VERSION) { $env:PEEKABOO_OCR_VERSION } else { '0.1.0' }
$source = Join-Path $PSScriptRoot 'peekaboo-ocr.cs'

function Resolve-FirstExisting([string[]] $candidates, [string] $label) {
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    Write-Error "packs/ocr-windows/build.ps1: cannot find $label; install .NET Framework 4.x and the Windows 10/11 OCR language pack"
    exit 1
}

$framework = if ([Environment]::Is64BitOperatingSystem) { 'Framework64' } else { 'Framework' }
$dotNetBase = Join-Path $env:WINDIR "Microsoft.NET\$framework\v4.0.30319"
$csc = Resolve-FirstExisting @(
    (Join-Path $dotNetBase 'csc.exe'),
    (Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'),
    (Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe')
) 'csc.exe'

$facades = @('v4.8', 'v4.7.2', 'v4.7.1', 'v4.7', 'v4.6.2', 'v4.6.1', 'v4.6', 'v4.5.2') | ForEach-Object {
    Join-Path 'C:\Program Files (x86)\Reference Assemblies\Microsoft\Framework\.NETFramework' "$_\Facades\System.Runtime.WindowsRuntime.dll"
}
$runtime = Resolve-FirstExisting (@(
    (Join-Path $dotNetBase 'System.Runtime.WindowsRuntime.dll'),
    (Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\System.Runtime.WindowsRuntime.dll')
) + $facades) 'System.Runtime.WindowsRuntime.dll'

$winmdCandidates = @(
    (Join-Path $env:WINDIR 'System32\WinMetadata\Windows.winmd'),
    'C:\Program Files (x86)\Windows Kits\10\UnionMetadata\Facade\Windows.winmd'
)
Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\UnionMetadata' -Filter 'Windows.winmd' -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
    $winmdCandidates += $_.FullName
}
$winmd = Resolve-FirstExisting $winmdCandidates 'Windows.winmd'

New-Item -ItemType Directory -Force -Path $buildDir, $packsDir | Out-Null
$built = Join-Path $buildDir 'peekaboo-ocr.exe'
$cscArgs = @(
    '/nologo', '/target:exe', '/optimize+', "/out:$built",
    '/r:System.dll', '/r:System.Core.dll', '/r:System.Web.Extensions.dll',
    "/r:$runtime", "/r:$winmd", $source
)
& $csc @cscArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
if (-not (Test-Path -LiteralPath $built)) {
    Write-Error "compiled sidecar not found at $built"
    exit 1
}

$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $built).Hash.ToLowerInvariant()

# Merge the ocr entry into an existing manifest so other declared packs survive.
$packs = @()
if (Test-Path -LiteralPath $manifest) {
    $existing = Get-Content -Raw -Encoding utf8 -LiteralPath $manifest | ConvertFrom-Json
    if ($existing.packs) {
        $packs = @($existing.packs | Where-Object { $_.name -ne 'ocr' })
    }
}
$entry = [pscustomobject][ordered]@{
    name         = 'ocr'
    version      = $version
    sha256       = $sha
    binary       = 'peekaboo-ocr.exe'
    idle_secs    = 15
    timeout_secs = 120
    description  = 'Local offline OCR sidecar backed by Windows.Media.Ocr'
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
& $bin pack install ocr --allow-writes --from-local $built
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$installed = Join-Path $packsDir "ocr\$version\peekaboo-ocr.exe"
Write-Host "OCR pack ready: $installed"
Write-Host 'Try: peekaboo ocr <IMAGE>'
Write-Host "MCP: PEEKABOO_OCR_BIN=$installed"
