# Comparison with DuckDB

A fixed set of 72 queries stands for the work of JSSDB. It answers one question: is JSSDB on average at least as fast as DuckDB?
`benchmarks/duckdb/queries.sql` holds the queries, `data.sql` the made-up data, and `measure_duckdb` runs them.

## The goal

- **The average is at most 1.00.** For each query, the median time of JSSDB is divided by that of DuckDB. The mean of an area is the geometric mean of its
  ratios, and the average is the geometric mean of the five areas. So each area counts the same, however many queries it has, and a query that
  takes seconds counts as much as one that takes milliseconds: half the time on one makes up for twice the time on another.
- **No query takes more than twice as long as in DuckDB.** Without this rule, a good average could hide a query that nobody wants to wait for.

A query that fails or gives another result than DuckDB has no ratio. It is listed, and the goal is not reached while there is one.

## State

2 January 2027, DuckDB 2.0.1. Below 1, JSSDB is faster. "Before" is JSSDB before the work on speed (0546add with the measuring program), "morning" ab8013f and "now" a77c2cc, with
[faster loading and groupings on many threads](performance-results.md#many-threads). Each number is the mean of the runs of the whole set that are in brackets in the last line.

| Area | Cloud, 4 threads: before | morning | now | i7-13700KF, 16 threads: before | morning | now |
|---|--:|--:|--:|--:|--:|--:|
| `reports` | 1.44 | 0.66 | 0.68 | 1.27 | 0.57 | 0.54 |
| `planning` | 1.00 | 0.78 | 0.82 | 0.71 | 0.64 | 0.62 |
| `joins` | 1.08 | 0.56 | 0.56 | 0.84 | 0.52 | 0.52 |
| `large` | 1.32 | 0.76 | 0.78 | 2.71 | 1.88 | 0.85 |
| `changes` | 4.22 | 0.93 | 0.97 | 4.71 | 1.33 | 1.16 |
| **Average** | **1.54** | **0.73** | **0.75** | **1.57** | **0.86** | **0.70** |
| JSSDB faster, of 72 | 26, 28 | 55, 56 | 58 | 30, 34 | 48 to 50 | 56, 55 |
| More than twice as long | 20, 19 | 3, 3 | 4 | 21, 20 | 7 to 10 | 2, 1 |
| Runs | (2) | (2) | (1) | (2) | (3) | (2) |

- **The average is reached on both machines, the limit for single queries on neither.** All results agree with DuckDB's in every run.
- Above twice DuckDB's time on the PC: `update_a_month` in both runs (2.6), and `since_a_day` in one (2.2, then 1.4), which takes 2 to 4 ms and scatters.
- In the cloud: `update_a_month` and `plan_and_actual` 2.2, `large_documents` and `last_sale_of_each` 2.1. All but the last were above it in the morning, too; that one was at 1.9.
- The differences between morning and now in the cloud are within what runs scatter. `large`, repeated twice with each of the two in turn, came to 0.76 and 0.74 in the morning's version and 0.76 and 0.72 now.
- On the PC, `large/top_customers` fell from 2.9 to 0.4 s, `different_documents` from 3.1 to 1.2 s, `load_csv` and `load_parquet` from 0.9 to 0.4 s.
  Ratios of `delete_a_month` (1.2 to 1.3, now 1.7) and `update_from_table` (1.4, now 1.6 to 1.8) got worse. The cause was not examined.
- **The work on speed had this set before its eyes**, so other queries have probably gained less.
- Some times of JSSDB scatter widely on the PC, such as `last_month` from 1 to 37 ms, in every version. The cause is unknown.

The files are `benchmarks/results/duckdb-2027-01-02-*.tsv`. Those of the PC have the ratios of all runs and the times of the last one.

### Why `update_a_month` stays above twice DuckDB's time

It changes two of eleven columns in 212,000 neighboring rows. On 2 January 2027 it took 59 ms, DuckDB 22 (cloud, 4 cores, median of 5 rounds of 5 runs).

- **The log gets all columns of a changed row**, 8 bytes per number, here 18 MB. Writing and syncing that takes about 14 ms on this machine, 4 MB take 3 ms.
  The sync stays, because a confirmed change has to survive a power cut. All columns stay as well, because rows of a
  [damaged table](storage-design.md#damaged-table-files) are recovered from them.
- **An idea for the next change of the format:** pack the rows of large entries as in [table files](storage-design.md#compressed-table-files). In a trial these 18 MB became 3.6 MB, and
  packing took about as long as encoding them does now. That might save about 13 ms, an estimate that was not measured. Logs and the backups of them would be smaller, too. It is not worth a new format by itself: older programs could not open such a log.
- **Tried and left out:** joining the new rows once at the end, writing text straight from its dictionary, and checksums on several threads. All three together gained 5 % here and 1 % in
  `merge_large` and `update_from_table`, less than the runs scatter.

## The areas

| Area | Queries | Data | Memory for each of the two |
|---|--:|---|--:|
| `reports` | 20 | 10M sales with 11 columns, 5,000 items, 200,000 customers | 6 GiB |
| `planning` | 9 | the same, and a journal of 200,000 plan entries, as the platform keeps it | 6 GiB |
| `joins` | 22 | the queries of TPC-H at scale 5, 30M rows in the largest table | 6 GiB |
| `large` | 10 | 60M sales, 2M customers | 800 MiB |
| `changes` | 11 | loading 5M rows, and changing a table of 5M rows | 6 GiB |

- The set was written down and committed before it ran on the full data. **Do not change, drop or add a query because of its result**, or the average no longer
  means the same. A new set needs new measurements of both versions.
- `reports` has what the reports of the platform ask for: sums by one or several traits, joins with master data, shares, running totals, comparisons with the
  year before, medians, single documents.
- `planning` reads and writes plan entries: a form, plan against actual values, one entry, copying a year, spreading a total, dropping a version.
- The queries of TPC-H come from DuckDB when the data are made, because their license does not allow them in this repository. These are no TPC-H results.
- `large` has the queries of earlier measurements of [tables larger than memory](performance-results.md#tables-larger-than-memory).
- ClickBench is not part of it. Its license excludes commercial use, and the cloud machines cannot load its data.

## How it is measured

```
cargo build --release -p jssdb-cli --bins --example measure_duckdb
target/release/examples/measure_duckdb --jssdb target/release/jssdb --duckdb PATH/duckdb --dir DATA --out FILE.tsv
```

- `--area NAME` and `--only TEXT` select queries, `--reps N` sets the runs (default 5), `--threads N` the threads (default: all). `--small` takes a hundredth of the rows, to see in
  seconds whether everything works; its times say nothing. `DATA` needs about 10 GB and is kept for the next run.
- Without internet access for DuckDB's extensions, `--tpch FILE` names the extension `tpch`, and `--tpch-duckdb EXE` a DuckDB of the version that it is made for.
  Both are on PyPI as `duckdb-extension-tpch` and `duckdb-cli`.
- **Both programs run as they do for users**: JSSDB as `jssdb serve` with PostgreSQL's protocol, DuckDB as its command line with a database file. The time goes from sending the text of a
  query to its last row, so it includes the way of the answer for both. Changes are durable when they are answered, in both.
- **Side by side**: each query runs on one and then on the other, and who goes first changes from round to round. So a machine that gets slower or faster hits both.
- One round warms up, then 5 count, and their median is taken. The databases are made anew for each area.
- The warm-up compares all results, for changes those of a query on the changed table.
- Both get the same threads and the same total memory. JSSDB divides it into half for columns that it keeps (`--cache`) and half for a query (`--memory`).

**Compare only ratios**, and only of complete runs on the same kind of machine. In the cloud, times differ from hour to hour.

`benchmarks/duckdb/run.ps1` does all of it on Windows, confined to the performance cores. It refuses to start while the processor is busy.

## What it does not show

- The first query after a start, when columns are still on disk. The warm-up leaves that out for both.
- Many people at once, see [clients](performance-results.md#concurrent-clients-and-memory-limits).
- The memory limits are those that the programs keep by themselves. The pages that the system keeps of files come on top, for both. Measurements with a hard limit are
  [here](performance-results.md#reports-on-tables-larger-than-memory).
- The data are made up. Real ones compress differently, and have more empty values.
- DuckDB's sums of floats are not exact, those of JSSDB are. Two queries contain such a sum or average of a float column.
- DuckDB runs with its default settings besides threads and memory. Somebody who knows it well may get more out of it.
- A checkpoint of JSSDB runs beside the next queries, DuckDB's inside the statement that causes it.

