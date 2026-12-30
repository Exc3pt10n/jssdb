# Performance results

30 December 2026, i7-13700KF, Windows 11, Rust 1.101.0, DuckDB v2.0.1, 10M rows, 20
repetitions. Medians in milliseconds. A last column above 1 means JSSDB is faster. Every
result matched DuckDB's. Read the [known biases](benchmark-methodology.md#known-biases)
first: this is a small query set that JSSDB was tuned on.

"Before" is the engine without dictionary encoding (`results/current-*`), "now" is with it
(`results/dictionary-*`). Files recorded before the rename call the engine "nexus".

## One thread, pinned

| Query | JSSDB before | JSSDB now | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|--:|
| `sum_int` | 3.29 | 3.27 | 3.37 | 6.30 | 6.53 | 1.93 |
| `sum_float` | 13.04 | 12.83 | 13.25 | 8.34 | 8.61 | 0.65 |
| `filter_1pct` | 7.74 | 7.69 | 7.80 | 15.54 | 15.80 | 2.02 |
| `filter_50pct` | 6.71 | 6.80 | 7.00 | 18.06 | 18.34 | 2.66 |
| `filter_none_match` | 0.02 | 0.02 | 0.02 | 0.28 | 0.30 | 15.74 |
| `filter_clustered` | 0.17 | 0.18 | 0.19 | 0.56 | 0.59 | 3.03 |
| `q6_like` | 24.14 | 26.74 | 26.92 | 38.00 | 38.64 | 1.42 |
| `group_1000_int` | 32.97 | 33.10 | 34.42 | 38.56 | 39.75 | 1.17 |
| `group_5_text` | 275 | 49.65 | 50.18 | 199 | 200 | 4.02 |
| `filter_text` | – | 8.07 | 8.25 | 95.73 | 96.35 | 11.87 |
| `group_5_text_int` | – | 31.33 | 31.98 | 200 | 201 | 6.39 |
| `group_many` | 118 | 118 | 122 | 288 | 301 | 2.44 |
| `join` | 110 | 110 | 112 | 44.44 | 47.05 | 0.40 |
| `top_10` | 6.28 | 6.50 | 6.62 | 20.54 | 22.61 | 3.16 |

## 24 threads

| Query | JSSDB before | JSSDB now | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|--:|
| `sum_int` | 1.29 | 1.19 | 1.55 | 1.73 | 2.04 | 1.46 |
| `sum_float` | 1.85 | 1.68 | 1.84 | 1.61 | 1.70 | 0.96 |
| `filter_1pct` | 1.97 | 1.95 | 2.01 | 2.34 | 2.52 | 1.20 |
| `filter_50pct` | 2.25 | 2.27 | 2.31 | 3.03 | 3.11 | 1.34 |
| `filter_none_match` | 0.03 | 0.03 | 0.03 | 0.30 | 0.38 | 9.38 |
| `filter_clustered` | 0.16 | 0.16 | 0.17 | 0.61 | 0.68 | 3.95 |
| `q6_like` | 4.59 | 4.61 | 4.67 | 5.68 | 6.03 | 1.23 |
| `group_1000_int` | 4.81 | 4.85 | 4.95 | 5.61 | 5.87 | 1.16 |
| `group_5_text` | 21.53 | 4.48 | 4.54 | 15.02 | 15.52 | 3.35 |
| `filter_text` | – | 1.72 | 1.79 | 7.62 | 7.86 | 4.43 |
| `group_5_text_int` | – | 2.97 | 3.05 | 14.92 | 15.38 | 5.02 |
| `group_many` | 143 | 119 | 126 | 43.64 | 45.53 | 0.37 |
| `join` | 21.08 | 22.33 | 25.31 | 17.32 | 20.16 | 0.78 |
| `top_10` | 1.73 | 1.82 | 1.92 | 3.02 | 3.17 | 1.66 |

## Dictionary encoding

`t.s` has 5 distinct values. Encoding shrinks it from 141 to 38 MiB and takes 160 ms. On one
thread a single `group_5_text` saves more than that.

| One thread, ms | `group_5_text` | `group_5_text_int` | `filter_text` |
|---|--:|--:|--:|
| JSSDB, plain text | 278 | 233 | 103 |
| JSSDB, dictionary | 50 | 31 | 8 |
| DuckDB, VARCHAR | 200 | 200 | 96 |
| DuckDB, column declared as ENUM | 28 | 28 | 16 |

The ENUM row is the like-for-like comparison. Against it JSSDB wins the filter only. What
JSSDB adds is choosing the encoding by itself, with the column still being plain `utf8`.

## Reading the numbers

- **Ahead**: integer scans and filters, `q6_like`, integer and low-cardinality text
  grouping, and top-N.
- **Behind on both settings**: `join` and `sum_float`. The latter is the price of exact
  sums, and nearly level on 24 threads.
- **`group_many` does not scale.** It wins on one thread but uses only one worker on 24
  threads, where DuckDB parallelises well.
- **Unexplained**: `q6_like` on one thread went from 24.1 to 26.7 ms although its code path
  did not change. Code placement is a guess. It was not investigated.
- Simple scans gain little from 24 threads. Memory bandwidth and thread start-up are likely
  causes, but neither was profiled.

## Backends at 50,000 rows, one thread

| Query | Reference | Portable | AVX2 |
|---|--:|--:|--:|
| `sum_int` | 2.87 | 0.021 | 0.013 |
| `sum_float` | 2.87 | 0.069 | 0.067 |
| `filter_1pct` | 3.27 | 0.038 | 0.019 |
| `filter_50pct` | 4.21 | 0.053 | 0.023 |
| `filter_none_match` | 3.25 | 0.003 | 0.003 |
| `filter_clustered` | 4.77 | 0.100 | 0.077 |
| `q6_like` | 7.85 | 0.249 | 0.118 |
| `group_1000_int` | 9.26 | 0.213 | 0.211 |
| `group_5_text` | 8.48 | 0.253 | 0.252 |
| `filter_text` | 7.50 | 0.036 | 0.037 |
| `group_5_text_int` | 8.43 | 0.157 | 0.156 |
| `group_many` | 11.30 | 0.360 | 0.359 |
| `join` | 719.70 | 0.405 | 0.399 |
| `top_10` | 3.73 | 0.053 | 0.042 |

The reference interpreter is a correctness tool, so speedups over it mean little. AVX2
against portable is the useful comparison: it helps integer and float comparisons and
integer sums. Grouping, joins, text and float sums have no AVX2 kernels.

## JQIR overhead

For the `q6_like` plan, text is 224 bytes and parses in 2.8 µs; binary is 76 bytes
and decodes in 0.7 µs. Validation takes 1.0 µs. The difference matters only for
queries far shorter than these.
