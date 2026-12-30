# Execution

**Reference** is a row-at-a-time tree walker, kept naive on purpose. Its join is a nested
loop. It shares two pieces of code with the vectorized backend: `sort_rows` and `ExactSum`.
Differential tests cannot expose a bug there, so both have direct tests; `ExactSum` is
checked against 600 vectors from CPython's `math.fsum`.

**Vectorized** lowers a logical plan to pipelines: a source plus filter, project and probe
steps. Join builds, aggregates and sorts are materialised first.

- Batches hold 2048 rows. Filters mark rows in a bitmap instead of copying them.
- Integer arithmetic runs on whole batches and tracks overflow. Only if a batch overflows
  are the live rows re-checked, so filtered-out and NULL rows never raise errors.
- Workers claim 32 batches at a time from a shared counter. The worker count is capped by
  the work left after zone-map pruning.
- Joins and groupings on dense integer keys index an array directly; others are hashed.
- With many groups, worker results are merged in parallel by key partition.
- Columns that nothing reads are not gathered.
- Sort with a limit up to 10,000 keeps only the best rows.

Not parallel yet: join builds and full sorts.

All `unsafe` code is in the AVX2 part of `kernels.rs`. It is reachable only after runtime
CPU detection and is tested against the portable versions.
