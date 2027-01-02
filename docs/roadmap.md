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
| 9 System optimization | Partly: concurrency and memory limits, compressed files, tables larger than the memory. NUMA does not apply to the one-socket machine |
| 10 Platform | A first version of everything planned: [models from text files](platform.md), from files, databases, [REST services](rest.md) and [streams](streams.md) on a schedule to reports and planning, with users, encryption, backups, monitoring and shipping to a server. Not used in a company yet |

The [sprint of January 2027](sprints/2027-01.md) brought parallel joins and sorts, cancellation and opening
databases with damaged tables. Since then the server limits how many queries run at once, and each query
has a memory limit in bytes, and the intact rows of a damaged table can be recovered, as can a
database whose manifest or log is damaged.

The [experiment on choosing layout and kernel together](experiments/joint-choice.md), the original question, gained nothing, so that is not
pursued. Of the two pieces that paid off in it, [codes for text with many different values](storage-design.md#codes-for-text-with-many-different-values) are
built, and keys packed into 128 bits [were measured and dropped](performance-results.md#averages-and-float-sums-of-many-groups).

## Next

1. **The first version with a number**, 0.2.0, as a preview to download. See [what is in it](../CHANGELOG.md) (German) and [how it is made](releasing.md).
2. **A real server**: 72 hours under load and [real power cuts](running-on-a-server.md#long-runs-and-power-cuts), then a [pilot](handbuch/pilot.md) (German) in one company.
3. **A security test by outsiders**, before it is recommended for general use.
4. **Measuring again on the PC.** The newer measurements are from cloud machines. The queries of ClickBench were not timed on its data.
