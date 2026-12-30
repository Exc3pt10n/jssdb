# Performance results

30 December 2026, i7-13700KF, Windows 11, Rust 1.101.0, DuckDB v2.0.1, 10M rows, 20
repetitions unless noted. Medians in milliseconds; above 1 in the last column means JSSDB is
faster. Every result matched DuckDB's. Read the
[known biases](benchmark-methodology.md#known-biases) first: this is a small query set that
JSSDB was tuned on. Raw numbers are in `benchmarks/results`.

## Against DuckDB: one thread, pinned

`final-1t.json`, vectorized backend.

| Query | JSSDB | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|
| `sum_int` | 3.35 | 3.68 | 6.44 | 6.66 | 1.92 |
| `sum_float` | 6.03 | 6.18 | 8.53 | 8.80 | 1.42 |
| `filter_1pct` | 7.76 | 8.13 | 15.85 | 17.27 | 2.04 |
| `filter_50pct` | 6.86 | 7.72 | 18.96 | 19.81 | 2.76 |
| `filter_none_match` | 0.02 | 0.02 | 0.31 | 0.39 | 16.88 |
| `filter_clustered` | 0.08 | 0.09 | 0.60 | 0.64 | 7.44 |
| `q6_like` | 23.38 | 24.04 | 39.54 | 44.19 | 1.69 |
| `group_1000_int` | 33.41 | 34.52 | 40.13 | 42.41 | 1.20 |
| `group_5_text` | 41.37 | 42.02 | 211 | 223 | 5.09 |
| `filter_text` | 8.27 | 8.83 | 98.02 | 108 | 11.85 |
| `group_5_text_int` | 31.28 | 32.04 | 208 | 215 | 6.66 |
| `group_many` | 155 | 176 | 303 | 345 | 1.95 |
| `join` | 71.54 | 73.40 | 45.15 | 47.06 | 0.63 |
| `top_10` | 6.41 | 6.72 | 20.84 | 21.47 | 3.25 |
| `sort_1pct` | 26.29 | 26.97 | 33.12 | 34.51 | 1.26 |

## Against DuckDB: 16 threads on 8 performance cores

`final-parallel.json`, vectorized backend.

| Query | JSSDB | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|
| `sum_int` | 1.15 | 1.50 | 1.67 | 1.82 | 1.46 |
| `sum_float` | 1.56 | 1.73 | 1.65 | 1.84 | 1.06 |
| `filter_1pct` | 2.71 | 2.86 | 2.54 | 2.78 | 0.94 |
| `filter_50pct` | 3.02 | 3.27 | 3.07 | 3.28 | 1.02 |
| `filter_none_match` | 0.03 | 0.03 | 0.30 | 0.33 | 9.19 |
| `filter_clustered` | 0.09 | 0.13 | 0.59 | 0.61 | 6.65 |
| `q6_like` | 5.26 | 7.12 | 6.08 | 6.24 | 1.16 |
| `group_1000_int` | 4.95 | 5.09 | 6.25 | 6.48 | 1.26 |
| `group_5_text` | 5.17 | 5.30 | 19.11 | 20.56 | 3.69 |
| `filter_text` | 1.72 | 1.94 | 9.82 | 10.09 | 5.71 |
| `group_5_text_int` | 4.11 | 4.32 | 19.31 | 20.53 | 4.70 |
| `group_many` | 30.73 | 34.80 | 42.52 | 43.70 | 1.38 |
| `join` | 20.12 | 21.08 | 15.79 | 18.65 | 0.79 |
| `top_10` | 1.58 | 1.97 | 3.38 | 3.57 | 2.14 |
| `sort_1pct` | 14.04 | 14.63 | 8.33 | 8.75 | 0.59 |

- **Behind on both**: `join`. The hash table is built on one thread.
- **Behind in parallel**: `sort_1pct`, because JSSDB sorts on one thread.
- **Level in parallel**: `sum_float`, `filter_1pct`, `filter_50pct`. Differences this small
  changed direction between runs.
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

## Concurrent clients and row budgets

`final-clients.json`; a mix of all queries.

| Clients | Threads each | Queries/s | Median | p95 |
|--:|--:|--:|--:|--:|
| 1 | 16 | 153 | 2.3 | 22 |
| 4 | 16 | 270 | 7.0 | 49 |
| 4 | 4 | 262 | 6.4 | 55 |
| 8 | 16 | 253 | 15 | 96 |
| 8 | 2 | 251 | 11 | 133 |
| 16 | 16 | 97 | 29 | 1151 |
| 16 | 1 | 185 | 21 | 596 |

Throughput peaks at 4 to 8 clients. With 16, giving each all threads halves it. There is no
admission control that would prevent this.

`group_many` (2M groups) takes 64 ms with the default budget of 50M rows, 140 ms at 4M, 171 ms at
2.5M, and is refused at 1M.

## Persistence

`persist.txt`; 1M rows, one run: create 30 ms, durable append of 100 rows 2.1 ms at the median and
3.5 ms at the 99th percentile, open with a log 43 ms, checkpoint 35 ms.

## Estimates

`estimates.txt`; q-error of 18 queries: median 1.01, 90th percentile 13 from samples, 2.3 with
distinct sketches. The worst case, 488, is a contradiction estimated at half a sample row.

## What did not hold up

- **A regression from a style fix.** Replacing `chunks_exact(4)` by the suggested `as_chunks`
  made `sum_int` 40% slower. It went unnoticed until the final run and was reverted.
- **Unexplained spread.** `sum_int` on one thread is usually 3.3 ms, but 4.1 to 5.1 ms in some
  runs of the same program. Placement in memory is a guess.
