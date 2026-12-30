# Runs all benchmark configurations, one after the other. Usage:
#   powershell -File benchmarks\run.ps1 -Exe PATH\jssdb-bench.exe -Tag NAME [-Rows N] [-Reps N]
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Tag,
      [int]$Rows = 10000000, [int]$Reps = 20, [string]$DuckDb = "tools\duckdb\duckdb.exe",
      # Logical processors of the performance cores; defaults fit the i7-13700KF.
      [int]$CoreMask = 0xFFFF, [int]$Threads = 16)
$self = [System.Diagnostics.Process]::GetCurrentProcess()
$all = $self.ProcessorAffinity
$common = @("--rows", $Rows, "--reps", $Reps, "--duckdb", $DuckDb)
try {
    # Children inherit affinity: both engines run on logical CPU 2, a P-core on
    # the i7-13700KF. Pick a performance core when running on other machines.
    $self.ProcessorAffinity = 4
    & $Exe @common --threads 1 --out "benchmarks\results\$Tag-1t.json"
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    # Windows sometimes keeps unpinned threads on efficiency cores, which more than
    # doubles times, so the parallel run is confined to performance cores.
    $self.ProcessorAffinity = $CoreMask
    & $Exe @common --threads $Threads --out "benchmarks\results\$Tag-parallel.json"
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    & $Exe --rows $Rows --reps $Reps --threads $Threads --clients "1,4,8,16" --out "benchmarks\results\$Tag-clients.json"
} finally { $self.ProcessorAffinity = $all }
exit $LASTEXITCODE
