# Roadmap

| Phase | State |
|---|---|
| 0 Environment and research | Done |
| 1 Minimal engine | Done |
| 2 Vectorized, SIMD, parallel | Done |
| 3 JIT, kernel cache, fusion | Done for scans with one aggregation |
| 4 Adaptive storage | Partly: zone maps and dictionaries by fixed rules; sorting and encoding are advised from the workload but not applied automatically |
| 5 Optimizer, telemetry, learning | Done; learned choices can be saved per machine and build |
| 6 GPU | Done for scans with one aggregation |
| 7 Persistence | Done: create, append, delete, update, replace, drop, crash recovery, transactions over several tables, also creating and replacing them |
| 8 SQL and server | Done for a [subset](sql.md) and a [local server](server.md) |
| 9 System optimization | Partly: concurrency and memory limits. NUMA does not apply to the one-socket machine |
| 10 Platform | Started: [models from text files](platform.md), from CSV, Excel and Parquet files, databases and [streams](streams.md) on a schedule to reports and planning forms, with users, encryption, backups and shipping to a server |

The [sprint of January 2027](sprints/2027-01.md) brought parallel joins and sorts, cancellation and opening
databases with damaged tables. Since then the server limits how many queries run at once, and each query
has a memory limit in bytes, and the intact rows of a damaged table can be recovered, as can a
database whose manifest or log is damaged.

## Next, by measured need

1. **Two pieces of the [experiment](experiments/joint-choice.md)** that paid off: grouping keys packed into up to 128 bits, and
   dictionaries for text with many different values. The joint choice of layout and kernel, the original question, gained nothing there and
   is not pursued.
2. **Standard benchmarks.** The queries of ClickBench and TPC-H run now, but were
   not measured.
