# GPU backend

`jssdb-gpu` runs filters and aggregates over one table on a Vulkan device. It is optional:
no other crate depends on it, it builds without a GPU, and it returns the reference
interpreter's result or says that it cannot.

```rust
let engine = GpuEngine::new()?;              // Err: "unavailable (reason)"
match engine.execute(&plan, &db)? {          // Err: the query's own error, e.g. overflow
    GpuOutcome::Done { result, timings } => ..,
    GpuOutcome::Unsupported(reason) => ..,   // use another backend
    GpuOutcome::DeviceFailure(reason) => .., // likewise
}
```

## What runs

A scan, any number of filters, then one aggregate.

| | Supported | Unsupported |
|---|---|---|
| Predicates | all comparisons of i64, f64 and bool columns, literals and boolean expressions; `is-null`, `and`, `or`, `not` | arithmetic, `to-f64`, `if` |
| Text | a dictionary-encoded column against a literal or itself; `is-null` and `count` of any text | other uses of plain text, functions on text, comparing two text columns |
| Aggregates | `count`; `sum`, `min`, `max` of i64; `sum` of an f64 column; `min`, `max` of f64 and of dictionary text | `min`, `max` of bool |
| Keys | none, or bool, i64 and dictionary columns whose combined value range fits workgroup memory | f64 or plain text keys, wide ranges |

Projections, joins, sorts and limits are unsupported. So is a predicate of more than 512
generated statements, or a plan with more input buffers than the device binds (at most 64
are requested; a nullable column needs two).

How many groups fit depends on the aggregates. With 32 KiB of workgroup memory there is
room for 8191 counters of 4 bytes. An i64 sum takes four per group, an f64 sum 267, and
`min` and `max` 8 bytes each. NULL always takes one slot per key.

## Why the results are exact

- **Comparisons** use integers only. An f64 becomes an i64 whose order is the semantic
  order: every NaN maps to the maximum, both zeros to 0. The shader never touches a float,
  so flushed subnormals and rounding modes cannot matter.
- **sum(i64)** adds the four 16-bit limbs of each value separately. A workgroup reads at
  most 65,536 rows, so its 32-bit counters cannot overflow. They are then added to 64-bit
  totals, and the host combines those in 128 bits and judges overflow once.
- **sum(f64)** does the same with the value as an integer multiple of 2^-1074: 132 limbs for
  positive and 132 for negative values, plus counts of NaN and infinities. The host feeds
  the limbs to `ExactSum`, which rounds once.
- **min and max** are 64-bit atomic maxima of an order-preserving unsigned form.
- **Text literals** become a position among the sorted dictionary codes.
- Every query also counts the rows it scanned. If that differs from the table's row count
  the outcome is `DeviceFailure`, not a result.

## How it runs

The plan becomes one WGSL compute shader. Literals are parameters, so plans that differ only
in literals share a compiled pipeline; the last 64 shapes are kept, then all are dropped.

Columns are cut into chunks of 2^24 rows, or 2^22 if the device is not a discrete GPU. A
chunk is the unit of storage, caching and dispatch. No column buffer exceeds 128 MiB, so
binding limits do not restrict table size. Each chunk is its own submission and at most five
are queued, which lets the desktop use the GPU in between.

**Cache.** Column chunks stay in device memory up to `GpuOptions::memory_budget` (4 GiB by
default), least recently used out first. A table larger than the budget is streamed through
it, and then gains nothing from the cache. If the columns of a single chunk exceed the
budget, the plan is unsupported.

**Identity.** Each `Column` holds an `Arc<u64>` with a number from a process-wide counter.
Columns are immutable, and only clones share the number, so it names the contents: a
replaced or re-encoded column always has a new one, whatever its address. The cache keeps a
`Weak` to it, and before each query frees the chunks of columns that no longer exist.

**Stopping.** `execute_with` takes a token that stops a query. It is checked at the start, after waiting
for other queries, and before each chunk. A dispatch cannot be interrupted: up to five
that were already submitted run to their end, which the next query has to wait for. Complete
chunks stay in the cache.

**Failures.** On an allocation failure the engine evicts everything and retries once. After
any failure it empties the cache. If the device is lost or does not answer for 20 seconds,
all later calls return `DeviceFailure`; create a new engine to recover.

An engine can be shared between threads. It runs one query at a time.

## Timings

`total` is the wall time of the call, and is the only query time. Its parts:

| Field | Meaning |
|---|---|
| `lower`, `queue`, `compile` | plan to shader text; waiting for other queries; shader to pipeline |
| `prepare` | allocating and evicting buffers |
| `transfer` | host to device: writing staging buffers, copying, waiting |
| `dispatch` | first dispatch until the results are complete |
| `readback` | device to host, and decoding |

`kernel` is separate: shader time by the device's timestamps. It overlaps `dispatch`, and
later uploads if there are several chunks. It omits submission and waiting.

To measure on a quiet machine (about 15 seconds here, 1.6 GB of host memory and 1.2 GB on
the device):

```
cargo run --release -p jssdb-gpu --example measure [max rows]
```

It compares with the vectorized CPU backend on all threads, checks that the results agree,
and prints latency up to 50M rows, cold (columns uploaded each time) and resident. Both
exclude the compilation of the shader, which is printed separately.

## Device selection

Discrete GPUs are preferred over integrated and virtual ones. Software renderers and devices
of unknown kind are rejected, as are devices without 64-bit integers and 64-bit atomics.

With `JSSDB_SOFTWARE_GPU=1` a software renderer is accepted if there is nothing better. It is for
tests on machines without a GPU, such as Mesa's `llvmpipe` in the automatic checks, and much slower
than the CPU backends. The tests of this crate then fail, instead of skipping themselves, if there is no device.

## Why wgpu

The alternatives were `ash` with `naga` as shader compiler, and hand-assembled SPIR-V. What
`wgpu` 31 offers was checked in its source and on the device:

| Need | `wgpu` on the RX 7900 XTX |
|---|---|
| 64-bit integers | `SHADER_INT64`, present |
| 64-bit atomics | `SHADER_INT64_ATOMIC_ALL_OPS`, present |
| f64 comparison | not needed, done on integers |
| Storage buffers above 128 MiB | possible, but chunks avoid the need |
| Timestamps | present, in passes and encoders |
| Own staging buffers | `MAP_WRITE` with `COPY_SRC` |

It covers all needs through a safe API, so the crate keeps `forbid(unsafe_code)`; `ash` would
make every call `unsafe` and need its own allocator, barriers and synchronisation. `wgpu`
also compiles WGSL itself, so no SDK is needed. The price:

- About a hundred crates in the lock file, though only for those who build this one.
- One queue. The device's separate transfer queue is not used.
- No choice of memory type. With a resizable BAR, staging buffers lie in device memory, so
  the processor's writes cross the bus themselves.
- Bounds checks in shaders stay on, since turning them off is `unsafe`.

One trap was found. AMD's driver 26.12.1 lets buffers start at multiples of 4 bytes, but
64-bit atomics at an address that is not a multiple of 8 silently hit the wrong place. The
crate rounds all buffer sizes to 16 bytes, which keeps neighbours aligned, and the row count
above would reveal a misaligned output buffer.

## Limits

- Tested on one GPU, driver and system. Integrated and virtual devices are untested.
- A query that waits for another one notices its token only when its turn comes.
- Zone maps are not used: every row is read, even where the CPU backend could skip.
- This crate does not decide whether the GPU is worth using; [the engine](engine.md) does.
- A real out-of-memory condition was not provoked, only simulated, as was a lost device.
- Dictionary codes and column statistics are trusted to be consistent, as `Column` ensures.
