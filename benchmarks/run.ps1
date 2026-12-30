# Runs both benchmark configurations, one after the other. Usage:
#   powershell -File benchmarks\run.ps1 -Exe PATH\nexus-bench.exe -Tag NAME [-Rows N] [-Reps N]
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Tag,
      [int]$Rows = 10000000, [int]$Reps = 20, [string]$DuckDb = "tools\duckdb\duckdb.exe")
$self = [System.Diagnostics.Process]::GetCurrentProcess()
$all = $self.ProcessorAffinity
$common = @("--rows", $Rows, "--reps", $Reps, "--duckdb", $DuckDb)
try {
    # Children inherit affinity: both engines run on logical CPU 2, a P-core on
    # the i7-13700KF. Pick a performance core when running on other machines.
    $self.ProcessorAffinity = 4
    & $Exe @common --threads 1 --out "benchmarks\results\$Tag-1t.json"
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
} finally { $self.ProcessorAffinity = $all }
& $Exe @common --threads $env:NUMBER_OF_PROCESSORS --out "benchmarks\results\$Tag-all.json"
exit $LASTEXITCODE
