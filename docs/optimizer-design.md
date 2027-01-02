# Optimizer

The crate `jssdb-optimizer` rewrites plans, estimates their size and cost, records what
queries did, learns which backend is fastest, and advises on storage layout. It is a library;
[`jssdb-engine`](engine.md), which also chooses the backend, uses all of it. `Planner` only rewrites and runs the plan on a given
backend: `jssdb sql` and `run`, the server with both protocols, statements that store the result of a query, and the platform go
through it. It leaves plans alone that read no table of at least 20,000 rows, or one table without anything to improve. What it
learns about tables it keeps by name and collects again when a table has changed by a tenth. If a rewritten plan takes too
much memory, the plan as written runs. `--backend reference`, and so `--check`, always runs the plan as written.

Only the rewriter touches a query, and its output is validated like any other plan. All other
parts merely rank alternatives that return exact results.

## Use

```rust
stats.collect("orders", table);                              // after every table change
let plan = rewrite(&plan, &db, &stats);
let e = estimate(&plan, &stats);
let candidates = [Candidate::new(models.current(), &e.features, backend, needs_compile), ...];
let d = learner.decide(e.fingerprint, &candidates).unwrap(); // only backends that support the plan
// run on d.backend(), stopping after d.time_limit() if there is one
learner.observe(d, Outcome::Finished { one_time, execute });
log.push(Record::new(&e, backend, rows, one_time, execute));
```

`calibrate(models.current(), log.records(), &config)` returns a new model to `install`.
`advisor.advise(&log, &stats)` returns layout advice, which `apply(&advice.action, table)`
turns into a new table. Tell the advisor with `applied`, and collect statistics again.

## Rewrites

- Constants are folded, `not` is pushed into comparisons, neutral operands are dropped.
- Filters are split into conjuncts, moved through projections and into join inputs, and merged.
- What all branches of an OR share becomes a conjunct of its own: `(a and b) or (a and c)` is `a and (b or c)`,
  also with NULL. An OR that needs both inputs of a join stays above it, but if every branch says something about
  one input alone, those parts filter that input as well. A comparison of two join keys is dropped above the join.
- Sorts whose order nothing can see are dropped.
- A left join becomes an inner one if a filter above it, or the key of another join, is never true for a row without a
  partner (`strict.rs`), and nothing in between can fail. Its columns stay nullable in the output: `if(true, x, null)`.
- A sum of integers that are first turned into floats, as in AVG, adds up the integers and turns the result into a float (`sums.rs`), if all rows of
  the table together stay below 2^53, up to where a float holds every integer. `COUNT(x)` without NULLs counts rows, and equal aggregates are computed once.
- Trees of 3 to 12 inner joins on equal keys are put into the order with the least estimated work (`reorder.rs`), if that
  saves 10%. Projections that only pick columns and filters that cannot fail may lie in between. Keys that are equal
  through a third table count as equal. All connected sets of tables are tried, unless there are more than 300.
  Left joins between them are done last, unless one of the inner joins needs a column that they add. With them, two
  inputs are enough.
- The input of a join whose hash table takes less work goes to the right, where the table is built, if that saves a sixth. A
  table that is used as it is costs less to build on than an equally large result that has to be copied first, and dense
  integer keys less than others. A projection restores the column order and is absorbed by a projection or aggregate above.
- A semi or anti join, which is what `EXISTS` and `IN (SELECT ...)` become, moves below the joins and groupings under it
  to the input that its columns come from.
- One side of a join is restricted to the keys that the other side has, if it would otherwise be grouped, joined or
  put into a hash table as a whole. The keys come from a cheap part of the other side, which is computed a second
  time. In plans this is a semi join with a relation whose only column is called `reduced`.

- A grouping above a join whose keys contain those of the join groups one side before the join (`early.rs`): sales are added up per
  customer before the names of the customers are looked up. Only below inner and left joins without a further condition, for COUNT, MIN,
  MAX and sums of integers that cannot overflow, whose arguments all come from that side. From 100,000 rows and four rows per group on, by estimate.

The two about semi joins (`reduce.rs`) are chosen by estimated work in rows: a move must save 2% of the join and all below it, a copy 20%,
and both 50,000 rows. They are not tried if no table has 20,000 rows or one lacks statistics. `rewrite_eagerly` does
all that is legal, so that the random tests reach them with small tables.

Apart from that, other joins than inner ones keep their order, and filters stay above aggregates.

Parts that occur more than once in the rewritten plan, such as a `WITH` that is used twice, are computed once (`shared.rs`,
and `share` in `jssdb-execution`). This is done for the largest parts that group, join or number rows, if they are
estimated to yield at most 200,000 rows and to take clearly more work than keeping these. They become tables that only
this query sees. They count towards its memory limit until it ends. If computing one fails, or there is not enough memory
with them, the plan runs as a whole.

Errors are part of the result, so no rewrite may evaluate a fallible expression on more or on
fewer rows. Only i64 arithmetic can fail in an expression. Hence:

| Rewrite | Legal only if |
|---|---|
| Move a filter through a projection | Neither the filter nor any projected expression can fail |
| Move a conjunct into a join input | No conjunct of that filter can fail |
| Merge two filters | Neither can fail; `and` evaluates both sides on every row |
| Drop an operand, as in `x and false` | The operand cannot fail |
| Remove rows below a join, filter, projection or grouping by a semi join | Nothing evaluated in between can fail. A sum over i64 counts as safe only if all rows of its table together cannot overflow, which `Catalog::largest_sum` tells from the table itself, not from statistics |
| Take apart an OR | No conjunct of that filter can fail |
| Fold a constant | Evaluating it does not fail; `1 / 0` stays |

An output expression is not folded if that would change its nullability. A moved predicate may
grow to at most 256 nodes. If a rewritten plan fails validation, for example by being too deep,
the original is used. A wrong estimate can put the larger input on the build side, which costs
time and memory and may hit the memory limit where the original plan would not have. The engine
then runs the original.

## Estimates

`collect` reads one random row from each of 1024 equal parts of a table and takes minimum,
maximum, NULL count, dictionary size and zone maps from storage. Filters and projections are
estimated by running them on the sample, which handles any expression and correlated columns.
If a column is too large to be loaded, the rows come from at most 32 parts of the table, each as long as a zone,
and the bounds and zone maps from the index of its file. That takes about as long as reading 32 zones of each such
column that the query uses, once for a table until it changes much. A column that no query read yet is unknown, and
conditions on it are not run on the sample.
Joins and aggregates use distinct counts. Above them no sample is left, and predicates are
estimated from ranges and distinct counts, assuming independence.

Distinct counts from a sample are too low for skewed columns. `sketch_distinct` replaces them
with a sketch over all rows. Both calls return the rows read and the time spent.

Weak spots: conditions that match nothing in the sample are guessed at up to half a sample
row (about 0.05% of the table), several correlated join keys, and skewed join keys. Column
statistics are not refreshed automatically. Statistics of a table with another schema are
ignored, and `Estimate::complete` is then false.

Parts of columns that are not loaded are read without a lock, so other queries go on meanwhile. Two queries may
read the same parts then. Cancelling a query ends this, too. A column that cannot be read stays unknown until it is
loaded or its table changes, and the query itself reports the damage.

`cargo run --release -p jssdb-optimizer --example estimate_quality [ROWS]` prints the q-error
of 18 queries on generated data, with and without sketches.

## Cost model

Per backend kind, predicted time is a sum of 14 non-negative coefficients times amounts of
work: bytes and rows scanned, expression evaluations, grouped rows, groups, build and probe rows, and so on.
Shared work is divided by the thread count. Compilation is predicted separately, per operator.

**The default coefficients are uncalibrated guesses.** `calibrate` fits them to telemetry by
bounded least squares on relative errors, discounting outliers and weighting rounds so that
predicting too little counts as much as predicting too much. It holds out a quarter of the
queries, with all their runs, and rejects a fit whose predictions for them are off by more than
1.5 times at the median or 4 times at the 90th percentile, or which is no better than the
calibrated model in use. Terms that never occurred are listed and keep their old coefficient.
A kind without an accepted fit stays as it was, so calibrate all kinds before comparing them.
`ModelStore` keeps the last 16 versions for `rollback`.

Dividing by the thread count is a simplification: memory bandwidth limits scans earlier.
Rows in zones that zone maps skip cost nothing. `unpruned_features` gives the amounts for a
backend that skips nothing.

## Telemetry

A log keeps the latest records up to its capacity: fingerprint, features, estimated and actual
result rows, backend, compile and execution time, and up to 64 column uses with their layout.
Row counts inside the plan are not recorded, because the backends do not report them.

The fingerprint ignores output names, literal values and the order of commutative operands. It
includes rough estimated sizes and dictionary encoding. So queries that differ in constants
share what was learned unless their sizes differ a lot. A collision can only cost time.

The text form has a header, a line that names the environment, and one line per record. In another
environment it is not used, because its times say nothing there. When loading, every field is range-checked
and bad lines are skipped and counted. The file size is for the caller to limit.

## Learning

The cheapest candidate by the cost model is the baseline. The rest is measurement:

1. The baseline must have run three times.
2. In about one of four runs, an alternative is tried if it is predicted at most twice as slow.
   Compiling is allowed once the query has cost as much time as compiling would.
3. After three runs it is adopted if its median is 10% lower, otherwise blocked.
4. An adopted backend whose recent median exceeds the baseline's by 20% is dropped and blocked.
   Each block lasts twice as long as the last. The baseline is measured again now and then.

**Budget.** Before exploring, the whole time limit of the run is reserved. The time beyond the
usual median is then charged, or all of it if the run was stopped. If callers stop runs at
`time_limit`, total extra time, as measured against that median, never exceeds the budget. If
they cannot, the runs in flight may overshoot, and then exploration ends. The engine stops them at the
next check after the limit, and then asks `decide_again` for a choice that is no trial. The budget
covers the learner's lifetime, so usually that of the process, and is not refilled. Runs of an adopted backend that turns slow are not
exploration: the guard limits them, the budget does not.

Loaded telemetry never reaches the learner, so it can bias predictions but not the measured
baseline or the budget.

**Saving.** `save(environment)` writes choices and times as text, and `load` goes on with them if the
environment is the same; [engine.md](engine.md#keeping-what-was-learned) says what it consists of. An
adopted backend stays adopted only if the guard would keep it on the saved times. Every line is
checked on its own, and a wrong one can only cost time. The history of changes is not saved;
`rollback_to` a version before loading returns all queries to their baseline.

If the cost model's favourite changes, for example by a calibration, the old one's times still count:
it is adopted as soon as the new one has been measured to be slower.

Decisions depend only on the seed and the observations. `set_enabled(false)` always gives the
baseline. Changes are numbered, and `rollback_to` restores and blocks accordingly.

## Layout advice

The advisor weighs the time logged queries would have saved against the cost of building:

- **Dictionary encoding** for plain text columns that are grouped by or compared with literals,
  under the same size rule as `encode_text`.
- **Sorting a table** by a numeric column with selective filters, so that zone maps skip most of
  it. Rows are an unordered bag, so results stay the same. What queries on the currently
  clustered column would lose is subtracted. The advice is for one sort order per table, not
  for extra sorted copies.

Advice needs a benefit of twice the build cost, room in the storage budget, and agreement of two
evaluations with new records in between. After sorting, a table is left alone for 256 records.
Encoding is never undone. The cost figures are uncalibrated placeholders in `AdvisorConfig`.

## Fixed rules in the vectorized backend

These choices are made during execution and do not use the optimizer:

| Choice | Rule |
|---|---|
| Skip a zone | A conjunct cannot match and the predicate cannot fail |
| Pack grouping keys into one integer | Bounds or texts of every key are known and all combinations number at most 2^62. Up to 65,536 texts are merged if they come from several places; plain columns count up to 16,383 rows |
| Dense grouping | Up to 65,536 combinations, or 262,144 if there are 16 rows for each; on one thread as many as input rows |
| Scatter by key range | More combinations than that, but at most four per input row |
| Scatter without a range | More than 32,768 groups in a worker, and fewer than five rows for each |
| Put a table of groups aside and begin a new one | 32,768 groups of a worker, if at least half of its rows have the key of the row before |
| Partitions | One per 65,536 rows or combinations, at least 4 per thread, at most 128 |
| Join by dictionary code | At least 4 probe rows per string of the dictionary, at most 262,144 strings |
| Dictionary-encode text | At least 16 rows per value, at most 65,536 values, and smaller |
| Dense join table | Key range at most four times the build rows |
| Parallel merge | At least 20,000 groups across workers |

The thresholds are judgement, checked on one machine and one dataset.
