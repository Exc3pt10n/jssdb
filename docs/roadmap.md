# Roadmap

| Phase | State |
|---|---|
| 0 Environment and research | Done |
| 1 Minimal engine | Done |
| 2 Vectorized, SIMD, parallel | Done, except that join builds and full sorts are single-threaded |
| 3 JIT, kernel cache, fusion | Done for scans with one aggregation |
| 4 Adaptive storage | Partly: zone maps and dictionaries by fixed rules; sorting and encoding are advised from the workload but not applied automatically |
| 5 Optimizer, telemetry, learning | Done, except that learned choices are not saved |
| 6 GPU | Done for scans with one aggregation |
| 7 Persistence | Done: create, append, replace, drop, crash recovery. No transactions |
| 8 SQL and server | Done for a [subset](sql.md) and a [local server](server.md) |
| 9 System optimization | Partly: concurrency and row budgets measured. NUMA does not apply to the one-socket machine |

## Next, by measured need

1. **Join.** Build the index in parallel and prefetch probes. Goal: at least level with DuckDB on
   both thread settings (now 0.63 and 0.79).
2. **Parallel sort.** Goal: level with DuckDB on 16 threads (now 0.59).
3. **Cancellation.** The learner's time limit needs it, and so does a server.
4. **Admission control.** 16 clients with 16 threads each halve the throughput.
5. **Memory budget in bytes** instead of rows.
6. **Joint choice of layout and kernel**, the original question. Compare it with choosing each
   separately on one workload. Reject if the joint choice gains less than its search costs.
7. **Standard benchmarks.** TPC-H and ClickBench need dates, decimals and more SQL.
