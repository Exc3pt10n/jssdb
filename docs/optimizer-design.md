# Optimizer

There is no cost-based optimizer yet. Plans run in the order written. In particular, joins
are not reordered: the right input is always the build side. Filters are not pushed down.

Physical choices are fixed rules in the vectorized backend:

| Choice | Rule |
|---|---|
| Skip a zone | A conjunct cannot match and the predicate cannot fail |
| Dense grouping | Key range up to 65,536, or no larger than the input row count |
| Workers for a larger key range | One per 8 rows per key slot, at least one |
| Dictionary-encode text | At least 16 rows per value, at most 65,536 values, and smaller |
| Dense join table | Key range at most four times the build rows |
| Parallel merge | At least 20,000 groups across workers |

The thresholds are judgement, checked on one machine and one dataset. They are the first
candidates for calibration from telemetry (phase 5), with these rules kept as the fallback.
No learning component exists.
