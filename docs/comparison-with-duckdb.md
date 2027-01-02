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

2 January 2027, a cloud machine with 4 threads, DuckDB 2.0.1, JSSDB at 0546add, before the work on speed (`benchmarks/results/duckdb-2027-01-02-cloud.tsv`, one run of the whole set).
Below 1, JSSDB is faster.

| Area | Mean ratio | JSSDB faster | More than twice as long |
|---|--:|--:|---|
| `reports` | 1.47 | 10 of 20 | `statistics` 99, `medians` 26, `one_document` 7.2, `large_documents` 2.7, `totals` 2.4, `top_customers` 2.3 |
| `planning` | 0.99 | 5 of 9 | `drop_a_version` 2.5, `plan_and_actual` 2.1 |
| `joins` | 1.09 | 7 of 22 | `q1` 2.2 |
| `large` | 1.32 | 2 of 10 | `since_a_day` 4.6, `largest_rows` 2.3, `two_regions` 2.1 |
| `changes` | 4.26 | 2 of 11 | `update_a_month` 20, `delete_a_month` 20, `merge_small` 9.7, `transform` 7.2, `merge_large` 6.7, `delete_scattered` 5.8, `update_from_table` 4.0, `totals_as_table` 4.0 |
| **Average** | **1.55** | 26 of 72 | 20 |

So the goal is not reached. All 72 results agree with DuckDB's.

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
  seconds whether everything works; its times say nothing. `DATA` needs about 15 GB and is kept for the next run.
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

