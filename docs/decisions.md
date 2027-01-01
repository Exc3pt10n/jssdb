# Decisions and experiments

## Decisions

**Exact `SUM(f64)`.** Ordinary float sums depend on row order, so a layout or thread change
could change results. Defining the sum as correctly rounded removes that. It was slower than DuckDB's inexact sum at
first, and is [faster on one thread and level on 16](performance-results.md) since the sums are split without error.

**`and` does not guard errors.** Evaluating both sides gives every backend the same errors
in any evaluation order. SQL users may find this surprising, so a SQL frontend must
translate with care.

**Ties broken by value.** Otherwise `limit` would depend on physical order.

**Own text format, no dependencies.** The codecs are small and fully under test.

**Sorted dictionaries.** Sorting costs little for few distinct values and lets range
comparisons run on codes. The price is that adding a new string means [renumbering the column](storage-design.md#appending-rows).

**Renamed.** The project was called NEXUS DB and its IR NQIR until 30 December 2026. The
name was already taken by another database.

**Cranelift for the JIT, wgpu for the GPU.** Both are pure Rust to build and need no SDK. Details
and prices are in [jit.md](jit.md) and [gpu.md](gpu.md#why-wgpu). These two and the platform are the reason for most
third-party crates; the [core crates](architecture.md) have few.

**`regex` for regular expressions.** Its matching time is linear in the text whatever the pattern, which
matters for queries from outside. An engine of our own with that property would be a project of its own, and
slower. It brings four more crates, all widely used.

**`parquet` for Parquet files.** The format has many encodings and two page versions, and writers differ, so a decoder
of our own would be long and would fail on files nobody here has seen. The crate is the official one of Apache Arrow. It is used
without Arrow, which leaves about 30 more crates and 14 s of building on 4 cores, under Apache-2.0, MIT and BSD licenses. One of them
compiles the C code of Zstandard. The crate panics on some damaged files, which is caught. All of it is
in `jssdb-parquet`, which the command line, the server and the platform use.

**mimalloc on Windows.** Threads that grow many vectors at once made each other wait in the allocator of Windows. With mimalloc the
22 queries of TPC-H took 0.6 instead of 2.6 s at scale 1 ([measured](../benchmarks/results/tpch-like.tsv)), and times
varied less. Only the programs set it, the library crates leave the choice to whoever uses them. On Linux a first comparison showed no
clear gain, so the allocator of the system stays. It is version 2 since 3.3.2 turned out to crash when the first thing a thread does is to
resize a block (test: `jssdb-cli/tests/allocator.rs`); the figures here are from version 3. The price is
memory: while the queries ran, the process typically held 2.4 instead of 1.3 GiB at scale 1 and 7.9 instead of 6.1 GiB at scale 5. How much an idle
server gives back has not been measured. It is C code under the MIT license, like the crate around it. The feature
`system-allocator` of `jssdb-cli` leaves it out, for comparing.

**The platform tells the allocator of Linux to give memory back.** It keeps what is freed, a part for each thread. A platform
with 3 million rows that loaded every 30 seconds while 200 people worked needed about 100 MB, but held more each time, until the
system ended it at a limit of 1 GB after three minutes. Now pieces from 1 MiB on go back at once, and the rest after each run
(`jssdb-hardware`). No slowdown could be measured. With mimalloc memory did not grow either, but 500 people at once took up to 900 MB,
because every connection has a thread of its own. `jssdb serve` does the same, and gives back the rest after each checkpoint: with 3 million
rows, 300,000 of them replaced every one and a half seconds, 50 single `INSERT`s and 20 sums a second, it held 60 to 165 MB instead of 330 to 430.
There it did not grow without end before either.

**Dates are integers with a note.** The schema says what the integers stand for, and plans do not
know. New types in plans would have meant changes in every backend for the same machine code. The price is that a
plan written by hand sees integers, and that extracting a minute costs several integer operations.

**Counting distinct values by grouping twice** instead of a new aggregate, for the same reason. The price
is reading the input once more for each count that has other aggregates beside it.

**Damage is an error by default.** Opening fails if any table is damaged, and working with the rest
must be asked for. A query over a database with a table silently missing is worse than an error.

**Recovering keeps only complete rows.** Filling lost values with NULL would save more, but a NULL that
means "lost" cannot be told from a real one afterwards. Whoever wants the rows without a broken
column has to leave that column out by name.

**A damaged database is recovered into a new directory.** Repairing it in place would need less space, but
would destroy what a second attempt might need, and a crash in the middle would need a protocol of its own.

**A copy of the manifest, not of the log.** The manifest is small, and without it no file can be interpreted.
The copy costs two more syncs per create, replace, drop and checkpoint. Copying the log would double the cost of every append.

**Deleting rewrites the columns in memory.** Marking rows as deleted would make a small delete much cheaper, but every
scan, zone map and backend, and also the generated code for CPU and GPU, would have to skip them. The log
already stores only positions, so such marks could be added later without changing the files.

**An update is a delete and an append.** One kind of log entry serves both, and a changed row can be recovered
from the log alone. The price is that all columns are logged, and that changed rows lose their place.

**Log entries name rows by position.** Repeating the condition during recovery would need the SQL frontend in the storage layer and
the same result from every future version. Positions depend on all entries before them, so each such entry
says how many there were.

**Fixed backend by default.** The CLI uses the vectorized backend unless told otherwise. The
automatic choice needs repeated queries and a calibration to pay off.

**Learned choices are bound to the exact build.** They are discarded after any change to the engine's
source. A version number would have to be raised by hand whenever something gets faster, and forgetting
it would keep choices that are no longer right. Learning again costs little.

**The advisor only advises.** Changing a layout takes seconds and memory, so a caller decides.

**Numbers are narrow in memory and compressed in another way on disk.** In memory every backend has to find a row with one addition, files only have to be small and quick to unpack.
At first only memory was narrow, so that older versions could open the files. Since [format version 2](storage-design.md#compressed-table-files) they cannot, and the old state is kept beside it.

**One width per column instead of blocks with their own.** Blocks would compress outliers and sorted columns better. But then
generated code, slices and appends would all have to know about blocks.

## Experiments

Times are medians on 10M rows; see [results](performance-results.md).

**Kept**: zone maps, dense keys, column pruning, allocation-free key encoding, bounded
top-N, partitioned merge, and a worker count based on the remaining work. They were
measured together, so their separate contributions are known only where one query isolates
one change.

**Kept: dictionary encoding.** Grouping by a 5-value text column fell from 278 to 76 ms and a
text filter from 103 to 8 ms. The roadmap goal of beating DuckDB on both thread settings
was met against `VARCHAR`, but not against a column declared `ENUM`.

**Kept: unrolled exact accumulator.** With the dictionary in place, exact float sums were
most of what remained. Writing three chunks without a loop took the same query from 76 to
50 ms. Ungrouped sums use another accumulator and did not change.

**Failed: hashing 2M keys on 24 workers.** 184 ms (`results/optimized.txt`), against 131 ms for the pinned one-thread
run. Each worker saw most keys, so local aggregation reduced nothing.

**Failed: five workers with dense arrays.** 142 ms, against 143 ms for one worker in the
same unpinned setup. One worker is used because it costs less CPU for the same latency. The
fix was to partition rows by key before aggregating, see below.

**Tests of the tests**: two bugs planted in the dictionary code were caught as well.

**Bugs found by the tests**: the differential tests caught an integer overflow in the first
join and group hash function. Six bugs planted by hand (NaN order, NULL join keys, errors
from filtered rows, NULL logic, merged counts, sort ties) were all caught.

**Kept: scattering rows by key.** `group_many` on all threads fell from 119 to about 31 ms and
now beats DuckDB.

**Kept: error-free splitting for float sums.** One thread went from 14.3 to 6.0 ms.

**Kept: helper threads on demand.** Summing 1M rows fell from 0.57 to 0.29 ms, and 10M rows did not
change. Before, starting 15 threads cost more than the work.

**Kept: typed min and max.** They no longer compare boxed values. The gain was not measured alone.

**Kept: balanced cost fit.** Relative errors punish predicting a tenth far less than predicting
tenfold, so fits came out about three times too low. Weighting by measured over predicted time, and
a separate term for grouped rows, brought the median error from 3.2 to about 1.4.

**Kept: no charge for skipped rows.** Predicates were charged for rows that zone maps skip.
`filter_none_match` was predicted at 4.7 ms instead of 0.05 and went to the GPU.

**Rejected: four interleaved accumulators** for exact sums. No gain; splitting made them obsolete.

**Kept after all: storing the join's build side in key order.** First rejected with 74 to 78 ms against
71 ms. It pays if the columns go straight from the table to their final place, with no gathering, no
index and, if every key of the range occurs, no lookup either. With the parallel build and the new
probes, the join fell from 72 to 23 ms on one thread and from 20 to 5.4 ms on 16.

**Kept: sorting integer prefixes in buckets.** Full sorts moved boxed rows and merged them on one thread.
`sort_1pct` fell from 26 to 15 ms on one thread and from 14 to 3.6 ms on 16.

**Kept: probing the hash index in rounds.** Checking one row after the other, with a branch on each
hit, took about 1.5 times as long on one thread (rough timing).

**Kept: at most 8 queries at once, splitting the threads.** With 32 clients the throughput rises
from 59 to 340 queries/s at 10M rows. Splitting matters more than the limit: 4 at once with all
threads each reach only 151. A query keeps its first share, since taking threads away from a running one
would need more coordination. The learner treats each share as a query of its own, because the fastest
backend may depend on it.

**Kept: a memory limit in bytes instead of rows.** A row says little: a group with one float sum takes
about 600 bytes, so the 50M rows allowed before could mean 30 GB. Each query has its own limit. One for
all together would make it depend on the neighbours whether a query fails.

**Found by measuring memory: a result array 70 times too large.** `collect` reuses the allocation it reads
from, here that of the exact sums, for one float each. Grouping 400,000 rows into as many groups on 8
threads held 251 MiB at its peak, and holds 91 now.

**Rejected: choosing layout and kernel together.** On 36 queries over one table it took exactly as long as choosing one after the
other, 93.7 s for 100 passes, against 562.7 s without choosing. See the [experiment](experiments/joint-choice.md).

**Kept: packed grouping keys.** Two keys used to be encoded as bytes and hashed for each row. As one integer
they index an array: `(product, month)` fell from 109 to about 15 ms on 4 threads of a cloud machine, and a
grouping with nearly as many groups as rows from 4.5 s to 0.2 s. The idea comes from the `packed` prototype
in `jssdb-experiment`; see [results](performance-results.md#grouping).

**Kept: multiplying instead of dividing** when packed keys are taken apart, which with millions of groups
costs one step per key and group.

**Kept: reading unions without a copy.** Together with numbering the texts of small plain columns, a grouping over
a union fell from 110 to about 15 ms.

**Kept: decoding narrow columns only when an expression reads them.** Decoding all columns of a batch first made `top_10` and
`sort_1pct` slower by up to two times, because they need most columns for a few rows only.

**No clear gain: 32, 64 or 256 partitions** instead of 128. One query got faster, another slower.

**Rejected: other batch sizes.** 1024, 2048 and 4096 rows made no difference.

**Reverted: `as_chunks` in the AVX2 kernels.** Suggested by the linter, it made `sum_int` 40% and
two filters 20% slower with Rust 1.101. It passed all tests and was found only in the final
measurements, which is why the benchmark now has `--against`.

**Measurement errors of our own**: a sort that seemed 7 to 24 times faster than DuckDB's, because
DuckDB's time included printing; and unpinned runs slowed by efficiency cores.

**More tests of the tests**: ten bugs planted in the splitting, grouping, min and max, JIT and engine
code were all caught. One engine test turned out to depend on the speed of the machine. It now
runs until every supported backend was chosen.
