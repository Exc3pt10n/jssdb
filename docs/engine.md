# Adaptive engine

`jssdb-engine` joins the parts: it rewrites a plan, estimates it, picks a backend, runs it, and
learns from the time it took. Every backend returns the exact result, so a wrong choice costs
time and never correctness.

```rust
let engine = Engine::new(EngineOptions::default());
engine.refresh(&db);                          // statistics; after table changes
let (result, trace) = engine.execute(&plan, &db)?;
```

1. **Rewrite and estimate** with the statistics of the last `refresh`. Old statistics are safe:
   they can only mislead the choice.
2. **Split.** The JIT and the GPU stop at an aggregate. A plan with filters, projections, sorts
   or limits above its topmost aggregate is cut there; the upper part runs on the vectorized
   backend with the same number of threads.
3. **Choose** with the [learner](optimizer-design.md#learning) among the vectorized backend,
   the JIT and the GPU. First runs carry their one-time cost: compiling, and for the GPU also
   moving the columns. CPU costs count only zones that zone maps leave over. The GPU reads
   all rows and is charged for them.
4. **Run.** A backend that refuses a plan is not asked again for it. A GPU failure switches the
   GPU off for the rest of the process, and the query runs elsewhere. If a rewritten plan
   exceeds the memory limit, the plan as written runs instead.
   A trial of another backend has a time limit, which the learner derives from its budget. A trial
   that reaches it is stopped and counts as slow, and the usual backend answers the query.
5. **Record** time and features for calibration and layout advice.

`execute_with(.., &cancel)` stops with an error soon after the caller's token fires, by hand or at
its deadline. The learner draws no conclusion about speed from such a run. If both deadlines have
passed, the caller's counts.

`execute_on(kind, ..)` forces a backend, `predictions` shows the predicted costs, and `advise`
returns layout changes. The engine never applies advice itself.

## Calibration

`jssdb calibrate FILE` runs 12 query shapes at 4 sizes, 5 times on each backend, and saves the
telemetry. `--backend auto --telemetry FILE` loads it. The model is installed only if every
backend with telemetry gets an acceptable fit, because calibrated and guessed costs cannot be
compared. Otherwise the uncalibrated defaults stay in use.

A calibration made in [another environment](#keeping-what-was-learned) is not used: the CLI says so
and goes on with the default costs. So calibrate again after updating JSSDB. Files of the first
format version do not name their environment and are treated the same way. The number of threads is
not compared. Costs are fitted to the threads used, so calibrate with the same `--threads`. On the
development machine 11 of 16 runs were accepted. The others exceeded the limit of 1.5 for the median
error of the vectorized backend, with 1.50 to 1.61, so a run may have to be repeated.
[Results](performance-results.md) show what the choice gains.

## Keeping what was learned

`--backend auto --learned FILE` loads the file at the start, if there is one, and saves to it after the
query. `serve` saves every minute if something changed, and when it stops, so a killed server loses
at most a minute. Programs call `save_learned` and `load_learned`.

The file holds, per query fingerprint, the chosen backend and the times behind the choice. It contains
the names of the processor and the graphics card, but no query, table name or value.

**Nothing is taken over from another environment.** The second line names it: a hash of the engine's
source, compiler and build settings, the operating system, processor, core count and SIMD extensions,
GPU and driver, and the vectorized backend's options. If anything differs, the engine starts anew
and the file is replaced once something was learned. So every change to the engine's source, even
to a comment, discards what was learned.

In the same environment a saved choice applies at once if its saved times still justify it. From then on the
[guard](optimizer-design.md#learning) treats it like one learned here: a few slow runs end it, and the
baseline is measured again now and then. Not noticed are changes that the environment does not name, such as a
power-saving mode, other than by measuring.

- The time budget for trials is new in every process, also if each runs only one query.
- Such a process compiles every time. The learner sees that and adds it to the price of the JIT.
- If two processes use one file, the last to save wins, and what the other learned is lost.
- A file that does not start like one of these is refused and not overwritten. Damaged lines are skipped.

## Limits

- In the server, queries share the threads, and the learner starts anew for each size of the share.
- A trial can overshoot its time limit by the time to the next check. Compiling and a dispatch on the
  GPU cannot be interrupted.
- Planning takes 0.1 to 0.2 ms, which dominates queries that zone maps answer at once.
- The model does not distinguish integer from float sums, and `sum_float` is slower on the JIT.
  The learner has to find that out by measuring.
- Without calibration, compiling is assumed to cost 1 ms per operator. Measured compile times are
  0.07 to 0.4 ms for a whole plan, so the JIT is then tried later than it should be.
