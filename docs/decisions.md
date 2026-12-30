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

**No JIT yet.** Published comparisons find compiled and vectorized engines close overall
([research](research.md)). The largest losses here were algorithmic, and cheaper to fix.

## Experiments

Times are medians on 10M rows; see [results](performance-results.md).

**Kept**: zone maps, dense keys, column pruning, allocation-free key encoding, bounded
top-N, partitioned merge, and a worker count based on the remaining work. They were
measured together, so their separate contributions are known only where one query isolates
one change.

**Failed: hashing 2M keys on 24 workers.** 184 ms (`results/optimized.txt`), against 131 ms for the pinned one-thread
run. Each worker saw most keys, so local aggregation reduced nothing.

**Failed: five workers with dense arrays.** 142 ms, against 143 ms for one worker in the
same unpinned setup. One worker is used because it costs less CPU for the same latency. The
likely fix is to partition rows by key before aggregating.

**Bugs found by the tests**: the differential tests caught an integer overflow in the first
join and group hash function. Six bugs planted by hand (NaN order, NULL join keys, errors
from filtered rows, NULL logic, merged counts, sort ties) were all caught.
