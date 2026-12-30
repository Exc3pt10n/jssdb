# Performance results

30 December 2026, i7-13700KF, Windows 11, Rust 1.101.0, DuckDB v2.0.1, 10M rows, 20
repetitions. Medians in milliseconds. A last column above 1 means JSSDB is faster. Every
result matched DuckDB's. Read the [known biases](benchmark-methodology.md#known-biases)
first: this is a small query set that JSSDB was tuned on.

"Before" is the first working vectorized version (commit 915f38a). `filter_clustered` was
added later.

## One thread, pinned

| Query | JSSDB before | JSSDB now | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|--:|
| `sum_int` | 3.31 | 3.29 | 3.41 | 6.32 | 6.38 | 1.92 |
| `sum_float` | 13.05 | 13.04 | 13.24 | 8.33 | 8.52 | 0.64 |
| `filter_1pct` | 7.45 | 7.74 | 7.85 | 15.55 | 15.88 | 2.01 |
| `filter_50pct` | 7.03 | 6.71 | 6.82 | 18.07 | 18.43 | 2.69 |
| `filter_none_match` | 3.68 | 0.02 | 0.02 | 0.28 | 0.31 | 15.57 |
| `filter_clustered` | – | 0.17 | 0.18 | 0.55 | 0.59 | 3.30 |
| `q6_like` | 24.87 | 24.14 | 24.36 | 37.97 | 39.27 | 1.57 |
| `group_1000_int` | 70.56 | 32.97 | 33.99 | 39.26 | 41.38 | 1.19 |
| `group_5_text` | 533 | 275 | 291 | 201 | 201 | 0.73 |
| `group_many` | 726 | 118 | 120 | 293 | 308 | 2.48 |
| `join` | 326 | 110 | 111 | 44.06 | 45.66 | 0.40 |
| `top_10` | 26.44 | 6.28 | 6.45 | 20.71 | 21.36 | 3.30 |

## 24 threads

| Query | JSSDB before | JSSDB now | p95 | DuckDB | p95 | DuckDB / JSSDB |
|---|--:|--:|--:|--:|--:|--:|
| `sum_int` | 1.25 | 1.29 | 1.48 | 1.70 | 1.98 | 1.31 |
| `sum_float` | 1.75 | 1.85 | 2.01 | 1.62 | 2.09 | 0.88 |
| `filter_1pct` | 2.00 | 1.97 | 2.00 | 2.29 | 2.48 | 1.16 |
| `filter_50pct` | 2.27 | 2.25 | 2.31 | 2.99 | 3.12 | 1.33 |
| `filter_none_match` | 1.18 | 0.03 | 0.03 | 0.28 | 0.31 | 8.78 |
| `filter_clustered` | – | 0.16 | 0.18 | 0.61 | 0.67 | 3.82 |
| `q6_like` | 4.65 | 4.59 | 4.62 | 5.58 | 5.88 | 1.21 |
| `group_1000_int` | 8.52 | 4.81 | 5.01 | 5.56 | 5.65 | 1.15 |
| `group_5_text` | 46.86 | 21.53 | 21.97 | 14.66 | 15.30 | 0.68 |
| `group_many` | 2078 | 143 | 146 | 44.97 | 46.31 | 0.31 |
| `join` | 47.17 | 21.08 | 23.18 | 17.37 | 18.99 | 0.82 |
| `top_10` | 25.68 | 1.73 | 1.80 | 3.09 | 3.18 | 1.79 |

## Reading the numbers

- **Ahead**: integer scans and filters, clustered or non-matching filters, `q6_like` and
  top-N.
- **Behind on both settings**: `sum_float`, the price of exact sums; `group_5_text`; `join`.
- **`group_many` does not scale.** It wins on one thread but uses only one worker on 24
  threads, where DuckDB parallelises well.
- Simple scans gain little from 24 threads: `sum_int` speeds up about 2.5 times. Memory
  bandwidth and thread start-up are likely causes, but neither was profiled.

## Backends at 50,000 rows, one thread

| Query | Reference | Portable | AVX2 |
|---|--:|--:|--:|
| `sum_int` | 3.00 | 0.021 | 0.014 |
| `sum_float` | 3.14 | 0.069 | 0.070 |
| `filter_1pct` | 3.27 | 0.039 | 0.018 |
| `filter_50pct` | 4.37 | 0.055 | 0.023 |
| `filter_none_match` | 3.29 | 0.003 | 0.003 |
| `filter_clustered` | 4.92 | 0.101 | 0.076 |
| `q6_like` | 7.95 | 0.257 | 0.084 |
| `group_1000_int` | 9.30 | 0.213 | 0.211 |
| `group_5_text` | 8.35 | 1.366 | 1.364 |
| `group_many` | 11.22 | 0.253 | 0.247 |
| `join` | 721.29 | 0.400 | 0.394 |
| `top_10` | 3.63 | 0.052 | 0.035 |

The reference interpreter is a correctness tool, so speedups over it mean little. AVX2
against portable is the useful comparison: it helps comparisons and integer sums, and does
nothing for grouping, joins or float sums, which have no AVX2 kernels.

## JQIR overhead

For the `q6_like` plan, text is 224 bytes and parses in 3.0 µs; binary is 76 bytes
and decodes in 0.9 µs. Validation takes 1.2 µs. Binary is about three times faster,
but saving 2 µs matters only for queries far shorter than these.
