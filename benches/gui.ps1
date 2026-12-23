# Reproducible Windows GUI benchmark for Peekaboo.
#
# Measures time from process launch to first visible top-level window and
# working set (peak + steady) via Win32 GetProcessMemoryInfo. Emits JSON.
#
# Usage:
#   pwsh benches/gui.ps1 -Binary target/release/peekaboo-gui.exe -Runs 5
#   pwsh benches/gui.ps1 -Binary target/release/peekaboo-gui.exe -Runs 5 `
#       -CacheDir spikes/m05-cpui/target/bench-assets -Out target/fixtures/gui-win.json

param(
    [Parameter(Mandatory = $true)][string]$Binary,
    [int]$Runs = 5,
    [string]$CacheDir = "",
    [int]$SettleMs = 3000,
    [int]$TimeoutMs = 8000,
    [string]$Out = ""
)

$ErrorActionPreference = "Stop"
trap {
    Write-Output ("DEBUG line={0} pos={1} stack={2} msg={3}" -f $_.InvocationInfo.ScriptLineNumber, $_.InvocationInfo.PositionMessage, $_.ScriptStackTrace, $_.Exception.Message)
    Write-Error ("gui.ps1 line {0}: {1}" -f $_.InvocationInfo.ScriptLineNumber, $_.Exception.Message)
    exit 1
}

if (-not (Test-Path $Binary)) {
    throw "binary not found: $Binary"
}
$binaryPath = (Resolve-Path $Binary).Path

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class PeekabooWin32 {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    public struct PROCESS_MEMORY_COUNTERS {
        public uint cb;
        public uint PageFaultCount;
        public UIntPtr PeakWorkingSetSize;
        public UIntPtr WorkingSetSize;
        public UIntPtr QuotaPagedPoolUsage;
        public UIntPtr QuotaNonPagedPoolUsage;
        public UIntPtr PagefileUsage;
        public UIntPtr PeakPagefileUsage;
    }

    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);

    [DllImport("psapi.dll", SetLastError = true)]
    public static extern bool GetProcessMemoryInfo(
        IntPtr hProcess, out PROCESS_MEMORY_COUNTERS pmc, uint cb);

    public static double VisibleWindowArea(uint pid) {
        double best = 0.0;
        EnumWindows(delegate(IntPtr hWnd, IntPtr lParam) {
            uint owner;
            GetWindowThreadProcessId(hWnd, out owner);
            if (owner != pid || !IsWindowVisible(hWnd)) return true;
            RECT rect;
            if (!GetWindowRect(hWnd, out rect)) return true;
            double w = rect.Right - rect.Left;
            double h = rect.Bottom - rect.Top;
            double area = w * h;
            if (area > best) best = area;
            return true;
        }, IntPtr.Zero);
        return best;
    }

    public static ulong[] WorkingSet(IntPtr handle) {
        PROCESS_MEMORY_COUNTERS pmc = new PROCESS_MEMORY_COUNTERS();
        pmc.cb = (uint)Marshal.SizeOf(typeof(PROCESS_MEMORY_COUNTERS));
        if (!GetProcessMemoryInfo(handle, out pmc, pmc.cb)) return new ulong[] { 0, 0 };
        return new ulong[] { pmc.WorkingSetSize.ToUInt64(), pmc.PeakWorkingSetSize.ToUInt64() };
    }
}
'@

function Measure-Run {
    param([string[]]$ArgList)
    $arguments = @()
    if ($ArgList) { $arguments = $ArgList }
    if ($arguments.Count -eq 0) {
        $proc = Start-Process -FilePath $binaryPath -PassThru
    } else {
        $proc = Start-Process -FilePath $binaryPath -ArgumentList $arguments -PassThru
    }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $visibleMs = $null
    $peakWs = 0.0
    $steadyWs = 0.0
    $area = 0.0
    try {
        while ($sw.ElapsedMilliseconds -lt $TimeoutMs -and -not $proc.HasExited) {
            $elapsed = $sw.ElapsedMilliseconds
            if ($null -eq $visibleMs) {
                $a = [PeekabooWin32]::VisibleWindowArea([uint32]$proc.Id)
                if ($a -gt 10000) {
                    $visibleMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
                    $area = $a
                }
            }
            try { $ws = [PeekabooWin32]::WorkingSet($proc.Handle) } catch { $ws = @(0, 0) }
            if ($ws[1] -gt $peakWs) { $peakWs = [double]$ws[1] }
            if ($elapsed -ge $SettleMs -and $ws[0] -gt $steadyWs) { $steadyWs = [double]$ws[0] }
            Start-Sleep -Milliseconds 10
        }
        if ($null -eq $visibleMs -and -not $proc.HasExited) {
            try { $ws = [PeekabooWin32]::WorkingSet($proc.Handle) } catch { $ws = @(0, 0) }
            if ($ws[1] -gt $peakWs) { $peakWs = [double]$ws[1] }
        }
    } finally {
        if (-not $proc.HasExited) {
            $proc.Kill()
            $proc.WaitForExit(3000) | Out-Null
        }
    }
    return @{
        visible_ms = $visibleMs
        window_area_px2 = [math]::Round($area)
        peak_working_set_mb = [math]::Round($peakWs / 1MB, 2)
        steady_working_set_mb = [math]::Round($steadyWs / 1MB, 2)
    }
}

function Median([double[]]$Values) {
    if ($Values.Count -eq 0) { return $null }
    $s = @($Values | Sort-Object)
    $mid = [int][math]::Floor($s.Count / 2)
    if ($s.Count % 2 -eq 1) { return [math]::Round($s[$mid], 2) }
    return [math]::Round(($s[$mid - 1] + $s[$mid]) / 2.0, 2)
}

$guiArgs = @()
if ($CacheDir -ne "") {
    $resolved = (Resolve-Path $CacheDir).Path
    $guiArgs = @("--cache-dir", $resolved)
}

$runs = @()
for ($i = 0; $i -lt $Runs; $i++) {
    $runs += Measure-Run -ArgList $guiArgs
}

$visible = @($runs | Where-Object { $null -ne $_.visible_ms } | ForEach-Object { [double]$_.visible_ms })
$peaks = @($runs | ForEach-Object { [double]$_.peak_working_set_mb })
$steadies = @($runs | ForEach-Object { [double]$_.steady_working_set_mb })
$report = [ordered]@{
    platform = "$([Environment]::OSVersion.VersionString) ($([System.Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture))"
    binary = $binaryPath
    cache_dir = if ($CacheDir -ne "") { (Resolve-Path $CacheDir).Path } else { $null }
    binary_size_mib = [math]::Round((Get-Item $binaryPath).Length / 1MB, 2)
    runs_count = $Runs
    visible_ms_median = Median -Values $visible
    visible_ms_min = if ($visible.Count -gt 0) { ($visible | Measure-Object -Minimum).Minimum } else { $null }
    visible_ms_runs = @($runs | ForEach-Object { $_.visible_ms })
    peak_working_set_mb_median = Median -Values $peaks
    steady_working_set_mb_median = Median -Values $steadies
    window_area_px2 = $runs[0].window_area_px2
}

$json = $report | ConvertTo-Json -Depth 4
Write-Output $json
if ($Out -ne "") {
    $outDir = Split-Path -Parent $Out
    if ($outDir -and -not (Test-Path $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }
    [IO.File]::WriteAllText($Out, $json + "`n")
}
