# Performance results

30 December 2026, i7-13700KF, Windows 11, Rust 1.101.0, DuckDB v2.0.1, 10M rows, 20
repetitions unless noted. Medians in milliseconds; above 1 in the last column means JSSDB is
faster. Every result matched DuckDB's. Read the
[known biases](benchmark-methodology.md#known-biases) first: this is a small query set that
JSSDB was tuned on. Raw numbers are in `benchmarks/results`. The comparison with
DuckDB and the concurrent clients were measured after the January 2027 sprint. The sections on the JIT, the GPU, the automatic choice, the
layout, persistence and estimates are from before it, so their times for `join` and `sort_1pct` are out of date. Sections with a date of their own were measured
on shared cloud machines. What they made faster was not measured again on the PC above.

## Against DuckDB: one thread, pinned

`sprint-2027-01-1t.json`, vectorized backend.

| Query | JSSDB | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|
| `sum_int` | 4.12 | 4.21 | 6.41 | 6.52 | 1.56 |
| `sum_float` | 7.00 | 7.19 | 8.39 | 8.48 | 1.20 |
| `filter_1pct` | 7.71 | 7.86 | 16.31 | 16.56 | 2.12 |
| `filter_50pct` | 6.79 | 6.91 | 18.15 | 18.48 | 2.67 |
| `filter_none_match` | 0.02 | 0.02 | 0.27 | 0.30 | 15.23 |
| `filter_clustered` | 0.08 | 0.11 | 0.54 | 0.57 | 6.57 |
| `q6_like` | 23.06 | 23.41 | 37.89 | 39.55 | 1.64 |
| `group_1000_int` | 32.99 | 33.51 | 39.45 | 41.27 | 1.20 |
| `group_5_text` | 40.33 | 41.12 | 201 | 201 | 4.97 |
| `filter_text` | 8.19 | 8.76 | 96.43 | 96.89 | 11.78 |
| `group_5_text_int` | 30.80 | 31.45 | 201 | 201 | 6.52 |
| `group_many` | 118 | 122 | 286 | 292 | 2.42 |
| `join` | 23.35 | 25.06 | 43.53 | 44.86 | 1.86 |
| `top_10` | 6.31 | 6.60 | 20.44 | 20.65 | 3.24 |
| `sort_1pct` | 14.96 | 15.71 | 30.96 | 31.34 | 2.07 |

## Against DuckDB: 16 threads on 8 performance cores

`sprint-2027-01-parallel.json`, vectorized backend.

| Query | JSSDB | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|
| `sum_int` | 1.37 | 1.47 | 1.62 | 1.82 | 1.18 |
| `sum_float` | 1.53 | 1.87 | 1.60 | 1.67 | 1.05 |
| `filter_1pct` | 1.93 | 2.06 | 2.60 | 2.82 | 1.35 |
| `filter_50pct` | 1.99 | 2.05 | 3.09 | 3.18 | 1.55 |
| `filter_none_match` | 0.03 | 0.03 | 0.30 | 0.31 | 9.66 |
| `filter_clustered` | 0.10 | 0.14 | 0.59 | 0.70 | 5.65 |
| `q6_like` | 4.58 | 4.72 | 6.00 | 6.14 | 1.31 |
| `group_1000_int` | 5.02 | 5.18 | 6.27 | 6.50 | 1.25 |
| `group_5_text` | 5.22 | 5.36 | 19.30 | 20.38 | 3.70 |
| `filter_text` | 1.65 | 1.84 | 10.04 | 10.37 | 6.08 |
| `group_5_text_int` | 4.14 | 4.30 | 20.07 | 20.72 | 4.84 |
| `group_many` | 30.74 | 36.35 | 42.14 | 44.11 | 1.37 |
| `join` | 5.39 | 5.82 | 17.09 | 18.79 | 3.17 |
| `top_10` | 1.61 | 1.72 | 3.39 | 3.52 | 2.10 |
| `sort_1pct` | 3.63 | 3.72 | 8.29 | 8.55 | 2.28 |

- **No longer behind**: `join` was at 0.63 on one thread and 0.79 on 16, `sort_1pct` at 0.59 on 16, before
  the join build and the full sort were rewritten. A repeated run gave 1.64 and 2.92 for the join, and
  2.34 for the sort.
- **Level in parallel**: `sum_float`, 1.05 and 1.22 in two runs.
- **Unchanged code moves too**: `filter_1pct` and `filter_50pct` were level with DuckDB in the runs before,
  although their code hardly changed. Differences of this size depend on the program and the day.
- **Text** queries win through the dictionary. DuckDB's column is a plain `VARCHAR`. An earlier
  one-thread run with an `ENUM` column took 28 ms for `group_5_text` and 16 ms for
  `filter_text` (`dictionary-experiment.txt`), so like for like JSSDB wins only the filter.

## JIT

`jit.txt`; compiled kernels in the cache, against the vectorized backend.
"All" means 24 threads on the 16 logical processors of the performance cores.

| 10M rows | Compile | JIT, 1 thread | Vectorized, 1 | JIT, all | Vectorized, all |
|---|--:|--:|--:|--:|--:|
| `sum_int` | 0.13 | 5.38 | 5.10 | 1.11 | 1.10 |
| `sum_float` | 0.25 | 13.01 | 6.54 | 1.86 | 1.26 |
| `filter_50` | 0.17 | 7.43 | 7.17 | 2.15 | 2.21 |
| `q6_like` | 0.38 | 18.47 | 22.27 | 3.55 | 4.43 |
| `arithmetic` | 0.34 | 23.22 | 56.02 | 3.17 | 6.61 |

Compiling pays for arithmetic: on one thread `arithmetic` gains on its first execution from
about 0.1M rows and `q6_like` from about 1M (0.6M in the run before). Plain sums and filters
never gain. This agrees with published findings that compiled code wins on computation.

## GPU

`gpu.txt`; end-to-end times on 10M rows, results included, against the vectorized backend on
24 threads, confined to the performance cores. "Cold" uploads the columns first. Compiling a shader takes another 13 to 16 ms once.

| 10M rows | CPU | GPU cold | GPU resident |
|---|--:|--:|--:|
| `sum_int` | 1.21 | 8.51 | 0.23 |
| `filter_1pct_sum` | 2.01 | 22.97 | 0.30 |
| `count_4_predicates` | 3.17 | 30.02 | 0.43 |
| `sum_float_exact` | 1.36 | 8.86 | 0.72 |
| `group_100_sum` | 4.53 | 22.75 | 0.33 |

With data on the device the GPU is 2 to 14 times faster; with the transfer it is 5 to 11 times
slower. At 100,000 rows the CPU wins even against resident data.

## Automatic choice of backend

`engine.json`; the 15 queries in turn, 200 passes, against always using the vectorized backend.
The totals include planning, compiling, transfers and exploration. "Vectorized"
and "auto" are medians of the second half of the passes; the JIT and the GPU were timed on their
own, 12 runs in a row.

| Query | Vectorized | JIT | GPU resident | Auto |
|---|--:|--:|--:|--:|
| `sum_int` | 1.44 | 1.06 | 0.32 | 1.47 |
| `sum_float` | 1.48 | 1.87 | 1.00 | 1.43 |
| `filter_1pct` | 1.99 | 2.10 | 0.57 | 2.29 |
| `filter_50pct` | 2.14 | 2.19 | 0.83 | 2.23 |
| `filter_none_match` | 0.05 | 0.19 | 0.48 | 0.23 |
| `filter_clustered` | 0.14 | 0.36 | 0.72 | 0.33 |
| `q6_like` | 4.61 | 4.88 | – | 4.73 |
| `group_1000_int` | 4.76 | 2.58 | 1.00 | 3.04 |
| `group_5_text` | 5.24 | 3.92 | 0.98 | 2.93 |
| `filter_text` | 1.85 | 2.05 | 1.19 | 1.45 |
| `group_5_text_int` | 4.24 | 1.78 | 1.00 | 1.04 |
| `group_many` | 16.73 | – | – | 16.82 |
| `join` | 19.35 | – | – | 19.83 |
| `top_10` | 1.98 | – | – | 1.99 |
| `sort_1pct` | 15.96 | – | – | 13.90 |

| Passes | Vectorized, total | Auto, total |
|--:|--:|--:|
| 1 | 102 | 101 |
| 10 | 948 | 998 |
| 40 | 3452 | 3304 |
| 100 | 8508 | 7867 |
| 200 | 16850 | 15382 |

- The one-time costs are recovered between 10 and 40 passes. After 200 the total is 9% lower;
  another run with another calibration gave the same.
- The choice is far from ideal. A GPU that is used only now and then answers more slowly than
  one kept busy, and the 10% adoption margin and the exploration budget keep several queries
  from moving to it.
- Queries answered by zone maps alone get slower, since planning costs more than running them.

## Layout

Sorting `t` by the column that most filters use takes 3.6 s (`clustered-parallel.json`):

| Query | As loaded | Sorted |
|---|--:|--:|
| `filter_1pct` | 2.71 | 0.07 |
| `filter_50pct` | 3.02 | 1.44 |
| `q6_like` | 5.26 | 1.69 |
| `top_10` | 1.58 | 0.40 |
| `sort_1pct` | 14.04 | 12.01 |
| `filter_clustered` | 0.09 | 1.02 |

One pass over all queries gets about 10 ms faster, so sorting repays itself after some 380
passes. The advisor rejected it in the 200-pass run, which was right for that length.

Dictionary-encoding `t.s` shrinks it from 141 to 38 MiB in 0.16 s. One `group_5_text` on one
thread saves more than that.

## Concurrent clients and memory limits

`sprint-2027-01-clients.json`; a mix of all queries.

| Clients | Threads each | Queries/s | Median | p95 |
|--:|--:|--:|--:|--:|
| 1 | 16 | 209 | 2.2 | 19 |
| 4 | 16 | 325 | 8.9 | 38 |
| 4 | 4 | 330 | 6.0 | 58 |
| 8 | 16 | 287 | 17 | 97 |
| 8 | 2 | 304 | 12 | 140 |
| 16 | 16 | 120 | 22 | 945 |
| 16 | 1 | 218 | 24 | 570 |

Throughput peaks at 4 to 8 clients. With 16, giving each all threads halves it.

The server therefore limits [how many queries run at once](server.md#many-clients-at-once) and splits
the threads between them. `admission-clients-1m.json` and `admission-clients-10m.json`, on all cores with
24 threads, the default there, in queries/s and p95 in ms including the wait:

| Clients | Queries at once | Threads each | 1M rows | p95 | 10M rows | p95 |
|--:|--:|---|--:|--:|--:|--:|
| 16 | 16 | 24 | 1,892 | 43 | 121 | 843 |
| 16 | 4 | 24 | 2,206 | 12 | 172 | 201 |
| 16 | 4 | split | 3,228 | 8.4 | 370 | 81 |
| **16** | **8** | **split** | **4,538** | **9.0** | **356** | **150** |
| 16 | 16 | split | 5,072 | 9.6 | 235 | 497 |
| 32 | 32 | 24 | 1,517 | 115 | 59 | 3,965 |
| 32 | 4 | split | 2,925 | 16 | 331 | 140 |
| **32** | **8** | **split** | **4,198** | **13** | **340** | **205** |
| 32 | 32 | split | 5,543 | 24 | 246 | 977 |

With the default of 8, 16 clients get 2.4 to 2.9 times the throughput and 32 get 2.8 to 5.8 times.
Small tables would gain a little more from no limit, large ones from a lower one. With 16 threads
confined to the performance cores the gain at 10M rows is small: 331 against 297 to 314. All of this was measured
inside one process with the server's gate, without the network. The automatic backend choice was not measured.

Trials of [short queries](server.md#many-clients-at-once) came later and were **not measured on this machine**. A
rough comparison on a shared cloud machine with 4 threads and 2M rows, one run of 10 to 12 s each: a short
filter query every 70 ms, beside 12 clients with joins of about a second. Times in ms, the wait included:

| | Trials | Median | p95 | Joins/s |
|---|---|--:|--:|--:|
| `filter_clustered`, only the gate | none | 773 | 1,208 | 5.7 |
| | 100 ms | 129 | 317 | 5.1 |
| similar SQL over TCP, `jssdb serve` | none | 701 | 1,042 | 6.3 |
| | 100 ms | 118 | 324 | 5.3 |

So a short query usually still waits its 100 ms, and the long ones pay for the failed trials: 10 to 16% fewer
joins here. The mix of all queries with 16 clients did not change measurably. `--clients` now measures the
gate both ways.

`group_many` (2M groups, 10M rows) takes 39 to 41 ms with a memory limit of 256 MiB or more and is refused at 128 MiB.

Counting the memory costs little. Alternating the programs before and after at 10M rows, most queries
changed by less than 2%, `sort_1pct` got 2 to 9% slower on one thread and 6% on 16, and `group_many` 4%
on one thread. Larger differences came and went with both programs.

## Grouping

31 December 2026, a shared 4-core cloud machine (Xeon, 2.3 GHz, Linux), 4 threads, 10M rows, medians of 5 to 7
runs in ms. The program is `measure_grouping.rs` in `crates/jssdb-cli/examples`; its results matched DuckDB's.

| Query | Before | Now | DuckDB 2.0.1 |
|---|--:|--:|--:|
| `text_int` | 109 | 15 | 50 |
| `text` | 14 | 9 | 41 |
| `int` | 23 | 15 | 12 |
| `three_keys` | 127 | 25 | 81 |
| `filtered` | 17 | 14 | 39 |
| `float` | 144 | 35 | 51 |
| `min_max` | 125 | 22 | 54 |
| `join` | 149 | 23 | 94 |
| `report` | 117 | 28 | 90 |
| `union` | 110 | 15 | 57 |
| `customers` | 51 | 24 | 72 |
| `many_two` | 669 | 145 | 418 |
| `many_one` | 4489 | 192 | 163 |
| `plain_text` | 995 | 294 | 178 |

`report` and `union` have no true starting value: theirs is from after keys were packed, but before unions were
read in place, from 3 runs. DuckDB stays ahead with nearly unique keys (`many_one`), with 2M plain texts (`plain_text`)
and slightly with 12 groups of one integer. The 22 TPC-H-like queries at scale 1 fell from 1039 to 816 ms in
total, against 609 for DuckDB. **None of this was measured on the machine of the other sections**, whose tables
show the older grouping.

## Narrow numbers

31 December 2026, the same cloud machine, 4 threads, before and after numbers are stored in 1, 2 or 4 bytes. Two runs of each program
in turn, medians of 15 (`jssdb-bench`, 5M rows) and 9 (`measure_grouping`, 10M rows) executions, in ms.

The number columns of `jssdb-bench` shrink from 237 to 80 MiB. One column takes 8 to 36 ms to convert, on one thread.

| Query | Before | Now |
|---|--:|--:|
| `sum_int` | 0.65 to 0.85 | 0.73 to 0.74 |
| `sum_float` | 1.16 to 1.23 | 1.65 to 1.68 |
| `filter_1pct` | 1.19 to 1.21 | 1.02 |
| `filter_clustered` | 0.10 | 0.13 |
| `q6_like` | 5.7 to 6.0 | 5.5 to 5.8 |
| `group_5_text` | 5.7 to 5.8 | 6.3 |
| `join` in `jssdb-bench` | 8.5 to 8.8 | 8.1 to 9.5 |
| `top_10` | 1.08 to 1.24 | 1.12 to 1.22 |
| `sort_1pct` | 2.9 to 3.0 | 2.6 to 2.7 |
| `text_int` | 13.4 to 13.6 | 10.6 to 11.2 |
| `filtered` | 12.7 to 13.2 | 7.6 to 7.8 |
| `float` | 22.7 to 23.5 | 21.6 to 23.3 |
| `report` | 23.7 | 19.3 to 20.0 |

The remaining queries are within the noise or faster. The clear losses are the sum of one float column, which now needs a division per
row, `filter_clustered` and `group_5_text`. GPU speed was not measured.

**JIT kernels**, warm, plain against narrow in the same build (`measure.rs` in `crates/jssdb-jit/examples`, with and without
`--plain`), two runs each:

| Query | 10M rows, 4 threads | 100,000 rows, 1 thread |
|---|--:|--:|
| `sum_int` | 1.31 to 1.41, now 1.11 to 1.14 | 0.04, now 0.04 |
| `sum_float` | 4.3 to 6.4, now 5.3 to 5.4 | 0.15, now 0.20 |
| `filter_50` | 5.4 to 5.6, now 1.8 to 1.9 | 0.07, now 0.07 |
| `q6_like` | 12.4 to 13.2, now 5.4 to 5.5 | 0.20, now 0.19 |
| `group_int` | 6.5 to 6.8, now 2.8 | 0.16, now 0.15 |
| `arithmetic` | 11.3 to 13.3, now 11.0 to 11.1 | 0.29, now 0.43 |

Large tables gain, because less is read from memory. In a table that fits the cache, only the division for each float
remains, about 0.5 ns per value.

## Persistence

`persist.txt`; 1M rows, one run: create 30 ms, durable append of 100 rows 2.1 ms at the median and
3.5 ms at the 99th percentile, open with a log 43 ms, checkpoint 35 ms.

## Loading on demand

31 December 2026, a cloud machine with 4 cores, before and after columns are loaded only when a query needs them. One table with 5M rows
and 16 columns (12 integers, a float, two texts), 648 MB on disk. The files were in the page cache of the
system, so reading from a disk comes on top in both cases.

One command (`jssdb sql`), best of three, with its peak memory:

| Command | Before | Now |
|---|--:|--:|
| `schema`, which only opens | 0.78 s, 340 MiB | 2 ms, 13 MiB |
| sum of one column | 0.78 s, 340 MiB | 54 ms, 64 MiB |
| sum by a text | 0.78 s, 340 MiB | 52 ms, 65 MiB |
| sums of six columns | 0.78 s, 340 MiB | 117 ms, 198 MiB |
| `INSERT ... SELECT` that reads all columns | 0.78 s, 340 MiB | 323 ms, 345 MiB |

In a running server (`jssdb serve`), one run, first, second and third execution in ms, and the memory of the process after it:

| Query | Before | Now | Now with `--cache 40` |
|---|--:|--:|--:|
| ready after the start | 787, 338 MiB | 3, 5 MiB | 2, 5 MiB |
| sum of one column | 5.3, 1.4, 1.2 | 52, 1.6, 1.4 (27 MiB) | 49, 1.3, 1.9 (27 MiB) |
| sum by a text | 7.7, 7.2, 6.1 | 52, 7.2, 8.1 (86 MiB) | 48, 36, 47 (68 MiB) |
| sums of six columns | 5.7, 5.0, 7.1 | 114, 5.3, 5.1 (151 MiB) | 108, 55, 54 (122 MiB) |

The first query on a column pays for loading it, later ones are as fast as before. With a limit below what a query reads, it pays each
time. The first `INSERT ... SELECT` of a whole row took 264 ms instead of 53, as it loads the remaining columns; afterwards the memory is the same as before.

Entries of the platform's planning (`measure_planning`, 5M rows, four runs of each program in turn) take as long as before: medians of
20.1 to 23.0 ms against 19.3 to 22.9 with all sums anew, and 11.7 to 13.0 against 11.5 to 12.3 with the sums of the actual values kept.

## Tables larger than memory

31 December 2026, a cloud machine with 4 threads. A made-up table of goods movements with 60M rows and 8 columns (3.5 GB as CSV), 5,000 articles
and 2M customers. A control group limits each process to 1 GiB, *with* the pages that the system keeps of files, and the
files were dropped from memory before each run. JSSDB with `--cache 400 --memory 400`, DuckDB 2.0.1 with `memory_limit` 700 MB. One run each, in seconds.

| | JSSDB | DuckDB |
|---|--:|--:|
| Import of the CSV file | 20.5 | 13.3 |
| Size of the database | 4.3 GB | 0.9 GB |
| Three sums by region | 1.15 | 0.40 |
| Sum since a date | 0.49 | 0.14 |
| Sum of a range of ids | 0.35 | 0.12 |
| Sums by year, month and article group (join) | 1.39 | 0.46 |
| Sums by country (join with 2M customers) | 0.97 | 1.49 |
| Sums of 2M customers, the 5 largest | 5.7 | 3.5 |
| The 5 largest rows | 2.0 | 0.3 |
| Count of 60M different texts | 15.5 | 4.8 |
| The table joined with itself | 4.5 | 3.7 |

Before, the import and all queries with large groupings and joins failed under this limit. DuckDB is ahead mostly because it compresses its file, which then fits
into the limit, while JSSDB read 8 bytes per number then. That has [changed](#compressed-table-files) since.

Appending the same 60M rows once more took 34 s, a checkpoint of the then 120M rows (8.5 GB) 24 s, and four aggregates over them, one of them
`count(DISTINCT kunde)`, 5.4 s, all with the same limit.

Changing the table, with the same limit, in seconds. All sums agree with those of the whole table.

| | JSSDB |
|---|--:|
| `CREATE TABLE AS`, 60M rows, 6 columns with a join | 17.6 |
| `CREATE TABLE AS`, a grouping with 60M groups | 52 |
| `INSERT ... SELECT` of 57M rows into 60M | 24 |
| `UPDATE` of 1,000 neighboring rows | 1.2 |
| `UPDATE` of 3M scattered rows | 17 |
| `UPDATE` of all rows | 48 |
| `DELETE` of 4.6M scattered rows | 3 to 4 |

A `DELETE` of 28M scattered rows at once is refused, in several steps it works.

With 5M rows, which fit, eight of these queries take as long as before (best of 9 to 12 runs, differences in both directions within the spread of 5 to 10 %).

### Through the platform

31 December 2026, the same machine, limit and file: `rohdaten`, `bewegungen` computed from them with a check of each row, and 5,000 articles
as a `bestand`. One run each. The sums are those that DuckDB finds in the file.

| `jssdb app ...` | Seconds | Resident memory |
|---|--:|--:|
| `ausfuehren`, 60M rows for the first time | 145 | 446 MB |
| `ausfuehren` with nothing new | 7 | 315 MB |
| `ausfuehren`, a second delivery of 10M rows | 59 | 826 MB |
| `ausfuehren` after a change of the model, 70M rows | 118 | 488 MB |
| `bericht`, sums by article group or region | 3 | 335 MB |
| `ausfuehren`, another file with 12M rows of three columns | 15 | 574 MB |
| the same file into a `bestand` with 12M keys | 26 | 633 MB |
| a second file with other values for all of them and 100,000 more | 42 | 805 MB |
| the 12M rows from PostgreSQL 16 on the same machine, into a `bestand` | 34 | 635 MB |
| the same once more, nothing has changed | 21 | 417 MB |
| `vorschlag` for the file with 60M rows, with copying it into the project | 27 | 128 MB |

Before, the file with 12M rows could not be loaded, neither with this limit nor with 16 GB, as the query that computes the table needed more than
2 GiB. Where there is room, JSSDB takes it: with 16 GB the last run takes 18 s and 3.9 GB. 2M rows take as long as before (6.4 to 6.9 s for both).

A `bestand` was a single map of all keys, now several threads fill one for each part. With 16 GB, 12M keys from PostgreSQL take 40 s and 4.3 GB instead of 65 s and
6.6 GB, and a file with 1M keys 2.2 to 2.3 s instead of 3.5 to 4.5 s. 100,000 keys take 0.23 s both ways (medians of 24 runs).

## Compressed table files

31 December 2026, a cloud machine with 4 threads. The same program before and after [table files are compressed](storage-design.md#compressed-table-files), and DuckDB 2.0.1.

| Size of the database | Before | Now | DuckDB |
|---|--:|--:|--:|
| TPC-H, scale 1 | 1,122 MiB | 257 MiB | 267 MiB |
| Goods movements, 60M rows and 2M customers | 4,125 MiB | 654 MiB | 839 MiB |

The goods movements are made up, and the document number in them (`B0000004711`) compresses to almost nothing, which real ones would not do to this degree.
The text of TPC-H is made up too, but its free comments take most of the space.

The goods movements with a limit of 1 GiB for each process, *with* the pages that the system keeps of files, which were dropped from memory before each run.
`--cache 400 --memory 400`, DuckDB with `memory_limit` 700 MB. The better of two runs, in seconds; the import once.

| | Before | Now | DuckDB |
|---|--:|--:|--:|
| Import of the CSV file | 24.5 | 18.3 | 17.7 |
| Three sums by region | 1.37 | 0.97 | 0.58 |
| Sum since a date | 0.60 | 0.10 | 0.21 |
| Sum of a range of ids | 0.49 | 0.06 | 0.18 |
| Sums by year, month and article group (join) | 1.91 | 0.93 | 0.65 |
| Sums by country (join with 2M customers) | 1.30 | 0.64 | 2.66 |
| Sums of 2M customers, the 5 largest | 6.9 | 5.6 | 4.1 |
| The 5 largest rows | 2.1 | 1.6 | 0.4 |
| Count of 60M different texts | 18.3 | 17.6 | 6.1 |
| The table joined with itself | 4.8 | 3.6 | 6.0 |

The two sums over a part of the table gain most, because the smallest and largest numbers of the pieces no longer have to be found by reading the column.
What is left in the others is work on the rows, not reading. The disk of this machine reads about 2 GB per second; a slower one gains more.

Tables that fit into memory: a query on loaded columns runs on the same arrays as before. Loading them is faster (20M rows, files in the page cache, ms): integers 134 to 153 instead of
225 to 256, prices 273 instead of 342, document numbers 540 instead of 760. The 22 queries of TPC-H at scale 1, each as a command that loads its columns first, take 15.0 s
instead of 15.2 s in total, single ones between 27 % less and 10 % more; many of them do not last long enough to tell. Creating a table of 1M rows takes 9 to 12 ms instead of 35 to 41, a checkpoint of it 45 to 50
instead of 74 to 83 (`measure` in `jssdb-persist`, two runs).

## Commands and the server through the optimizer

31 December 2026, a cloud machine with 4 threads. Before, `jssdb sql`, `jssdb run`, `jssdb serve` with either protocol and statements that store the
result of a query ran plans as written, unless `--backend auto` was given. The 22 TPC-H-like queries at scale 1, each as a command of its own that
also loads its columns, best of 3 runs in ms:

| | Before | Now |
|---|--:|--:|
| All 22 queries | 17590 | 3734 |
| q21 | 6779 | 247 |
| q7 | 2652 | 210 |
| q9 | 1602 | 314 |
| q8 | 1291 | 215 |
| q1 (one table, not rewritten) | 260 | 272 |

With `--memory 300 --cache 60`, so that large columns are read in pieces, no query got more than 20 ms slower, and most joins got faster (q10 2370 to 308 ms, q21 2563 to 1109).
A query on a small table still takes 4 ms as a command.

## Many different texts, and the largest rows

31 December 2026, the goods movements of [Compressed table files](#compressed-table-files) (60M rows, 2M customers), 4 threads. Each query is a command of
its own that finds nothing of the table in memory. The better of two runs with a limit of 1 GiB for each process and its pages, `--cache 400 --memory 400`, DuckDB 2.0.0 with
`memory_limit` 700 MB; then the best of three without that limit and with the defaults of `jssdb sql`. In seconds.

| | Before | Now | DuckDB | Before, no limit | Now, no limit |
|---|--:|--:|--:|--:|--:|
| Count of 60M different texts | 15.0 | 3.7 | 3.4 | 16.9 | 6.3 |
| The 5 largest rows | 1.4 | 0.25 | 0.25 | 2.5 | 2.4 |
| Sums of 2M customers, the 5 largest | 3.4 | 3.2 | 2.3 | 3.6 | 3.3 |
| The table joined with itself | 4.0 | 2.0 | 3.2 | 1.0 | 0.8 |
| Three sums by region | 0.72 | 0.71 | 0.53 | 1.3 | 1.3 |

- Without the limit most of the time of the 5 largest rows is spent on loading three whole columns, which later queries then find in memory.
- The join varies: with the limit, runs of both versions now and then take 6 to 19 s, when the system gives pages back.
- DuckDB took 6.1 s for the count in earlier runs on the same machine, so its lead there is not certain.
- The 22 TPC-H-like queries as commands take 3.8 s in total before and 3.7 s after.

## Reports on tables larger than memory

1 January 2027, the goods movements of [Compressed table files](#compressed-table-files) (60M rows, 5,000 articles, 2M customers), a cloud machine with 4 threads, and a
limit of 1 GiB for each process and its pages. `--cache 400 --memory 400`, DuckDB 2.0.1 with `memory_limit` 700 MB. Cold: a process of its own, with the
files dropped from memory, one run. Warm: the best of the 2nd to 4th run in one process, for JSSDB the server. In seconds.

| | Cold: before | now | DuckDB | Warm: before | now | DuckDB |
|---|--:|--:|--:|--:|--:|--:|
| Three sums by region | 0.56 | 0.42 | 0.31 | 0.37 | 0.24 | 0.07 |
| The same for two regions and large quantities | 0.54 | 0.43 | 0.30 | 0.36 | 0.21 | 0.06 |
| Sum since a date | 0.07 | 0.06 | 0.13 | 0.04 | 0.03 | 0.01 |
| Sums by year, month and article group (join) | 0.66 | 0.39 | 0.34 | 0.56 | 0.35 | 0.14 |
| Sums by country (join with 2M customers) | 0.46 | 0.44 | 1.01 | 0.53 | 0.36 | 0.64 |
| Sums by article group for two countries since a date (two joins) | 0.89 | 0.26 | 0.32 | 2.27 | 0.17 | 0.08 |
| Sums of 2M customers, the 5 largest | 4.28 | 1.62 | 2.84 | 5.60 | 1.64 | 2.37 |
| Quantities by customer and article in one year, the 5 largest | 1.14 | 0.43 | 0.45 | 1.20 | 0.38 | 0.28 |
| The 5 largest rows | 0.22 | 0.17 | 0.16 | 0.15 | 0.09 | 0.02 |
| Count of 60M different texts | 3.89 | 2.82 | 3.41 | 6.61 | 2.95 | 3.45 |

What was slow:

- Checksums of the blocks took up to 30 % of a scan. CPUs have instructions for them.
- Year and month of a date took a third of the time of the report that groups by them.
- Nothing was known about columns that are not loaded, and conditions on them were taken to match hardly any row. So a join put 24M movements into its hash table instead of
  200,000 customers, and then into temporary files. Now [a few parts of them are read](optimizer-design.md#estimates) first.
- Groupings with temporary files made their hash tables as large as if each row was a new group, which did not fit into the caches, and first filled the memory in
  vain. Each page of a new table was also handed out by the system twice, which interrupts all threads.

DuckDB stays ahead when it finds the columns in memory: 2 to 5 times as fast for scans with few groups. It keeps them compressed, and computes on them faster than JSSDB,
which unpacks and checks the pieces for each query. Cold, most of these differences are small.

With 5M rows, which fit, the same ten queries take 4 to 24 % less time than before (best of 7).

### Where the rest of the time goes

Later the same day, warm, in seconds. "All in memory" is the same data and query with 12 GB instead of 1 GiB, so that all columns are loaded.

| | 1 GiB: before | now | DuckDB | All in memory: JSSDB | DuckDB |
|---|--:|--:|--:|--:|--:|
| Three sums by region | 0.24 | 0.21 | 0.08 | 0.12 | 0.08 |
| The same for two regions and large quantities | 0.21 | 0.16 | 0.06 | 0.06 | 0.09 |
| Sums by year, month and article group (join) | 0.34 | 0.27 | 0.15 | 0.21 | 0.17 |
| Sums by country (join with 2M customers) | 0.41 | 0.29 | | | |
| Count by article group and country (join) | 0.18 | 0.14 | 0.08 | 0.07 | 0.08 |

So grouping and adding are nearly as fast as in DuckDB, and most of the distance comes from reading in pieces. A quarter of the CPU time there was spent in the
system: each piece got new memory, which is cleared first and given back afterwards, 71,000 pages per query. Now a thread uses the memory of one piece for the next,
and a piece is unpacked from its block without being copied first.

What is left of the three sums: about 22 % unpacking, 11 % copying and reading, 2 % checksums, and the rest grouping and adding, which 8-byte values make slower than
the narrow ones of loaded columns. Writing the sums more tightly was tried and changed nothing. To catch up, batches would have to refer to pieces with narrow numbers
instead of copies with 8 bytes each. That touches how batches are built and every operator that reads them.

### Pieces as narrow numbers

2 January 2027, same data and limits, another machine of the same kind. Warm, best of three, in seconds. Numbers of up to 32 bits are unpacked eight at a time
(0.13 instead of 1.5 ns each), stay narrow, and batches share the memory of the piece. Decimals become floats without a division.

| | Before | Now | DuckDB |
|---|--:|--:|--:|
| Three sums by region | 0.25 | 0.20 | 0.10 |
| The same for two regions and large quantities | 0.19 | 0.15 | 0.08 |
| Sums by year, month and article group (join) | 0.35 | 0.33 | 0.20 |
| Sums by article group for two countries since a date (two joins) | 0.17 | 0.13 | 0.14 |
| Quantities by customer and article in one year, the 5 largest | 0.46 | 0.43 | 0.35 |
| The 5 largest rows | 0.09 | 0.09 | 0.03 |
| Sum since a date | 0.02 | 0.02 | 0.01 |

### Sums of few groups, filters and first rows

Later the same day, with the queries of the [comparison with DuckDB](comparison-with-duckdb.md), area `large`: 60M rows, 800 MiB for each of the two, medians of 5 in ms. "Before" is that
comparison's first run, on another machine of the same kind, so compare the ratios.

| | Before: JSSDB | DuckDB | Ratio | Now: JSSDB | DuckDB | Ratio |
|---|--:|--:|--:|--:|--:|--:|
| `by_region` | 201 | 118 | 1.70 | 105 | 114 | 0.92 |
| `since_a_day` | 21.5 | 4.7 | 4.58 | 6.1 | 4.3 | 1.42 |
| `two_regions` | 160 | 75 | 2.13 | 80 | 78 | 1.02 |
| `month_and_group` | 301 | 298 | 1.01 | 186 | 313 | 0.59 |
| `by_country` | 281 | 838 | 0.33 | 230 | 742 | 0.31 |
| `star` | 155 | 122 | 1.27 | 95 | 121 | 0.79 |
| `top_customers` | 1072 | 1352 | 0.79 | 715 | 1202 | 0.59 |
| `customer_and_item` | 421 | 418 | 1.01 | 391 | 391 | 1.00 |
| `largest_rows` | 76 | 32 | 2.35 | 24 | 29 | 0.85 |
| `different_documents` | 2133 | 1774 | 1.20 | 2055 | 1747 | 1.18 |
| **Mean** | | | **1.32** | | | **0.81** |

What helped, with the three sums by region as the example (in the process, 160 ms before):

- Sums of few groups are added in lanes of 64 bits, four at once, and keys are packed into 2 bytes: 95 ms.
- Blocks that were read and checked stay as long as there is room: 76 ms.
- Conditions compare codes instead of values: 80 to 53 ms for two regions and large quantities.
- For the largest rows, the keys are read first, and other columns only where a row can still be among them: 56 to 14 ms.
- Without grouping, counts, sums of integers and the smallest and largest value come from the codes: `totals` in the area `reports`, 10M rows in memory,
  21.4 to 8.6 ms, 0.86 times DuckDB's time instead of 2.48.
- Year and month of dates with AVX2: 216 to 157 ms for the sums by month and article group.

### Many threads

2 January 2027, the same ten queries with 16 threads on a machine of GitHub with Windows and 4 processors, medians of 3 in ms. Before and after ran on the same machine.

| | Before: JSSDB | DuckDB | Ratio | Now: JSSDB | DuckDB | Ratio |
|---|--:|--:|--:|--:|--:|--:|
| `by_region` | 224 | 237 | 0.95 | 166 | 233 | 0.71 |
| `since_a_day` | 9.2 | 6.5 | 1.42 | 8.8 | 6.5 | 1.36 |
| `two_regions` | 166 | 184 | 0.91 | 113 | 178 | 0.63 |
| `month_and_group` | 289 | 518 | 0.56 | 273 | 521 | 0.52 |
| `by_country` | 422 | 1425 | 0.30 | 355 | 1325 | 0.27 |
| `star` | 165 | 217 | 0.76 | 119 | 217 | 0.55 |
| `top_customers` | 5960 | 3132 | 1.90 | 1457 | 3178 | 0.46 |
| `customer_and_item` | 1461 | 985 | 1.48 | 673 | 946 | 0.71 |
| `largest_rows` | 60 | 61 | 0.98 | 57 | 62 | 0.92 |
| `different_documents` | 6290 | 4576 | 1.37 | 3147 | 4184 | 0.75 |
| **Mean** | | | **0.95** | | | **0.63** |

With 4 threads the mean is 0.62 instead of 0.69 there. On Linux it is 0.74 instead of 0.81 with 16 threads, and about the same as before with 4. Two things were slow:

- Each worker had groups of its own, and 16 times those of 2M customers did not fit into 400 MiB. So all rows went to a temporary file. Now the workers
  [share the groups](execution-engine.md#temporary-files).
- **Windows lets only one thread at a time read through a file handle.** 512 MiB that the system had in memory, read in blocks of 6 KiB: 184 ms with one thread, 588 ms with
  four, and 162 ms if each has a handle of its own. In blocks of 1 MiB it was 91, 101 and 60 ms. Linux has no such limit.

## Averages and float sums of many groups

31 December 2026, a cloud machine with 4 threads. The first three group 10M made-up page views, median of 2 runs, in ms. The last is the query with 2M customers of
[Many different texts](#many-different-texts-and-the-largest-rows), with its columns in memory.

| Query | Before | Now |
|---|--:|--:|
| Count, sum and average by visit and address, 10M groups | 4665 | 841 |
| The same for the 13 % of rows with a search text | 543 | 220 |
| By search engine and address, the same rows | 482 | 134 |
| Float sums of 2M customers in 60M rows, the 5 largest | 2461 | 1218 |

What was slow is the exact accumulator of about 600 bytes that each group had for its sum. An average of integers is such a sum, too.

**Packed keys of up to 128 bits were not built.** The [experiment](experiments/joint-choice.md) had suggested them for these queries. Without the average the first query
takes 590 to 637 ms, and the prototype of the experiment, which packs both keys into 128 bits, takes 831 to 857 ms on the same machine. For smaller results it is up to 70 ms faster.

## Deviations and quantiles

2 January 2027, a cloud machine with 4 threads, 3M rows of sales with a random group key, medians of 7 runs in ms, all three programs in the same hour.

Before, `STDDEV` and `MEDIAN` were window functions over each group with a grouping above. Now they are aggregates like a sum.

| Query | Before | Now | DuckDB 2.0.1 |
|---|--:|--:|--:|
| `STDDEV` of a double, no groups | 103 | 9.0 | 10 |
| By 500 groups | 471 | 12 | 10 |
| The same of an integer | 380 | 7.6 | 9 |
| The same of a decimal | 443 | 7.5 | 16 |
| By 100,000 groups | 364 | 32 | 31 |
| By 1M groups | 1039 | 98 | 24 |
| `MEDIAN`, no groups | 202 | 14 | 80 |
| By 500 groups | 440 | 18 | 102 |
| By 100,000 groups | 273 | 33 | 115 |
| By 1M groups | 203 | 82 | 81 |
| Three quantiles by 500 groups | 1614 | 57 | 302 |

With a memory limit of 64 MiB all of them run. Before, the median without groups was refused even with 128 MiB.
DuckDB's `STDDEV` rounds at each row, that of JSSDB is exact up to the last rounding, which is why three rows per group cost more here.

## Sums of long decimals

2 January 2027, the same machine and sales. `big` is a `DECIMAL(38, 4)`, medians of 7 to 9 runs in ms.

Before, a sum was four sums of 32 bits each, and each value became a string of its own four times.

| Query | Before | Now | DuckDB 2.0.1 |
|---|--:|--:|--:|
| `SUM(big)` | 470 | 16 | 4 |
| By 500 groups | 312 | 14 | 10 |
| By 100,000 groups | 336 | 32 | 191 |
| `AVG(big)` by 500 groups | 314 | 16 | 9 |
| `SUM(big * 2)` by 500 groups | 850 | 51 | 10 |
| `SUM(big + big)` | 1161 | 58 | 6 |
| `COUNT(*)` where `big * 3` is above a limit | 153 | 44 | 3 |
| `SUM(big)` as a window function by 500 groups | 1066 | 747 | 18 |

DuckDB stays ahead, because it stores such a number in 16 bytes, while here each is read from its text and results of an expression are written as texts again.

## ARG_MAX and ARG_MIN

2 January 2027, the same machine and data, and 5M rows with texts. Medians of 5 runs in ms while tests ran beside them, of 1 run before.

Before, both were a grouping by key and value, a sort of these groups and a filter. Now they are aggregates that keep two values.

| Query | Before | Now | DuckDB 2.0.1 |
|---|--:|--:|--:|
| `ARG_MAX` of an integer by a double, 500 groups | 1003 | 16 | 31 |
| `ARG_MAX` and `ARG_MIN`, no groups | 1015 | 20 | 26 |
| By 100,000 groups | 885 | 63 | 202 |
| By 1M groups | 531 | 246 | 4108 |
| Of a text by a double, 5M rows, 1,000 groups | 2246 | 47 | 326 |
| Of an integer by a text, the same rows | 2956 | 67 | 289 |

## Documents and customers

Three reports of the [fixed comparison](comparison-with-duckdb.md): 10M sales in 2.5M documents of 200,000 customers, 4 threads on the cloud
machine. Medians in ms, one after the other on the same machine.

| Query | Before | Now | DuckDB 2.0.1 |
|---|--:|--:|--:|
| Ten largest customers with their names | 308 | 62 | 135 |
| The rows of one document, from the third query on | 22 | 1.1 | 3 |
| Documents above a sum, text as it is | 310 | 170 | 93 |
| Documents above a sum, once the text has codes | 50 | 38 | 93 |

- The customers are grouped before their names are looked up.
- Zones without the document are skipped. This helps because the numbers rise with the rows.
- The rows of a document follow each other. Workers fill small tables of groups instead of scattering all rows, so the third query also
  needs 240 instead of more than 500 MiB and stays in memory with a limit of 300 MiB.
- With fewer than five rows per group, and not just two, workers now scatter rows that are in no order: the sum by 1M keys of 3M rows takes 22 instead
  of 42 ms, the deviation 56 instead of 99.

## Codes for text with many different values

31 December 2026, a cloud machine with 4 threads, 10M made-up page views in memory: addresses (3.9M different ones, 802 MiB) and search texts (0.7M different ones,
87 % of the rows have none, 115 MiB). In ms. "With codes" is after queries have grouped by the column for [long enough](storage-design.md#codes-for-text-with-many-different-values).

| Query | Before | With codes |
|---|--:|--:|
| Count by address, the 10 most frequent | 567 to 690 | 43 to 63 |
| Count by search text, without those that have none | 98 | 14 |
| Number of different search texts | 176 | 40 |
| Count by user and search text | 376 | 190 to 300 |

The codes are held next to the plain text and take 352 MiB for the addresses and 63 MiB for the search texts. For the addresses they were made by the 4th or 5th query, which
took 2.1 to 3.3 s for that instead of 0.6 to 0.9. Loading takes as long as before, and files stay the same.

Only groupings use the codes, because other queries would get slower. Forced to use them, with 4M rows, 1.9M different texts of about 60 bytes and 4 threads, in ms:

| Query | Plain text | Codes |
|---|--:|--:|
| Count of a text `<> '77'` | 19 | 1 |
| Count of `LIKE '%77%'` | 11 | 364 |
| The same, grouped by the text | 39 | 349 |
| The 5 first texts in order | 42 | 276 |

Making these codes takes 0.86 s and 296 MiB on the way, for which 437 MiB are counted.

## Joins and LIKE

31 December 2026, a cloud machine with 4 threads, TPC-H-like queries (`measure_tpch`), medians of 5 to 9 runs in ms. The machine was
faster in the last run than in the first, for both databases, so compare each time only with that of DuckDB beside it.

Before: joins built on the right side however large it was, inner joins kept the order of the query apart from swapped sides,
columns that nobody read went through all joins, and `LIKE` with several `%` started anew in each row.

| | Before | DuckDB then | Now | DuckDB now |
|---|--:|--:|--:|--:|
| Scale 1, all 22 queries | 1122 | 1057 | 504 | 664 |
| Scale 1, geometric mean of the ratios | 0.89 | | 0.74 | |
| Scale 5, all 22 queries | 5949 | 4208 | 2678 | 3256 |
| Scale 5, geometric mean of the ratios | 1.11 | | 0.81 | |
| Scale 5, q5 | 427 | 172 | 146 | 106 |
| Scale 5, q9 | 1007 | 476 | 330 | 345 |
| Scale 5, q13 | 893 | 294 | 120 | 271 |
| Scale 5, q17 | 244 | 108 | 118 | 80 |
| Scale 5, q21 | 901 | 391 | 314 | 271 |

At scale 5 DuckDB stays ahead in 9 queries, most of all in q2 (42 against 27), q17, q5 and q15, which computes the same grouping twice.
`LIKE '%a%b%'` over 1.5M plain texts fell from 77 to 13 ms.

## Estimates

`estimates.txt`; q-error of 18 queries: median 1.01, 90th percentile 13 from samples, 2.3 with
distinct sketches. The worst case, 488, is a contradiction estimated at half a sample row.

## What did not hold up

- **A regression from a style fix.** Replacing `chunks_exact(4)` by the suggested `as_chunks`
  made `sum_int` 40% slower. It went unnoticed until the final run and was reverted.
- **Unexplained spread.** `sum_int` on one thread is often 3.3 ms, but 4.0 to 5.1 ms in other runs, also
  of the same program: the one from before the sprint took 4.0 ms this time, like the new one. Placement in memory is a guess.
