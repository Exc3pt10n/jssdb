# Roadmap

| Phase | State |
|---|---|
| 0 Environment and research | Done |
| 1 Minimal engine | Done |
| 2 Vectorized, SIMD, parallel scans | Done; join build and full sort are single-threaded |
| 3 JIT, kernel cache, fusion | Not started |
| 4 Adaptive storage | Not started; zone maps exist |
| 5 Optimizer, telemetry, learning | Not started |
| 6 GPU | Not started; device detected |
| 7 Persistence | Not started |
| 8 SQL | Not started |
| 9 System optimization | Not started |

## Next, by measured need

1. **Dictionary-encoded text.** Hypothesis: grouping by codes brings `group_5_text` close to
   `group_1000_int` plus the cost of the float sum. Accept if it beats DuckDB on both
   thread settings and the build cost is recorded.
2. **Partition before aggregating.** Hypothesis: `group_many` on all threads drops below
   DuckDB's time. Reject if it slows small group counts.
3. **Join.** Skip the duplicate chain for unique keys, prefetch probes, build in parallel.
   Measure each separately.
4. **Exact sum.** Try interleaved accumulators against the store-to-load dependency.
5. **JIT with Cranelift** for filter-and-arithmetic pipelines such as `q6_like`. Accept only
   with a measured break-even row count, compile time included.
