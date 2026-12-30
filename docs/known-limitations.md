# Known limitations

- **Read-only and in-memory.** No updates, transactions, persistence or recovery, and no
  ACID property is claimed.
- **No SQL.** Plans are written as JQIR or built in Rust.
- **No JIT, GPU backend, cost optimizer, telemetry or learning.**
- Storage adapts to the data only, by one fixed rule for text, not to the workload.
- Types are bool, i64, f64 and utf8. No dates, decimals or implicit casts.
- Joins are inner equi-joins only. The build side is always the right input and is built on
  one thread.
- Full sorts and final results use boxed rows, which is slow and memory-hungry.
- Row limits exist (50M materialised rows by default), but no byte budget. Running out of
  memory aborts the process. A runaway query cannot be cancelled.
- A grouped `sum` over f64 uses about 600 bytes per group.
- Loading goes through boxed values and is slow. The CLI reads a whole CSV into memory.
- The parsers are fuzzed by mutation in the test suite, not by a coverage-guided fuzzer.
  The CSV loader is not fuzzed.
- Tested only on Windows x86-64, on one machine.
