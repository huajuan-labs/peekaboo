# External launcher: measures process start -> visible native window and peak working set,
# then merges the app's internal JSON report. Uses a temporary stdout/stderr redirect so nothing blocks pipes.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$ExePath,
    [string[]]$AppArgs = @(),
    [Parameter(Mandatory = $true)][string]$ReportPath,
    [string]$CombinedOut = "",
    [int]$TimeoutSec = 180
)

$ErrorActionPreference = "Stop"
$exe = (Resolve-Path -LiteralPath $ExePath).Path
$stdoutFile = [System.IO.Path]::GetTempFileName()
$stderrFile = [System.IO.Path]::GetTempFileName()

if (-not ([System.Management.Automation.PSTypeName]'WinProbe').Type) {
    Add-Type -Namespace PeekabooSpike -Name WinProbe -MemberDefinition @'
[DllImport("user32.dll")]
public static extern bool IsWindowVisible(IntPtr hWnd);
'@
}

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$p = Start-Process -FilePath $exe -ArgumentList $AppArgs -PassThru -RedirectStandardOutput $stdoutFile -RedirectStandardError $stderrFile
$visibleMs = $null
$peakWsBytes = 0L
$peakPrivateBytes = 0L
$lastWorkingSetSample = 0L

while (-not $p.HasExited) {
    $p.Refresh()
    try {
        $ws = $p.WorkingSet64
        $priv = $p.PrivateMemorySize64
        $lastWorkingSetSample = $ws
        if ($ws -gt $peakWsBytes) { $peakWsBytes = $ws }
        if ($priv -gt $peakPrivateBytes) { $peakPrivateBytes = $priv }
    } catch {}
    if (-not $visibleMs -and $p.MainWindowHandle -ne [IntPtr]::Zero) {
        if ([PeekabooSpike.WinProbe]::IsWindowVisible($p.MainWindowHandle)) {
            $sw.Stop()
            $visibleMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 2)
            $sw.Start()
        }
    }
    if ($sw.Elapsed.TotalSeconds -gt $TimeoutSec) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        throw "Benchmark timed out after ${TimeoutSec}s (stderr: $(Get-Content $stderrFile -Raw))"
    }
    Start-Sleep -Milliseconds 10
}
$sw.Stop()
$p.Refresh()
if ($p.ExitCode -ne 0) {
    throw "Process exited with code $($p.ExitCode). stderr: $(Get-Content $stderrFile -Raw)"
}
if (-not (Test-Path -LiteralPath $ReportPath)) {
    throw "App report not found at $ReportPath. stderr: $(Get-Content $stderrFile -Raw)"
}

$report = Get-Content -LiteralPath $ReportPath -Raw | ConvertFrom-Json
$external = [pscustomobject]@{
    time_to_window_visible_ms_external = $visibleMs
    process_exit_wall_ms_external = [math]::Round($sw.Elapsed.TotalMilliseconds, 2)
    sampled_peak_working_set_mb = [math]::Round($peakWsBytes / 1MB, 2)
    last_observed_working_set_mb = [math]::Round($lastWorkingSetSample / 1MB, 2)
    sampled_peak_private_bytes_mb = [math]::Round($peakPrivateBytes / 1MB, 2)
    runner_sampling_interval_ms_nominal = 10
}
$combined = [pscustomobject]@{
    internal = $report
    external = $external
}
$json = $combined | ConvertTo-Json -Depth 6
if ($CombinedOut) {
    Set-Content -LiteralPath $CombinedOut -Value $json -Encoding utf8
}
Remove-Item -LiteralPath $stdoutFile, $stderrFile -Force -ErrorAction SilentlyContinue
$json
