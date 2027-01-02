# Architecture

```
SQL -> compile -+
                v
JQIR text/binary -> validate -> ValidatedPlan -> engine: rewrite, estimate, choose
                       ^                           |          |          |
                    catalog                   vectorized     JIT        GPU
                       |                           +----------+----------+-> rows, time
                 tables <- persistent store                                      |
                                                 cost model, learner, advice <---+
```

The [platform](platform.md) is a layer of its own on top: it turns the files of a model into SQL and plans, stores tables through the
same store, and serves the pages. It uses the vectorized backend. No other library depends on it.

| Crate | Responsibility |
|---|---|
| `jssdb-types` | Types, values, comparison rules, exact summation, errors |
| `jssdb-jqir` | Logical plans, text and binary codecs, validator |
| `jssdb-buffer` | Growing arrays that table versions share |
| `jssdb-unpack` | Numbers of a few bits each, from compressed columns, as arrays |
| `jssdb-odbc` | Reads from other databases through ODBC drivers that the user has installed; loads the driver manager when it is needed |
| `jssdb-storage` | Typed columns in memory or read from files on demand, statistics, zone maps, CSV loading |
| `jssdb-parquet` | Loading Parquet files |
| `jssdb-persist` | Compressed table files, manifest, write-ahead log, recovery |
| `jssdb-sql` | SQL to JQIR |
| `jssdb-optimizer` | Rewrites plans and runs them on a given backend; estimates, cost model, telemetry, learning, layout advice |
| `jssdb-execution` | Reference and vectorized backends, SIMD kernels |
| `jssdb-jit` | Fused machine code through Cranelift, kernel cache |
| `jssdb-gpu` | Vulkan compute through `wgpu`, cache of columns on the device |
| `jssdb-engine` | Chooses a backend, runs the plan, learns |
| `jssdb-server` | Queries, and writes if allowed, over a loopback connection, line-based or in the protocol of PostgreSQL |
| `jssdb-platform` | `jssdb app`: models from text files, loading from sources, reports and planning in the browser, users, backups, shipping |
| `jssdb-hardware` | CPU, cache and GPU detection |
| `jssdb-experiment` | Prototypes for the [experiment on joint choice](experiments/joint-choice.md); nothing depends on it |
| `jssdb-cli`, `jssdb-bench` | The `jssdb` command; the benchmark harness |

Direct third-party dependencies have `jssdb-jit` (Cranelift), `jssdb-gpu` (`wgpu`, `bytemuck`), `jssdb-parquet` (`parquet`, `bytes`), `jssdb-persist` (`lz4_flex`, `crc32c`),
`jssdb-jqir` (`regex`, `memchr`), `jssdb-odbc` (`libloading`), on Windows the programs (`mimalloc`), and above all `jssdb-platform`, for
TLS, passwords, Excel files, mail, directories and sources. The other crates have none. `unsafe` code exists only in `jssdb-buffer` (shared memory of table versions), `jssdb-unpack` (AVX2), `jssdb-odbc` (calls into ODBC), `jssdb-hardware` (questions to the system, giving memory back), `jssdb-execution/src/kernels.rs` (AVX2) and
`jssdb-jit/src/kernel.rs` (calling generated code); most crates forbid it.

## Invariants

1. Executors accept only `ValidatedPlan`, which only `validate` can create.
2. A logical plan never mentions representation, algorithm or device.
3. Every backend returns the reference interpreter's result, or fails when it fails.
4. Results do not depend on row order, batch size, thread count or SIMD level.
5. Plans carry schema fingerprints, checked again at execution time.
6. An optimization may not hide a data-dependent error. Zone maps, for example,
   skip rows only if the predicate cannot fail.

7. The learner, cost model and advisor rank alternatives. They cannot produce a result.

## What became of the riskiest assumptions

| Assumption | Finding |
|---|---|
| Joint choice of layout and code beats choosing each separately | Not on the [workload measured](experiments/joint-choice.md): it saves 0.0%. Choosing each separately already takes a sixth of the time of the start |
| A JIT pays for its compile time | For arithmetic from about 0.1M rows; never for plain sums and filters |
| The GPU wins despite PCIe transfer | Only once data is resident; including the transfer it is 5 to 11 times slower |
| Exact float sums are affordable | Yes: faster than DuckDB's inexact sum on one thread, level on 16 |

Numbers: [results](performance-results.md).
