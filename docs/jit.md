# Native code generation

`jssdb-jit` compiles a whole `scan -> filters / projections -> aggregate` pipeline into
one machine-code loop with [Cranelift](https://cranelift.dev). Each row goes through all
operators before the next is read; there are no batches and no intermediate arrays.

```rust
let engine = JitEngine::new(); // share it between threads
match engine.execute(&plan, &db, JitOptions { threads: 8 })? {
    JitOutcome::Executed(result, stats) => { /* stats: cache_hit, compile_time, execution_time */ }
    JitOutcome::Unsupported(reason) => { /* run another backend */ }
}
```

`Err` means that the query itself failed, for example by an overflow, or that a table's
schema has changed since validation. Results and errors are those of the reference
interpreter.

## What is supported

- The plan's root is an aggregate over any chain of filters and projections over one scan.
- All expressions on i64, f64 and bool except `if`.
- Text: comparison of a dictionary-encoded column with a literal, `is-null`, `count`, and
  `min` / `max` of a dictionary-encoded column or a literal.
- `count`, `sum`, `min`, `max` without keys, or with one key that is a plain integer or
  dictionary-encoded column spanning at most 65,536 values.

Everything else is `Unsupported` with a reason: joins, sorts, operators above the
aggregate, computed, bool, f64 or multiple keys, plain text wherever its characters
matter, functions on text, and comparisons between two text columns. So are plans with more than 2,000
operations or 64 float sums, grouped float sums with more than 16,384 (group, sum) pairs,
and hosts that Cranelift does not support or that are not 64-bit little-endian.

There is no memory limit parameter; the only materialised rows are the groups.

## How it works

1. **Lowering** (`program.rs`) turns the plan into a flat list of typed operations and
   shares equal ones. Projected expressions nobody reads stay in the list, because they
   may raise errors.
2. **Code generation** (`codegen.rs`) emits the loop. Ungrouped accumulators live in
   registers; grouped ones in an array indexed by `key - min` or by dictionary code.
3. **Execution** (`lib.rs`) hands zones of 65,536 rows to threads. Every thread has its own
   state and the states are merged. All accumulators are exact and order-independent, so
   the thread count cannot change a result.

Semantics worth knowing:

- Integer operations compute an error flag, which counts only if the row passed the
  filters so far and the operands are not NULL. Division replaces a bad divisor by one
  first, since the machine instruction would trap even on rows that do not count.
- A filter is normally a jump. If little work follows it (at most 8 operations, no division,
  no float sum, no group key), its result is kept as a mask instead, which a branch
  predictor cannot get wrong. This is a fixed rule that does not look at the data.
- Integer sums are i128. Ungrouped float sums inline the accumulation of `BinnedSum`;
  grouped ones call `ExactSum::add`. `min` and `max` of floats compare integer keys of the
  same order, in which NaN is largest; a zero is always reported as +0.
- Zone maps skip zones only while nothing evaluated up to and including the filter can
  raise an error, which here means integer arithmetic.

Generated code is scalar. It uses no SIMD beyond what single float operations need.

## The kernel cache

The code generator's only input besides the host's instruction set is the lowered program:
operations, column representations, presence of validity bitmaps, accumulators, key. That
program, compared in full, is also the cache key. A kernel therefore cannot be reused where
one of its assumptions fails: replacing a table by one with another representation or a
new validity bitmap leads to another program. The base and width of [narrow numbers](storage-design.md#narrow-numbers) are
constants in the code, so a column that gets another base needs another kernel.

Literals are parameters, not constants in the code, so queries that differ only in their
literals share a kernel. The price is that the compiler cannot simplify, say, division
by a known constant. Three facts about literals are part of the program: whether one is
NULL, whether it is NaN, and which literals of a plan are equal, since equal ones share a
parameter and with it any expression built on them.

A comparison of text with a literal becomes one integer comparison of the code with a
bound looked up in the dictionary. The bound is a parameter as well, so a kernel does not
depend on the dictionary's contents.

The cache keeps the 64 most recently used kernels (`with_capacity` changes that). When
several threads need the same new kernel, one compiles it and the others wait. An evicted
kernel stays valid for queries that are using it; its memory is freed after the last one.

## Safety

- Code is generated only from a `ValidatedPlan`.
- All `unsafe` code is in `kernel.rs`. `Kernel::run` checks the representation, length and
  validity of every column, and the size of the parameters and of the state, before each
  call. Kernels check group slots against the state's size themselves instead of trusting
  column statistics.
- Cranelift's verifier checks every kernel, in release builds too.
- Kernels contain no references to external symbols; a kernel that would need one is
  refused. The one helper, `ExactSum::add`, is called through a pointer argument.
- Large stack frames probe the stack page by page.

**W^X on Windows.** Code is written to read-write pages, which are then switched to
read-execute with `VirtualProtect` before the first call and never become writable again.
A test asks the operating system for the protection and for the release of the memory.
There is one gap, in the `memmap2` crate below cranelift-jit 0.139.1: it maps a new, still
empty block as read-write-execute and restricts it to read-write in a second call. No code
is in the block at that moment. The underlying section object also permits
execute-read-write, so page protection guards against stray writes but is no barrier to
code that already runs in the process and calls `VirtualProtect`.

## Limits

- Tested only on x86-64, on Windows and Linux. The generated code has no x86-specific parts, but it has
  not been run on another architecture.
- No unwind information is registered for generated code, so debuggers and profilers
  cannot walk the stack through a kernel. Nothing unwinds through one: the helper aborts
  the process if it panics.
- Unsupported plans are lowered again each time to find that out; this is not cached.
- `execute_with` takes a token that stops a query. It is checked before compiling and before every
  zone. Compiling itself cannot be interrupted.

## Tests and measurement

`cargo test -p jssdb-jit` runs random plans against the reference interpreter, on plain and
dictionary-encoded copies of the data; `-- --nocapture` prints how many plans were
supported and why the others were not. `JSSDB_SEED` and `JSSDB_CASES` explore further.

`cargo run --release -p jssdb-jit --example measure` prints compile time and cold and warm
latency against the vectorized backend for several queries and row counts.
