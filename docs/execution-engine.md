# Execution

**Reference** is a row-at-a-time tree walker, kept naive on purpose. Its join is a nested
loop. It shares two pieces of code with the vectorized backend: `sort_rows` (there for top-N
only) and `ExactSum`.
Differential tests cannot expose a bug there, so both have direct tests; `ExactSum` is
checked against 600 vectors from CPython's `math.fsum`.

**Vectorized** lowers a logical plan to pipelines: a source plus filter, project and probe
steps. Join builds, aggregates and sorts are materialised first. The inputs of a union
are read one after the other by the same workers, without a copy. Window functions sort their input with all threads and are then computed
by one thread, in one pass per function. Neither end of a frame ever moves back within a partition, so sums add what enters
and subtract what leaves, which is exact also for f64, and minima and maxima keep a queue of the rows that can still win.

- Batches hold 2048 rows. Filters mark rows in a bitmap instead of copying them.
- Integer arithmetic runs on whole batches and tracks overflow. Only if a batch overflows
  are the live rows re-checked, so filtered-out and NULL rows never raise errors.
- What is not a pipeline uses the workers, too, if it is large: joining the pieces of a build side, widening narrow numbers of a table that is used as
  a whole, and keeping a part of a plan that is used twice, which goes into a table column by column (`shared.rs`).
- Workers claim 32 batches at a time from a shared counter. The worker count is capped by
  the work left after zone-map pruning.
- Joins and groupings on dense integer keys index an array directly; others are hashed. If a join looks up at least eight
  times as many rows as the range of its keys, up to 4M, the keys may have any gaps.
- Columns and expressions that nobody reads are left out, except for expressions that can fail.
- If all grouping keys have known bounds or come from dictionaries, literals or small text columns, they
  are packed into one integer, with a code for NULL in each. `(product, month)` is then as cheap as one dense
  key. Other keys are kept as columns and found by hash.
- If the packed keys take at most 4,096 values and there are only sums and counts, a worker first adds up in integers of 64 bits that stay in the
  caches, four sums of a row with one instruction (`vectorized/few.rs`). Floats are split into one to three multiples of fixed powers of two for that, so nothing
  is rounded. Numbers that are too large, and floats of too different sizes, go the usual way.
- A comparison of a narrow column with a constant finds the first code whose value is large enough, and then compares codes of 1, 2 or 4 bytes, not values.
  Without grouping, counts, the smallest and largest value, and sums of integers use the codes, too.
- If only the first rows by some keys are wanted and columns are read in pieces, the keys are read first. The other columns are read only for batches with a row that
  is not behind what some worker already has.
- The build side of a join is the right one. Semi, anti and left joins build on the left side instead if the right one
  yields at least three times as many rows, judged from up to 16 batches of each side. Probing then marks the build
  rows that found a match. The rows that this decides about, all of a semi or anti join and those without a match of a left
  join, come from the marks in a later stage, which starts once all probing has ended.
- Which integer keys a build side has is kept as a set with one bit for each integer between the smallest and the largest key
  (`vectorized/keyset.rs`), if there are not too many gaps. A semi or anti join on one key without a further condition needs nothing else, so
  neither side gets an index. Before other joins such a set sorts out probe rows without a partner, straight from narrow numbers, if the join
  looks up at least four times as many rows as it has keys and there are gaps. This happens as early as the column of the key is there: before
  other joins, and before filters if the set has few of the keys, but never before something that could fail. It pauses for some batches
  when it lets nearly all rows pass, and is left out if memory is short.
- With a count of the keys before each word, a set also tells the place of a key among all keys. It then replaces the hash table.
- A batch of which at most one row in 16 is left after a filter or a set is copied into a small one (`vectorized/compact.rs`).
- `LIKE` on plain text searches the text of a whole batch at once for the longest part of the pattern, and checks only
  the rows where it occurs.
- A join on text that comes in dictionary codes looks up each string of the dictionary once, not each row.
- Integer sums are kept in 64 bits. Only sums that leave this range get a second word.
- Workers build a join index together through atomics. If the keys are dense and unique, the build
  columns are stored in key order instead, unless moving them costs more than the probes save. A build
  side that is a whole table is not copied first.
- Probes look up a whole batch at a time without branches on hits, so that cache misses overlap.
- With many groups, workers first scatter rows by key, and then each key range is grouped by
  one worker alone.
- If the rows of a group follow each other, as those of a document do, workers instead fill one small table of groups after the other, and
  the tables are merged by key range. Each group keeps the hash of its key, so merging reads the keys of equal groups only.
- Exact float sums split each value into two parts that add up without rounding error (after
  [Rump, Ogita and Oishi](https://www.tuhh.de/ti3/paper/rump/RuOgOi07I.pdf)). Batches whose values
  span too many magnitudes, or contain NaN or infinity, go to the exact accumulator instead.
- With more than 64 groups, each float sum is a pair of numbers whose sum is exact, 17 bytes in all. Only sums with more digits than
  a pair holds, and those of NaN or infinity, get an exact accumulator of their own, which takes about 600 bytes.
- Sums of squared distances from the mean keep the sums of x and x² of each group as integers in a common unit, 80 bytes in all, and need one pass over the rows. Only groups whose
  values span too many magnitudes, or contain NaN or infinity, get larger sums of their own.
- For quantiles each worker writes down values with their groups and sorts them by group at the end. Merging workers only links these lists, and
  each group then looks for its value without sorting the rest.
- Decimals with more than 18 digits are texts. Sums read 16 of their signs at once without a loop, and keep 128 bits for each group and a carry.
- Helper threads start one after another and only while work is left, so that short queries
  do not pay for threads they cannot use.
- Columns that nothing reads are not gathered.
- Sort with a limit up to 10,000 keeps only the best rows. Workers share the first key of the worst row that one of them
  would keep, and skip all rows behind it. If the first key is a column of the table, they start with the blocks whose zone maps
  promise the best values, skip blocks that cannot hold any better one, and read the other columns only where rows are left.
- Texts that a query computes or gathers are in one buffer per column and part of the work, not in one allocation each.
- Full sorts order 16-byte entries: the first key as an integer that sorts like the value, and
  the row's position. Other columns are read only on ties. Sampled pivots split the entries into
  buckets, which workers sort and write out independently, so there is no merge. Buckets past a
  larger limit are skipped.

Not parallel yet: turning a result without a sort into rows.

The [JIT](jit.md) and the [GPU](gpu.md) are separate backends for scans with filters, projections
and one aggregation. The [engine](engine.md) chooses among the three.

All `unsafe` code of this crate is in the AVX2 part of `kernels.rs`. It is reachable only after runtime
CPU detection and is tested against the portable versions.

## Memory limit

A query that would hold more than `Limits::max_bytes`, 2 GiB by default, is run again with
[temporary files](#temporary-files), and fails with `ResourceLimit` if that does not help either. All
threads of a query share one counter. Arrays are counted before they are allocated, and while one
grows, the old and the new copy both count. Texts are counted after each batch. When dropped,
memory is given back. Tables are not counted, nor are buffers of fixed size per thread, about 1 MiB each.

`tests/memory.rs` compares this with what the allocator hands out, for eleven query shapes, 1 and 8 threads
and limits from 1 MiB to 1 GiB. The worst peak, less 1 MiB per thread and one more, was 1.25 times the
limit; the test allows twice.

A grouping that scatters rows leaves half of the limit free. Beyond that it groups locally, which needs less
memory if there are few groups. The reference interpreter counts its boxed rows, so it needs other
limits than the vectorized backend. JIT and GPU keep at most 65,536 groups and do not count them.

## Temporary files

Only the vectorized backend uses them, and only after a query was refused memory: it starts again, and everything that
fits runs as before. Groupings with keys, joins on keys and window functions with `PARTITION BY` then work as follows (`vectorized/spill.rs`):

- Workers divide rows by the hash of their key into 16 to 1024 partitions. They collect rows until their share of the limit, an eighth to a quarter divided by
  the threads, is used up, and write them to a file, the partitions one behind the other in one piece. Numbers take as many bytes there as the largest distance
  between them needs.
- A worker of a grouping first collects groups of its own, so with few groups nothing is divided. After that all workers put their rows into the same
  groups, a table for each partition, and only what has no room in them goes to the file. Groups of its own for each worker would take as many
  times the memory as there are workers: that is why 16 threads once were slower than 4. All such tables of a query together take up to a quarter of the limit. If that leaves
  too little for the rest of the query, it runs once more without them.
- A query gives up its first run early if hardly any key of the first rows repeats and the rest would not fit.
  The same happens if the repeated keys among the first 65,536 rows of a worker suggest more groups than fit. That estimate
  also decides how large the hash table of a partition is at first. If the temporary files then fail, for example because the disk is full, the query
  runs once more and uses all of its memory. A join whose right side turns out to be small stays in memory, too.
- Rows with equal keys are in the same partition. So each partition is grouped, joined or passed to the window functions as if it was all there is, and only when the
  operators above ask for its rows. They filter, count or keep the first rows without ever having all groups in memory.
  Partitions run side by side as long as they are expected to take half of what those tables leave of the limit.
- The file is in the directory of the database, or in that of the system for temporary files if there is none or it cannot be
  written. It has no name on Linux and is deleted by Windows when it is closed, so nothing is left if the process
  is killed. There is no limit for its size; a full disk ends the query with an error.
- On Windows each thread reads and writes through a handle of its own (`storage/src/handles.rs`), also in table files from 16 MiB on. Windows lets threads that share
  one wait for each other, even if all they read is in its memory.

What still has to fit into the limit: the rows of a result, sorts without a small `LIMIT`, window functions without `PARTITION BY`, and all rows of a partition, which can be too many if one value of the key is very frequent.

`VectorOptions::with_spill` makes tests use the files at once. The random plans of `tests/differential.rs` run with it, too.

## Results as tables

`collect` returns the result of a plan as a table instead of rows. Workers gather 65,536 rows at a time and hand them to a `Spool`, which keeps
them in memory up to a given size and writes the others to a temporary file. The columns of the table then refer to that file, and
storing the table copies them piece by piece. The command line and the server use this for `CREATE TABLE ... AS` and `INSERT ... SELECT` once
the result was too large for the usual way, which is faster for few rows and keeps text encoding and narrow numbers as they were. A result with `ORDER BY` keeps its order, but its rows have
to fit into the memory limit. `tests/differential.rs` compares `collect` with the reference interpreter for all random plans.

## Stopping a query

`execute_with` takes a `Cancel` token, which fires by hand or at a deadline. Every loop over
rows checks it about once per 65,536 rows, and a join also for every batch it emits, because one
input batch can match any number of rows. A check reads one flag and, if there is a deadline, the
clock. The query then ends with `Cancelled` or `DeadlineExceeded`. The reference interpreter does not
check while it sorts, and no backend while it frees memory.
