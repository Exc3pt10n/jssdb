# Stage 1 of docs/experiments/joint-choice.md on the i7-13700KF. Usage:
#   powershell -File benchmarks\experiment\run.ps1 -Exe PATH\jssdb-experiment.exe -Data DIR -DuckDb PATH\duckdb.exe
# DIR holds hits.csv and hits.duckdb from prepare.sql, and queries.tsv. Nothing else may run meanwhile.
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Data, [Parameter(Mandatory)][string]$DuckDb,
      [string]$Out = "benchmarks\results", [int]$CoreMask = 0xFFFF, [int]$Threads = 16)
$self = [System.Diagnostics.Process]::GetCurrentProcess()
$all = $self.ProcessorAffinity
try {
    # Children inherit this: the logical processors of the performance cores.
    $self.ProcessorAffinity = $CoreMask
    $env:MIMALLOC_PURGE_DELAY = "1000"  # giving memory back at once makes times jump, keeping it all needs too much
    & $Exe check --csv "$Data\hits.csv" --queries "$Data\queries.tsv" --db "$Data\hits.duckdb" --duckdb $DuckDb --threads $Threads
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    foreach ($w in "positive", "negative") {
        $file = "$Out\joint-choice-$w.tsv"
        # The queries of the negative control are so short that they need more rows to be measured well.
        $rows = if ($w -eq "negative") { 100000000 } else { 10000000 }
        & $Exe measure --workload $w --rows $rows --threads $Threads --out $file | Tee-Object -Variable report
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
        # Repair the setup before the main measurement if a control fails.
        if (-not ($report -match "control passed")) { exit 1 }
    }
    & $Exe measure --workload hits --csv "$Data\hits.csv" --queries "$Data\queries.tsv" --threads $Threads --out "$Out\joint-choice-hits.tsv"
} finally { $self.ProcessorAffinity = $all }
exit $LASTEXITCODE
