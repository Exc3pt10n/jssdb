# Decisions and experiments

## Decisions

**Exact `SUM(f64)`.** Ordinary float sums depend on row order, so a layout or thread change
could change results. Defining the sum as correctly rounded removes that. The cost shows in
`sum_float`, where DuckDB's inexact sum is faster on one thread.

**`and` does not guard errors.** Evaluating both sides gives every backend the same errors
in any evaluation order. SQL users may find this surprising, so a SQL frontend must
translate with care.

**Ties broken by value.** Otherwise `limit` would depend on physical order.

**Own text format, no dependencies.** The codecs are small and fully under test.

**Sorted dictionaries.** Sorting costs little for few distinct values and lets range
comparisons run on codes. The price is that adding a new string would mean renumbering,
which must be revisited when tables become writable.

**Renamed.** The project was called NEXUS DB and its IR NQIR until 30 December 2026. The
name was already taken by another database.

**No JIT yet.** Published comparisons find compiled and vectorized engines close overall
([research](research.md)). The largest losses here were algorithmic, and cheaper to fix.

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
likely fix is to partition rows by key before aggregating.

**Tests of the tests**: two bugs planted in the dictionary code were caught as well.

**Bugs found by the tests**: the differential tests caught an integer overflow in the first
join and group hash function. Six bugs planted by hand (NaN order, NULL join keys, errors
from filtered rows, NULL logic, merged counts, sort ties) were all caught.
