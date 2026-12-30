# Benchmark methodology

`--plain` switches dictionary encoding off and `--only` selects queries.

`benchmarks/run.ps1` runs two configurations, one after the other: one thread pinned to a
performance core, then all threads unpinned. Do not run anything else meanwhile.

- **Data**: generated deterministically. `t` has 10M rows and `d` 1M. DuckDB loads the same
  data from CSV into an in-memory database.
- **Timed span**: query text to result, for both engines. JSSDB times parsing, validation
  and execution. DuckDB reports `query.total_time` from its JSON profiler.
- **Repetitions**: one first run, reported separately, then 20 measured runs. Median, p95,
  minimum and maximum are stored as JSON in `benchmarks/results`.
- **Checks**: integers and text must equal DuckDB's exactly, and floats within 1e-9
  relative. A mismatch aborts the run.

## Known biases

- "First" is the first run in a warm process, not a cold start. Caches are not flushed.
- DuckDB's profiler adds some overhead, which was not measured.
- DuckDB's `sum(DOUBLE)` is not exact and ours is, so float sums do different work.
- JSSDB encodes text columns before timing; the build time is reported separately. DuckDB's
  in-memory `VARCHAR` column stays as declared. The results include an `ENUM` comparison.
- DuckDB is general purpose and supports updates and transactions; JSSDB does not.
- The queries were written for this project and are few. This is not TPC-H or ClickBench.
- JSSDB was tuned on these queries. DuckDB ran with default settings.
- The Windows power plan was "Balanced". Clock speed was not fixed.
- Memory use, energy, cache misses and concurrent queries are not measured. PostgreSQL
  was not installed and not compared.
