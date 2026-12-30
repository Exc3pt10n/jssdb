# Architecture

```
text / binary NQIR -> parse -> validate -> ValidatedPlan -+-> reference interpreter -> rows
                                  ^                       +-> lower -> pipelines    -> rows
                               catalog                             (vectorized, parallel)
```

| Crate | Responsibility |
|---|---|
| `nexus-types` | Types, values, comparison rules, exact summation, errors |
| `nexus-nqir` | Logical plans, text and binary codecs, validator |
| `nexus-storage` | Immutable typed columns, statistics, zone maps, CSV loading |
| `nexus-execution` | Reference and vectorized backends, SIMD kernels |
| `nexus-hardware` | CPU, cache and GPU detection |
| `nexus-cli`, `nexus-bench` | The `nexus` command; the benchmark harness |

Crates for JIT, optimizer, learning, GPU and SQL will be added with working code.
There are no third-party dependencies so far.

## Invariants

1. Executors accept only `ValidatedPlan`, which only `validate` can create.
2. A logical plan never mentions representation, algorithm or device.
3. Every backend returns the reference interpreter's result, or fails when it fails.
4. Results do not depend on row order, batch size, thread count or SIMD level.
5. Plans carry schema fingerprints, checked again at execution time.
6. An optimization may not hide a data-dependent error. Zone maps, for example,
   skip rows only if the predicate cannot fail.

## Riskiest assumptions

| Assumption | How it will be tested |
|---|---|
| Joint choice of layout and code beats choosing each separately | Phase 4: compare joint and separate selection on one workload |
| A JIT pays for its compile time | Phase 3: break-even row counts per query |
| The GPU wins despite PCIe transfer | Phase 6: end-to-end latency only |
| Exact float sums are affordable | Measured: see [results](performance-results.md) |
