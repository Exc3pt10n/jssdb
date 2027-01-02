# Benchmark methodology

This is about `jssdb-bench`. The fixed set of queries that decides how JSSDB compares with DuckDB is [described on its own](comparison-with-duckdb.md).

`--plain` switches dictionary encoding off and `--only` selects queries.

`benchmarks/run.ps1` runs three configurations, one after the other: one thread pinned to a
performance core, 16 threads confined to the 8 performance cores, and concurrent clients there.
Do not run anything else meanwhile. Both engines get the same cores. Unpinned runs are not
used, because Windows sometimes keeps all threads on efficiency cores, which made JSSDB
2.3 times slower from one run to the next. Results before `final-*` were not confined.

**Regressions.** `--against FILE` compares with an earlier `--out` file of the same size and thread
count, and fails if the median and the minimum of a query are both 25% higher (`--tolerance`).
It found a deliberately restored slowdown in 2 of 2 runs, but also raised one false alarm in 6 runs
of an unchanged program. So repeat an alarm, best by alternating old and new program, before
believing it. The check is not part of `cargo test`, since it needs a quiet machine.

**Other modes**: `--clients 1,4` measures concurrent clients and memory limits, `--engine TELEMETRY`
the automatic choice of backend, `--cluster COLUMN` a sorted table. The JIT, GPU, persistence, CSV loading and
estimate measurements are `measure` and `estimate_quality` examples in their crates.

- **Data**: generated deterministically. `t` has 10M rows and `d` 1M. DuckDB loads the same
  data from CSV into an in-memory database.
- **Timed span**: query text to result, for both engines. JSSDB times parsing, validation
  and execution. DuckDB reports `query.total_time` from its JSON profiler.
- **Repetitions**: one first run, reported separately, then 20 measured runs. Median, p95,
  minimum and maximum are stored as JSON in `benchmarks/results`.
- **Sorting**: for `sort_1pct`, DuckDB is timed while it stores the sorted rows in a temporary
  table, since printing 100,000 rows would dominate.
- **Checks**: integers and text must equal DuckDB's exactly, and floats within 1e-9
  relative. A mismatch aborts the run.

## Known biases

- "First" is the first run in a warm process, not a cold start. Caches are not flushed.
- DuckDB's profiler adds some overhead, which was not measured.
- DuckDB's `sum(DOUBLE)` is not exact and ours is, so float sums do different work.
- JSSDB encodes text columns before timing; the build time is reported separately. DuckDB's
  in-memory `VARCHAR` column stays as declared. The results include an `ENUM` comparison.
- DuckDB is general purpose. No table had keys or constraints in either. Larger-than-memory data was [measured separately](performance-results.md#tables-larger-than-memory).
- The queries were written for this project and are few. This is not TPC-H or ClickBench.
- JSSDB was tuned on these queries. DuckDB ran with default settings.
- The Windows power plan was "Balanced". Clock speed was not fixed.
- Memory use, energy and cache misses are not measured, and concurrent clients were not
  compared with DuckDB. PostgreSQL
  was not installed and not compared.
