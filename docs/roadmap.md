# Roadmap

| Phase | State |
|---|---|
| 0 Environment and research | Done |
| 1 Minimal engine | Done |
| 2 Vectorized, SIMD, parallel scans | Done; join build and full sort are single-threaded |
| 3 JIT, kernel cache, fusion | Not started |
| 4 Adaptive storage | Begun: zone maps and dictionary-encoded text, chosen by fixed rules |
| 5 Optimizer, telemetry, learning | Not started |
| 6 GPU | Not started; device detected |
| 7 Persistence | Not started |
| 8 SQL | Not started |
| 9 System optimization | Not started |

## Next, by measured need

1. **Partition before aggregating.** Hypothesis: `group_many` on all threads drops below
   DuckDB's time. Reject if it slows small group counts.
2. **Join.** Skip the duplicate chain for unique keys, prefetch probes, build in parallel.
   Measure each separately.
3. **Exact sum.** Use the faster binned accumulator when there are few groups, and try
   interleaved accumulators against the store-to-load dependency.
4. **JIT with Cranelift** for filter-and-arithmetic pipelines such as `q6_like`. Accept only
   with a measured break-even row count, compile time included.
5. **Workload-driven layout.** Record which columns are filtered and grouped, and encode only
   when the expected saving repays the build time.
