# The comparison with DuckDB on Windows, in one step. docs/comparison-with-duckdb.md says what it measures. Usage:
#   powershell -ExecutionPolicy Bypass -File run.ps1 [-Dir DATA] [-Small]
# It expects jssdb.exe, measure_duckdb.exe and duckdb.exe beside itself, and queries.sql and data.sql. If tpch\duckdb.exe and
# tpch\tpch.duckdb_extension are there too, nothing is downloaded. Nothing else may run meanwhile. Only DATA (about 15 GB) and results\ are written.
param([string]$Dir = "$PSScriptRoot\data", [switch]$Small, [int]$Reps = 5,
      # Logical processors of the performance cores; the defaults fit the i7-13700KF.
      [int]$CoreMask = 0xFFFF, [int]$Threads = 16)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Dir, "$PSScriptRoot\results" | Out-Null
$free = (Get-Item $Dir).PSDrive.Free / 1GB
if (-not $Small -and $free -lt 25) { Write-Error ("Only {0:N0} GB are free, 25 are needed." -f $free) }
# Somebody who works or plays on the computer would falsify the times.
$busy = (1..5 | ForEach-Object { Start-Sleep 1; (Get-CimInstance Win32_Processor | Measure-Object LoadPercentage -Average).Average } | Measure-Object -Average).Average
if ($busy -gt 15) { Write-Error ("The processor is {0:N0} % busy. Close other programs and start again." -f $busy) }

$out = "$PSScriptRoot\results\{0}.tsv" -f (Get-Date -Format "yyyy-MM-dd-HHmm")
$options = @("--jssdb", "$PSScriptRoot\jssdb.exe", "--duckdb", "$PSScriptRoot\duckdb.exe", "--set", $PSScriptRoot,
    "--dir", $Dir, "--out", $out, "--threads", $Threads, "--reps", $Reps)
if (Test-Path "$PSScriptRoot\tpch\duckdb.exe") {
    $options += "--tpch-duckdb", "$PSScriptRoot\tpch\duckdb.exe", "--tpch", "$PSScriptRoot\tpch\tpch.duckdb_extension".Replace("\", "/")
}
if ($Small) { $options += "--small" }
$self = [System.Diagnostics.Process]::GetCurrentProcess()
$all = $self.ProcessorAffinity
try {
    # Children inherit it. Windows sometimes keeps threads on the slow cores, which more than doubles times.
    $self.ProcessorAffinity = $CoreMask
    # What the programs write to stderr is progress, not an error.
    $ErrorActionPreference = "Continue"
    & "$PSScriptRoot\measure_duckdb.exe" @options
    $code = $LASTEXITCODE
} finally { $self.ProcessorAffinity = $all }
if ($code -eq 0) { Write-Output "Results: $out" }
exit $code
