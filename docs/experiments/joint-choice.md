# Experiment: choosing layout and kernel together

Does JSSDB get faster if it chooses the storage layout and the code that runs a query *together*
instead of one after the other, with all conversion costs counted?

**The rules below were fixed on 30 December 2026, before any measurement that counts, and do not change
afterwards.** Results go into this repository whatever they show.

**Result of 31 December 2026: stop.** On this workload, choosing together takes 0.0% less time than choosing separately; 15% were
needed. The idea counts as refuted for this workload and these choices, and stage 2 is not built.

## What is already known

| System | Layout and code together | While queries run | Costs and budget |
|---|---|---|---|
| [H2O](https://15721.courses.cs.cmu.edu/spring2016/papers/h2o.pdf) (2014) | Yes, per query | Yes | Conversion is in the cost model. Compiling is measured but not in the formula. No budget, no rollback |
| [Peloton tiles](https://faculty.cc.gatech.edu/~jarulraj/papers/2016.tile.sigmod.pdf) (2016) | No, layout only | Yes | Converts step by step in the background |
| [Castor](https://arxiv.org/pdf/1903.03229) (2019) | Yes | No, ahead of time | Conversion and compile costs not reported |
| [Proteus](https://cs.uwaterloo.ca/~mtabebe/publications/abebeProteus2022TR.pdf) (2022) | One after the other, no generated code | Yes | Benefit against conversion cost |
| [Excalibur](https://www.vldb.org/pvldb/vol16/p829-boncz.pdf) (2023) | No, code only | Yes | Budget for exploration |
| [Bespoke OLAP](https://www.vldb.org/pvldb/vol19/p3759-wehrstein.pdf) (2026) | Yes, written by a language model | No, hours ahead | Reported separately |

So the idea itself is not new. What may be left is counting compile time in the same sum, a fixed
budget, and taking back bad decisions. The papers were searched for these points, not read in full.

## Choices

Every strategy chooses from the same layouts and kernels. Only the rule for deciding differs.

**Layouts** of the one table:
- row order: as loaded, or sorted by `CounterID`, `EventDate`, `UserID`, `RegionID` or `ClientIP`;
- text: plain, dictionaries by the rule of `encode_text`, or dictionaries for all text columns;
- integers: 64 bits only, or with an extra copy in 8, 16 or 32 bits of each column whose range fits.

The extra copy is needed because the existing backends read only 64-bit integers. They keep their speed
on such a layout, and its cost in time and memory is counted.

**Kernels**: the vectorized backend, the JIT, and two new prototypes for grouping:
- *packed*: all keys in one 64- or 128-bit word;
- *ordered*: no hash table for the leading key. Runs only if the table is sorted by it.

*Packed* also runs on layouts without narrow integers. That helps the separate strategies.
The GPU is left out. It supports the same simple aggregations as the JIT.

## Data and queries

- Every tenth row of the ClickBench data set, in its original order, about 10M rows, with only the
  columns that are needed.
- The 36 of its 43 queries that JSSDB can run: 23 directly, once dates and times are integers, and 13
  rewritten. Q21 to Q24, Q28, Q29 and Q40 need `LIKE`, `STRLEN`, `REGEXP_REPLACE` or `CASE`.
- Rows, columns and queries differ from ClickBench, so **no result here is a ClickBench result.**

## Stage 1: how much is there to gain?

Prototypes live in `crates/jssdb-experiment`; the engine does not change. Every query is timed on every
layout with every kernel that can run it, and so is every conversion. From this the cost of a strategy
is computed for a number of passes over the 36 queries:

> conversion + for each query: compiling + passes × time per run

- **Start**: rows as loaded, dictionaries by the fixed rule, 64-bit integers, vectorized backend.
- **Separate**: the layout is chosen for the kernels in use, then the kernels for that layout, and so on until
  nothing changes. Both possible first steps are tried and only the final conversion is charged. The
  result is the cheapest of these two, of the start, of choosing only the layout and of choosing only the kernels.
- **Joint**: the cheapest pair of a layout and a kernel per query.

**Decision, at 100 passes:**
- **Go on to stage 2** if joint takes at least 15% less time than separate, and still at least 8%
  less when the query that gains most is left out and both are chosen again.
- **Otherwise stop.** The idea then counts as refuted for this workload and these choices. A second try with more
  layouts or kernels would not count as a confirmation.

10 and 1,000 passes are reported too but decide nothing.

**Controls.** Two artificial workloads run through the same program. In one, joint must win by at
least 10%. In the other, it must stay below 2%. If a control fails, the setup is repaired before the main
measurement. The start layout is measured again at the end. If its total differs by more than 2%, the
run does not count.

## Stage 2: does it work while queries run?

Built only after stage 1 says so. The time counted runs from the first query to the last result: planning,
trying, compiling, converting and executing.

| Strategy | Rule |
|---|---|
| F fixed | Vectorized, layout by today's rule |
| L layout | Chooses the layout only |
| C code | Chooses the kernel only |
| S separate | Chooses both in turn, each for the other as it is |
| H like H2O | Pairs, with conversion cost, without compile cost, budget or rollback |
| J joint | Pairs, with all costs, a budget and rollback |

H copies only H2O's rule for deciding, not its column groups. DuckDB is timed for orientation and decides nothing.
Three sequences of 3,600 queries: steady (100 shuffled passes), shifting (four groups of queries, one
after the other) and random, as in [DBA bandits](https://arxiv.org/pdf/2010.09208).

| Outcome | Condition |
|---|---|
| Success | In the geometric mean over the sequences, J takes at least 10% less time than the best of F, L, C and S; the upper end of the 95% interval of that ratio is below 0.95; J is in no sequence more than 5% slower than F |
| Own contribution | Also, over shifting and random, J takes at least 5% less than H, and the 95% interval excludes a tie |
| Failure | Everything else, including an unclear result |

In every case all results must be exact, and J must keep to its budget: 10% of the time F needs for
the sequence, and one extra copy of the table.

## Measuring

- On the i7-13700KF only, 16 threads on the 8 performance cores, with nothing else running.
- Stage 1: one warm-up and 10 runs per pair, median. Conversions three times, median.
- Stage 2: five blocks, each with all strategies in random order on the same sequence. The interval comes from
  paired logarithms of the ratios. The same strategy measured twice may differ by at most 2%. If a trial
  run of F suggests that stage 2 takes more than 12 hours, it uses 3M rows; that is decided before.
- All queries must agree with DuckDB on the same data before anything is timed.

## What it cannot show

One table, one machine, data in memory. No joins, no writes, no concurrent users, and almost no text search.

## Status of stage 1

**Finished with attempt 11.** Both controls passed, and the start layout drifted by +0.1%.

| 100 passes over the 36 queries | Layout | Kernels | Seconds with conversion |
|---|---|---|---|
| Start | as loaded, dictionaries by rule, 64 bits | 36 vectorized | 562.7 |
| Separate | by `UserID`, all text in dictionaries, narrow integers | 7 vectorized, 4 JIT, 15 packed, 10 ordered | 93.7 |
| Joint | the same | the same | 93.7 |

- **Joint saves 0.0%**, also without the query that gains most, and also at 10 and 1,000 passes. Separate choice found the best pair by itself,
  layout first and then in turn.
- **Choosing at all pays off a lot**: a sixth of the time of the start. It just does not take a search over pairs.
- **How firm this is**: with the same choice of kernels for every layout, the second-best layout is the same one without narrow integers (98.6 s), and
  the next needs 106.9 s. If every time is changed at random by about 5%, joint saves at least 15% in 1% of 2,000 draws; by about 10%, in 2%.
  In 5% of the draws it saves about 14% or more, because separate choice can get stuck in a worse layout. So joint choice is
  a safeguard here, not a gain.
- **What was measured** is commit 9a0a863 of the engine with the measuring of this directory and version 2 of mimalloc. Since then the vectorized
  backend has got packed grouping keys and narrow integers of its own, so today's times differ. That was not measured again.

### Where the savings come from

100 passes, always with the best kernel per query, in seconds with conversion. Each row adds to the one before, so the order matters.

| Step | Seconds | Saves |
|---|--:|--:|
| Start: vectorized, dictionaries by rule | 562.7 | |
| JIT where it is faster | 561.0 | 1.7 |
| Packed grouping keys | 277.9 | 283.1 |
| Dictionaries for all text columns | 112.8 | 165.1 |
| Integers in 8 to 32 bits | 107.8 | 5.0 |
| Sorted by `UserID`, with ordered grouping | 93.7 | 14.1 |

- **Packed keys** save most in Q33 (122 s), Q32 (21 s) and Q31 (18 s), which group by two wide identifiers or a small one and an address.
- **Dictionaries for all text** do nothing alone: the vectorized backend takes 572.6 s with them. With packed keys they save most in Q34, Q35 and Q17 to Q19.
  They take 2.7 s to build and shrink the table from 3.8 to 2.7 GB.

**What the engine does by now.** Later changes packed its grouping keys and narrowed its integers. A small check on artificial data (300,000 rows, 4 threads,
cloud) compared its vectorized backend with the prototype again. Most groupings now take 1 to 2 times as long as the prototype, but
Q31 to Q33 still 3 to 5 times. The engine packs keys only if all combinations fit into 2^62, and the prototype uses up to 128 bits. On the machine
of the experiment this was not measured, so what is left there is an estimate:

1. **Packing keys of up to 128 bits**: up to about 160 of the 283 s, the share of Q31 to Q33.
2. **Dictionaries for text with many different values**: up to about 165 s. Today's rule wants 16 rows per value and at most 65,536 values.
   New texts renumber all rows of such a column, so this needs a limit for tables that change often.

The files with all times stay on the machine of the experiment until they are added to `benchmarks/results`.

`crates/jssdb-experiment` holds the
layouts, both kernels, the workloads, the measuring and the rules as code.

```
duckdb hits.duckdb -c ".read prepare.sql"       # data, see benchmarks/experiment
powershell -File benchmarks/experiment/run.ps1 -Exe .. -Data .. -DuckDb ..
jssdb-experiment judge benchmarks/results/joint-choice-hits.tsv
```

`run.ps1` first compares every query on every kernel with DuckDB, then runs the controls, and starts the main
measurement only if both pass. Every result is also compared between kernels and layouts while measuring.

ClickBench is licensed for [non-commercial use only](https://github.com/ClickHouse/ClickBench/blob/main/LICENSE), so
neither its data nor its queries, also rewritten ones, are in this repository. `queries.tsv` holds a name, the text
for JSSDB and the text for DuckDB per line. In the text for JSSDB, dates are day numbers, times are seconds,
`COUNT(DISTINCT)` is a grouping of a grouping, and `OFFSET n` is a limit higher by `n`.

Settled while building, before any measurement that counts:
- The prototypes read the columns of the scan through filters and projections, and support `count` and
  sums over integers without NULLs. The plan above the grouping runs on the vectorized backend.
- They are compiled ahead of time, so only the JIT has a compile time to count.
- A plain text key goes into the word as a hash, and the strings are compared. A dry run on artificial data
  made this necessary: *packed* first needed a dictionary, joint seemed to save 47%, and most of that came from
  how slowly the vectorized backend groups plain text. With this change the same dry run showed 0%. A weak kernel on one layout must not look like a
  gain of choosing together.
- *Ordered* cuts work only between runs, so a very common key keeps one thread busy for long.
- Sorting uses its own parallel code, because `cluster_table` moves boxed values and would have made
  every conversion look too expensive.
- Queries run without the memory limit of the engine, because the prototypes do not count their memory.
- The controls were adjusted on another machine until they separated the strategies.
- The conversion of a text column is measured for the whole table, not per column.

### Attempts on 30 December 2026

All on the machine named above. Every result agreed with DuckDB.

| Attempt | Changed before it | Positive control | Negative control |
|---|---|---|---|
| 1 | | passed, drift -1.5% | does not count, drift -3.3% |
| 2 | An uncounted round first | does not count, drift +8.9% | not run |
| 3 | mimalloc, three uncounted rounds | passed, drift -0.1% | does not count, drift +12.7% |
| 4 | Negative control with 100M rows | | does not count, drift +11.2% |
| 5 | Runs in turn, 3 s pause per layout | **failed**, drift +0.5%, joint saves 0.0% | not run |

- **The allocator of Windows** was the largest source of noise. With it *packed* took about 165 ms for the
  grouping of the positive control and varied by up to 18% between medians of ten runs. With mimalloc it took 35 ms, with 3%. The vectorized backend gained too,
  from about 88 to 67 ms. All kernels use mimalloc now.
- **Short disturbances** of up to half a second hit all ten runs of a pair, because they ran one after the other. Now every
  pair runs once, then all again, ten times. It is still one warm-up and the median of 10 runs.
- **The positive control was built too tightly.** Separate choice should go for sorting by `a` first and stay there. With the vectorized
  backend that layout was ahead by 1 to 4% in attempts 1 to 3, and behind by 5% in attempt 5.

**New positive control, designed after attempt 5 and before the next one.** It groups with `COUNT(*)` only and has four filters
instead of six. In a separate run for its design, sorting by `a` was ahead of sorting by `u` by 20% with the vectorized backend and by
14% with *packed*, the two ways that lead separate choice there. Choosing together should save about 17%. The old control showed -1% and 21%
in the same run. The negative control keeps its queries and has 100M rows. The limits of 10% and 2% stay as they are. ClickBench's queries were not
measured in any of this.

### Attempts on 31 December 2026

Same machine, same engine. Version 2 of mimalloc from here on, because version 3.3.2 crashes or hangs on Windows.

| Attempt | Changed before it | Positive control | Negative control | Main measurement |
|---|---|---|---|---|
| 6 | New positive control, mimalloc 2 | passed, drift +0.1%, joint saves 18.4% | passed, drift +0.2%, joint saves 0.0% | does not count, drift -5.1% |
| 7 | mimalloc keeps freed memory | does not count, drift -8.3% | not run | not run |
| 8 | Runs spread over ten passes, see below | passed, drift -0.1%, joint saves 16.8% | passed, drift -0.1%, joint saves 0.0% | stopped after 94 s, too little memory |
| 9 | mimalloc gives memory back as usual | does not count, drift +3.0% | not run | not run |
| 10 | Warm-up of at least a second, mimalloc gives memory back after seconds | passed, drift +0.5%, joint saves 17.8% | passed, drift -0.0%, joint saves 0.0% | stopped after 3 min, too little memory |
| 11 | One table less in memory | passed, drift +0.2%, joint saves 17.2% | passed, drift +0.3%, joint saves 0.0% | **counts, drift +0.1%, joint saves 0.0%: stop** |

- **The main measurement of attempt 6 showed that joint saves 0.0%** at 10, 100 and 1,000 passes. It decides nothing, but it was
  seen before the changes below were made. They are the same for all kernels and layouts.
- **Returning memory to Windows** makes times longer and less even. In a separate run of six queries, `MIMALLOC_PURGE_DELAY=-1` made
  most groupings about 20% faster and cut their spread. Attempts 7 and 8 used it.
  Attempt 10 used 1000, which gives memory back after seconds.
- **Memory**: attempts 8 and 10 were stopped because less than 3 of the 32 GB were free, although their settings differed. The program
  kept the table before and after sorting; from attempt 11 on it keeps only the sorted one.
- **Some pairs stay on another level** for as long as a layout is in use, while others in the same rounds do not. In attempt 7 one
  grouping took 42 instead of 36 ms in all ten runs and caused nearly all of the drift. The cause is not known.
  Ten runs in a row are then little more than one sample.

**Measuring from attempt 8 on.** Ten passes over all layouts, each starting with another one. In each pass every pair has one uncounted
and one counted run. The median is still that of 10 runs. The start layout is measured again at the end of every pass
instead of once at the very end, and the medians of both must differ by at most 2% as before. This notices a slow change over the
whole measurement less well, but such a change now hits all layouts alike. Conversions still count with the median of three.
From attempt 10 on, the uncounted runs go on for at least one second, because in attempt 9 whole blocks of short queries were 1.5 times slower.
