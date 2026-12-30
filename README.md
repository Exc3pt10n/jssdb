# JSSDB

An experimental analytical query engine in Rust. The question behind it: how much
hardware work per query can be avoided by choosing data representation, algorithms,
generated code and device together, without ever changing the answer?

**Status: early prototype.** In-memory and read-only, with no SQL, JIT, GPU backend,
persistence or learning yet. See [known limitations](docs/known-limitations.md).

## What works

- **JQIR**, a typed, versioned, validated query representation with text and binary
  forms: scan, filter, project, aggregate, group, inner join, sort, limit.
- A **reference interpreter** that serves as the correctness oracle.
- A **vectorized backend**: AVX2 kernels with a portable fallback, parallel scans,
  zone maps, dictionary-encoded text, dense-key tables, column pruning and bounded top-N.
- **Layout-independent results**: `SUM(f64)` is correctly rounded, so row order,
  batch size and thread count cannot change any result.

## Build and run

Built and tested with Rust 1.101. On Windows it also needs the Visual Studio C++ build tools
and a short checkout path: `link.exe` fails (LNK1104) near 260 characters, in which
case set `CARGO_TARGET_DIR` to a short directory.

```
cargo build --release
cargo run --release --bin jssdb -- run examples/revenue.jqir --table orders=examples/orders.csv --check
```

`cargo test --workspace` runs every test. `JSSDB_SEED` and `JSSDB_CASES` steer the
random-plan tests. Benchmarks: [methodology](docs/benchmark-methodology.md),
[results](docs/performance-results.md).

## Documentation

[Architecture](docs/architecture.md) ·
[JQIR specification](docs/jqir-specification.md) ·
[Execution](docs/execution-engine.md) ·
[Storage](docs/storage-design.md) ·
[Optimizer](docs/optimizer-design.md) ·
[Hardware](docs/hardware-backends.md) ·
[Decisions](docs/decisions.md) ·
[Research](docs/research.md) ·
[Roadmap](docs/roadmap.md)
