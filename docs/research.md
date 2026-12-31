# Research

Based on abstracts and search summaries of the linked papers, not on full readings. Points
marked † are background knowledge that was not checked against a source for this document.

| System or paper | Idea | Consequence here |
|---|---|---|
| [Kersten et al. 2018](https://ir.cwi.nl/pub/28470/28470.pdf) | In one test system, compiled and vectorized engines differ little overall. Compiled wins on computation, vectorized on hiding cache misses | Start vectorized; aim a JIT at arithmetic |
| [Umbra](https://link.springer.com/doi/10.1007/s00778-020-00643-4) | Emits machine code directly for low latency and moves to LLVM adaptively | Compile time must be part of the cost |
| [HyPer Data Blocks](https://ir.cwi.nl/pub/24382/24382B.pdf) | Many layouts multiply the code to compile; an interpreted vectorized scan feeds compiled pipelines | The main warning for joint layout and code |
| [H2O](https://stratos.seas.harvard.edu/publications/h2o-hands-free-adaptive-store) | Adapts layout per query and generates operators to match | Adaptive layout with code generation exists |
| [Castor](https://arxiv.org/pdf/1903.03229) | One notation for layout and query, optimized and compiled jointly | Joint optimization exists, for known queries |
| [Micro Adaptivity](https://ir.cwi.nl/pub/21351) | A bandit picks among kernel variants at runtime | Learned kernel choice exists |
| [Excalibur](https://www.vldb.org/pvldb/vol16/p829-boncz.pdf) | Starts vectorized and explores compiled variants as a bandit | Closest to the learning goal |
| [InkFuse](https://www.cs.cit.tum.de/fileadmin/w00cfj/dis/papers/inkfuse.pdf) | One engine generates both its interpreter and fused code | A way to avoid two code bases |
| [Bao](https://people.csail.mit.edu/tatbul/publications/bao_sigmod21.pdf) | Learns when to switch features of an existing optimizer | Learn on top of a baseline |
| [Crystal](https://arxiv.org/abs/2003.01178) | GPU gains are often measured against weak baselines; PCIe limits coprocessors | Report end-to-end GPU time only |
| [Velox](https://www.vldb.org/pvldb/vol15/p3372-pedreira.pdf) | Reusable vectorized engine with adaptive filter order and encoded execution | Candidate techniques |
| [DuckDB](https://duckdb.org/docs/current/internals/overview) | Push-based vectorized execution that keeps vectors compressed | Main comparison |
| [HeavyDB](https://github.com/heavyai/heavydb) | LLVM code for CPU and NVIDIA GPUs | Does not cover the AMD GPU here |
| [PostgreSQL](https://arxiv.org/pdf/2311.04692) | JIT for expressions since version 11 | |
| [Rump, Ogita, Oishi 2008](https://www.tuhh.de/ti3/paper/rump/RuOgOi07I.pdf) | Splits floating-point numbers so that the high parts add up without error | Fast path of the exact sum |
| MonetDB, ClickHouse, DataFusion, SAP HANA † | Full-column operators; vectorized with optional JIT; Arrow-based and modular; dictionary-encoded columns with a write-optimized delta | Not researched further yet |

## What could be new

**Nothing implemented so far is novel.** Vectorization, zone maps, dense key tables,
[superaccumulators](https://arxiv.org/abs/1505.05571), error-free splitting, fused kernels, GPU scans
and learning on top of a cost model are all established. Each ingredient
of the goal exists too, including joint layout and code optimization.

The engine now decides online about backends, with a budget and rollback, and advises on layouts.
It does not yet decide about pairs of layout and kernel. A gap may remain in deciding online, with a budget and rollback, when a *layout and kernel
pair* is worth building, counting build, compile and transfer costs together. On the one workload measured, choosing pairs
[gained nothing](experiments/joint-choice.md) over choosing separately, so this is not pursued. The search
behind this page was short and does not show that nobody has done it.
