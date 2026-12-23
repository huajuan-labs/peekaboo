# Reproducible peak-RSS and wall-time benchmark for a Peekaboo command on Windows.
# Usage: pwsh benches/mem.ps1 -Binary target/release/peekaboo.exe -Runs 9 -ProgramArgs info,target/fixtures/1024.png

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Binary,

    [int]$Runs = 7,

    [Parameter(Position = 1, ValueFromRemainingArguments = $true)]
    [string[]]$ProgramArgs = @(),

    [string]$Out = ""
)

$ErrorActionPreference = "Stop"
if (-not (Test-Path -LiteralPath $Binary)) {
    throw "Binary not found: $Binary"
}
if ($Runs -lt 1) { throw "Runs must be >= 1" }

if (-not ([System.Management.Automation.PSTypeName]'PeekabooBench.MemProbe').Type) {
    Add-Type -Namespace PeekabooBench -Name MemProbe -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)]
public struct PROCESS_MEMORY_COUNTERS {
    public uint cb;
    public uint PageFaultCount;
    public UIntPtr PeakWorkingSetSize;
    public UIntPtr WorkingSetSize;
    public UIntPtr QuotaPeakPagedPoolUsage;
    public UIntPtr QuotaPagedPoolUsage;
    public UIntPtr QuotaPeakNonPagedPoolUsage;
    public UIntPtr QuotaNonPagedPoolUsage;
    public UIntPtr PagefileUsage;
    public UIntPtr PeakPagefileUsage;
}
[DllImport("psapi.dll", SetLastError = true)]
public static extern bool GetProcessMemoryInfo(IntPtr hProcess, out PROCESS_MEMORY_COUNTERS counters, uint cb);
'@
}

$binPath = (Resolve-Path -LiteralPath $Binary).Path
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$commit = "unknown"
try {
    $commit = (& git -C $repoRoot rev-parse --short HEAD 2>$null).Trim()
} catch {}

$runsData = @()
for ($i = 0; $i -lt $Runs; $i++) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $binPath
    foreach ($a in $ProgramArgs) { [void]$psi.ArgumentList.Add($a) }
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true

    $p = [System.Diagnostics.Process]::new()
    $p.StartInfo = $psi
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    [void]$p.Start()
    $stdoutTask = $p.StandardOutput.ReadToEndAsync()
    $stderrTask = $p.StandardError.ReadToEndAsync()
    $p.WaitForExit()
    $sw.Stop()
    $stdout = $stdoutTask.Result
    $stderr = $stderrTask.Result

    # Query the native process handle: .NET PeakWorkingSet64 can report 0 after exit.
    $counters = New-Object PeekabooBench.MemProbe+PROCESS_MEMORY_COUNTERS
    $counters.cb = [uint32][Runtime.InteropServices.Marshal]::SizeOf($counters)
    $ok = [PeekabooBench.MemProbe]::GetProcessMemoryInfo($p.Handle, [ref]$counters, $counters.cb)
    if (-not $ok) {
        throw "GetProcessMemoryInfo failed (Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
    $peakBytes = [long]$counters.PeakWorkingSetSize.ToUInt64()
    $exitCode = $p.ExitCode
    $runsData += [pscustomobject]@{
        run = $i + 1
        wall_ms = [math]::Round($sw.Elapsed.TotalMilliseconds, 3)
        peak_rss_bytes = $peakBytes
        peak_rss_mb = [math]::Round($peakBytes / 1MB, 2)
        exit_code = $exitCode
        stdout = $stdout.Trim()
    }
    $p.Dispose()

    if ($exitCode -ne 0) {
        throw "Run $($i + 1) failed with exit code ${exitCode}: $stderr"
    }
}

function Get-Median([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $mid = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
    return [math]::Round(($sorted[$mid - 1] + $sorted[$mid]) / 2.0, 3)
}

$wallValues = @($runsData | ForEach-Object { $_.wall_ms })
$rssValues = @($runsData | ForEach-Object { $_.peak_rss_bytes })
$rssMbValues = @($runsData | ForEach-Object { $_.peak_rss_mb })
$binBytes = (Get-Item -LiteralPath $binPath).Length
$os = Get-CimInstance Win32_OperatingSystem
$cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name

$result = [ordered]@{
    date_utc = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    commit = $commit
    platform = "$($os.Caption) build $($os.BuildNumber), $($os.OSArchitecture)"
    cpu = $cpu
    binary = $binPath
    binary_bytes = $binBytes
    binary_kib = [math]::Round($binBytes / 1KB, 1)
    args = $ProgramArgs
    runs_count = $Runs
    wall_ms_min = ($wallValues | Measure-Object -Minimum).Minimum
    wall_ms_median = Get-Median $wallValues
    peak_rss_mb_min = ($rssMbValues | Measure-Object -Minimum).Minimum
    peak_rss_mb_median = Get-Median $rssMbValues
    peak_rss_bytes_median = [long](Get-Median $rssValues)
    runs = $runsData
}

$json = $result | ConvertTo-Json -Depth 5
if ($Out) {
    $parent = Split-Path -Parent $Out
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    Set-Content -LiteralPath $Out -Value $json -Encoding utf8
}
$json
