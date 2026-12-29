# Build and install the local, offline Windows WIC platform codec shim as a Peekaboo pack.
#
# Usage (from the repository root, Windows 10/11):
#   powershell -File packs\platform-codec\build.ps1
#   $env:PEEKABOO_PACKS_DIR='C:\tmp\packs'; powershell -File packs\platform-codec\build.ps1
#
# Uses only the Windows-bundled .NET Framework csc.exe and installed WIC/Store codecs.
# No network access, no model download, no third-party runtime.

$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    Write-Error 'packs/platform-codec/build.ps1 requires Windows 10/11 (WIC)'
    exit 1
}

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$packsDir = if ($env:PEEKABOO_PACKS_DIR) { $env:PEEKABOO_PACKS_DIR } else { Join-Path $env:LOCALAPPDATA 'Peekaboo\packs' }
$manifest = if ($env:PEEKABOO_PACKS_MANIFEST) { $env:PEEKABOO_PACKS_MANIFEST } else { Join-Path $packsDir 'packs.json' }
$version = '0.1.0'
$targetDir = Join-Path $packsDir "platform-codec\$version"
$built = Join-Path $targetDir 'peekaboo-platform-codec.exe'
$source = Join-Path $PSScriptRoot 'peekaboo-wic.cs'

$framework = if ([Environment]::Is64BitOperatingSystem) { 'Framework64' } else { 'Framework' }
$csc = Join-Path $env:WINDIR "Microsoft.NET\$framework\v4.0.30319\csc.exe"
if (-not (Test-Path -LiteralPath $csc -PathType Leaf)) {
    Write-Error "cannot find $csc; install .NET Framework 4.x"
    exit 1
}

New-Item -ItemType Directory -Force -Path $targetDir | Out-Null
& $csc @(
    '/nologo', '/target:exe', '/optimize+', "/out:$built",
    '/r:System.dll', '/r:System.Core.dll', '/r:System.Web.Extensions.dll',
    '/r:System.Xaml.dll', '/r:WindowsBase.dll', '/r:PresentationCore.dll',
    $source
)
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$packs = @()
if (Test-Path -LiteralPath $manifest) {
    $existing = Get-Content -Raw -Encoding utf8 -LiteralPath $manifest | ConvertFrom-Json
    if ($existing.packs) {
        $packs = @($existing.packs | Where-Object { $_.name -ne 'platform-codec' })
    }
}
$entry = [pscustomobject][ordered]@{
    name         = 'platform-codec'
    version      = $version
    binary       = 'peekaboo-platform-codec.exe'
    description  = 'Local Windows WIC platform decoder shim (optional OS/Store codecs)'
    platforms    = @('windows')
}
$out = [ordered]@{ schema_version = 1; packs = @($packs) + @($entry) }
$json = ($out | ConvertTo-Json -Depth 6) + "`n"
[System.IO.File]::WriteAllText($manifest, $json, [System.Text.UTF8Encoding]::new($false))

Write-Host "installed $built"
