//! Runs a plan on whichever backend is expected to be cheapest: rewrite, estimate,
//! choose, execute, learn. Every backend returns the exact result, so the choice
//! affects time only. See `docs/engine.md`.
#![forbid(unsafe_code)]

mod calibration;
mod learned;

pub use calibration::calibration_run;

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute_with, recursions, share};
use jssdb_gpu::{GpuEngine, GpuOutcome};
use jssdb_jit::{JitEngine, JitOptions, JitOutcome};
use jssdb_jqir::{Node, Plan, ValidatedPlan, build::scan, print, validate};
use jssdb_optimizer::{
    Advisor, AdvisorConfig, BackendId, BackendKind, CalibrationConfig, CalibrationReport, Candidate,
    Choice, Estimate, Learner, LearnerConfig, ModelStore, Outcome, Recommendation, Record,
    ColumnStatistics, Statistics, TableStatistics, TelemetryLog, calibrate, estimate, unpruned_features, repeated, rewrite,
};
use jssdb_storage::{Database, ONE_ROW, Table};
use jssdb_types::{Cancel, Error, Result};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct EngineOptions {
    pub vectorized: VectorOptions,
    /// Worker threads of both CPU backends, for all queries that run at once.
    pub threads: usize,
    pub limits: Limits,
    pub jit: bool,
    pub gpu: bool,
    pub learner: LearnerConfig,
    /// Executions remembered for calibration and layout advice.
    pub telemetry_records: usize,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            vectorized: VectorOptions::default(),
            threads: std::thread::available_parallelism().map_or(1, usize::from),
            limits: Limits::default(),
            jit: true,
            gpu: true,
            learner: LearnerConfig::default(),
            telemetry_records: 4096,
        }
    }
}

/// How a query was executed.
#[derive(Clone, Copy, Debug)]
pub struct Trace {
    pub backend: BackendId,
    pub choice: Choice,
    pub estimated_rows: f64,
    /// Compiling and moving data to the device; repeated runs save it.
    pub one_time: Duration,
    pub execute: Duration,
}

pub struct Engine {
    options: EngineOptions,
    jit: JitEngine,
    gpu: std::result::Result<GpuEngine, String>,
    gpu_failed: AtomicBool,
    /// What measured times depend on besides the query and the backend.
    environment: String,
    stats: RwLock<Statistics>,
    adaptive: Mutex<Adaptive>,
}

struct Adaptive {
    models: ModelStore,
    learner: Learner,
    log: TelemetryLog,
    advisor: Advisor,
    /// Queries that a backend refused, by fingerprint.
    refused: HashSet<(u64, BackendKind)>,
    /// Queries whose code or data a backend probably still holds.
    warm: HashSet<(u64, BackendKind)>,
}

/// Remembered fingerprints; when full, the sets start over.
const MAX_REMEMBERED: usize = 10_000;
/// Moving a byte to the device and preparing it, in nanoseconds: 8 to 23 ms for
/// 80 to 160 MB in benchmarks/results/gpu.txt.
const TRANSFER_NS_PER_BYTE: f64 = 0.13;

enum Attempt {
    Done { result: QueryResult, one_time: Duration, execute: Duration },
    Refused,
}

impl Engine {
    /// Opening the GPU takes about 0.1 s. Without a usable one the engine works
    /// just the same; `gpu_status` tells why.
    pub fn new(options: EngineOptions) -> Engine {
        let gpu = match options.gpu {
            true => GpuEngine::new().map_err(|e| e.to_string()),
            false => Err("switched off".into()),
        };
        Engine {
            options,
            jit: JitEngine::new(),
            environment: learned::environment(&options, gpu.as_ref().ok()),
            gpu,
            gpu_failed: AtomicBool::new(false),
            stats: RwLock::default(),
            adaptive: Mutex::new(Adaptive {
                models: ModelStore::default(),
                learner: Learner::new(options.learner),
                log: TelemetryLog::new(options.telemetry_records),
                advisor: Advisor::new(AdvisorConfig::default()),
                refused: HashSet::new(),
                warm: HashSet::new(),
            }),
        }
    }

    pub fn gpu_status(&self) -> String {
        match &self.gpu {
            Ok(_) if self.gpu_failed.load(Ordering::Relaxed) => "switched off after a device failure".into(),
            Ok(g) => g.info().name.clone(),
            Err(e) => e.clone(),
        }
    }

    fn adaptive(&self) -> MutexGuard<'_, Adaptive> {
        self.adaptive.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Collect statistics. Call it after tables change; until then choices rest on
    /// old numbers, while results stay right.
    pub fn refresh(&self, db: &Database) {
        let mut stats = Statistics::default();
        for (name, table) in db.tables().chain(db.table(ONE_ROW).map(|t| (ONE_ROW, t))) {
            stats.collect(name, table);
        }
        *self.stats.write().unwrap_or_else(PoisonError::into_inner) = stats;
        let mut a = self.adaptive();
        a.refused.clear();
        a.warm.clear();
    }

    /// Fit the cost model to the telemetry gathered so far. The model is replaced
    /// only if it then holds measured costs for every backend with telemetry:
    /// comparing measured with guessed costs would favour one side blindly.
    pub fn calibrate(&self) -> CalibrationReport {
        let mut a = self.adaptive();
        let mut report = calibrate(a.models.current(), a.log.records(), &CalibrationConfig::default());
        report.model = report.model.filter(|m| report.fits.keys().all(|k| m.is_calibrated(*k)));
        if let Some(m) = &report.model {
            a.models.install(m.clone());
        }
        report
    }

    /// Use telemetry from an earlier run, and calibrate with it. `None`, and nothing
    /// changes, if it is from another machine, GPU driver or build of the engine.
    pub fn load_telemetry(&self, bytes: &[u8]) -> Result<Option<CalibrationReport>> {
        let loaded = TelemetryLog::load(bytes, self.options.telemetry_records, &self.environment)?;
        let Some((log, _)) = loaded else { return Ok(None) };
        self.adaptive().log = log;
        Ok(Some(self.calibrate()))
    }
    pub fn save_telemetry(&self) -> String {
        self.adaptive().log.save(&self.environment)
    }

    /// Layout changes that would repay their cost for the queries seen so far.
    pub fn advise(&self) -> Vec<Recommendation> {
        let stats = self.stats.read().unwrap_or_else(PoisonError::into_inner);
        let a = &mut *self.adaptive();
        a.advisor.advise(&a.log, &stats)
    }

    pub fn execute(&self, plan: &ValidatedPlan, db: &Database) -> Result<(QueryResult, Trace)> {
        self.execute_with(plan, db, &Cancel::new())
    }

    /// Like `execute`, but stops with an error soon after `cancel` fires.
    pub fn execute_with(
        &self,
        plan: &ValidatedPlan,
        db: &Database,
        cancel: &Cancel,
    ) -> Result<(QueryResult, Trace)> {
        self.execute_beside(1, plan, db, cancel)
    }

    /// Like `execute_with`, for one of `running` queries that share the threads.
    pub fn execute_beside(
        &self,
        running: usize,
        plan: &ValidatedPlan,
        db: &Database,
        cancel: &Cancel,
    ) -> Result<(QueryResult, Trace)> {
        self.run(running, plan, db, self.options.limits, cancel)
    }

    fn run(&self, running: usize, plan: &ValidatedPlan, db: &Database, limits: Limits, cancel: &Cancel) -> Result<(QueryResult, Trace)> {
        let threads = (self.options.threads / running.max(1)).max(1);
        cancel.check()?;
        if let Some(p) = recursions(plan, db, self.vectorized(threads), limits, cancel)? {
            return self.run(running, &p.plan, &p.db, p.limits, cancel);
        }
        let mut explored = false;
        let streamed = self.load(plan, db, cancel)?;
        let (better, e, on_gpu) = self.prepare(plan, db);
        let parts = repeated(&better, db, &self.stats.read().unwrap_or_else(PoisonError::into_inner));
        if let Some(p) = share(&better, &parts, db, self.vectorized(threads), limits, cancel)? {
            match self.run(running, &p.plan, &p.db, p.limits, cancel) {
                // Without what is kept there is more room.
                Err(Error::ResourceLimit(_)) => {}
                done => return done,
            }
        }
        let split = if streamed { None } else { Split::new(&better, db) };
        // What is fastest with all threads need not be so with a few. So each number of
        // threads that makes a difference learns for itself.
        let lost = usable(self.options.threads, &e).saturating_sub(usable(threads, &e));
        let key = e.fingerprint ^ lost as u64;
        loop {
            let decision = {
                let a = &mut *self.adaptive();
                let mut candidates = self.candidates(a, &e, &on_gpu, split.is_some(), threads);
                candidates.retain(|c| !a.refused.contains(&(e.fingerprint, c.backend.kind())));
                let choice = match explored {
                    false => a.learner.decide(key, &candidates),
                    true => a.learner.decide_again(key, &candidates),
                };
                choice.expect("one backend runs everything")
            };
            let (backend, choice) = (decision.backend(), decision.choice());
            let limit = decision.time_limit();
            let start = Instant::now();
            let limited = limit.map_or_else(|| cancel.clone(), |l| cancel.with_timeout(l));
            let attempt = self.attempt(backend, &better, split.as_ref(), db, (threads, limits), &limited);
            let elapsed = start.elapsed();
            let a = &mut *self.adaptive();
            match attempt {
                Ok(Attempt::Done { result, one_time, execute }) => {
                    a.learner.observe(decision, Outcome::Finished { one_time, execute });
                    let e = if backend == BackendId::Gpu { &on_gpu } else { &e };
                    a.log.push(Record::new(e, backend, result.rows.len() as u64, one_time, execute));
                    remember(&mut a.warm, (e.fingerprint, backend.kind()));
                    let trace = Trace { backend, choice, estimated_rows: e.rows, one_time, execute };
                    return Ok((result, trace));
                }
                Ok(Attempt::Refused) => {
                    a.learner.observe(decision, Outcome::Discarded { elapsed });
                    remember(&mut a.refused, (e.fingerprint, backend.kind()));
                }
                // Both deadlines give the same error. It was the learner's if the
                // caller's token has not fired.
                Err(Error::DeadlineExceeded) if limit.is_some() && cancel.check().is_ok() => {
                    a.learner.observe(decision, Outcome::Aborted { elapsed });
                    explored = true;
                }
                // A wrong estimate may have put the larger join input on the build
                // side. The plan as written must not fail because of that.
                Err(Error::ResourceLimit(_)) if print(better.plan()) != print(plan.plan()) => {
                    a.learner.observe(decision, Outcome::Discarded { elapsed });
                    let result = execute_with(plan, db, self.vectorized(threads), limits, cancel)?;
                    let execute = start.elapsed();
                    let trace = Trace {
                        backend, choice, estimated_rows: e.rows, one_time: Duration::ZERO, execute,
                    };
                    return Ok((result, trace));
                }
                Err(error) => {
                    a.learner.observe(decision, Outcome::Discarded { elapsed });
                    return Err(error);
                }
            }
        }
    }

    /// Run on one given backend, for comparisons. `None` if it does not support the
    /// plan. The run is recorded as telemetry.
    pub fn execute_on(
        &self,
        kind: BackendKind,
        plan: &ValidatedPlan,
        db: &Database,
    ) -> Result<Option<(QueryResult, Trace)>> {
        self.execute_on_with(kind, plan, db, &Cancel::new())
    }

    /// Like `execute_on`, but stops with an error soon after `cancel` fires.
    pub fn execute_on_with(
        &self,
        kind: BackendKind,
        plan: &ValidatedPlan,
        db: &Database,
        cancel: &Cancel,
    ) -> Result<Option<(QueryResult, Trace)>> {
        self.run_on(kind, plan, db, self.options.limits, cancel)
    }

    fn run_on(&self, kind: BackendKind, plan: &ValidatedPlan, db: &Database, limits: Limits, cancel: &Cancel) -> Result<Option<(QueryResult, Trace)>> {
        cancel.check()?;
        if let Some(p) = recursions(plan, db, self.vectorized(self.options.threads), limits, cancel)? {
            return self.run_on(kind, &p.plan, &p.db, p.limits, cancel);
        }
        let streamed = self.load(plan, db, cancel)?;
        let (better, e, on_gpu) = self.prepare(plan, db);
        let split = if streamed { None } else { Split::new(&better, db) };
        let backend = self.id(kind, &e, self.options.threads);
        if kind != BackendKind::Vectorized && split.is_none() {
            return Ok(None);
        }
        Ok(match self.attempt(backend, &better, split.as_ref(), db, (self.options.threads, limits), cancel)? {
            Attempt::Refused => None,
            Attempt::Done { result, one_time, execute } => {
                let rows = result.rows.len() as u64;
                let e = if backend == BackendId::Gpu { on_gpu } else { e };
                self.adaptive().log.push(Record::new(&e, backend, rows, one_time, execute));
                let choice = Choice::Baseline;
                Some((result, Trace { backend, choice, estimated_rows: e.rows, one_time, execute }))
            }
        })
    }

    /// What each backend is predicted to cost for a plan, in nanoseconds.
    /// Recursive parts are computed for that, since their size decides about the rest.
    pub fn predictions(&self, plan: &ValidatedPlan, db: &Database) -> Vec<Candidate> {
        if !plan.plan().recursions.is_empty() {
            let computed = recursions(plan, db, self.vectorized(self.options.threads), self.options.limits, &Cancel::new());
            return computed.ok().flatten().map_or(Vec::new(), |p| self.predictions(&p.plan, &p.db));
        }
        // Whatever is wrong with the data, running the query will tell.
        let streamed = self.load(plan, db, &Cancel::new()).unwrap_or(false);
        let (better, e, on_gpu) = self.prepare(plan, db);
        let split = if streamed { None } else { Split::new(&better, db) };
        self.candidates(&self.adaptive(), &e, &on_gpu, split.is_some(), self.options.threads)
    }

    /// Load what a plan reads, and learn about columns that were not loaded when statistics were collected.
    /// Returns whether there is too little room for all, so that only the vectorized backend can run the plan.
    fn load(&self, plan: &ValidatedPlan, db: &Database, cancel: &Cancel) -> Result<bool> {
        let streamed = !db.load_within(plan.root(), cancel)?.is_empty();
        let is_loaded = |table: &str, c: usize| db.table(table).is_some_and(|t| t.columns().get(c).is_some_and(|c| c.is_loaded()));
        let unknown = |stats: &Statistics| -> Vec<(String, Vec<usize>)> {
            let mut out = Vec::new();
            plan.root().each_scan(&mut |table, columns| {
                let enough = |c: usize, s: &ColumnStatistics| s.known || s.unreadable && !is_loaded(table, c);
                let known = |t: &TableStatistics| columns.iter().all(|c| t.columns.get(*c).is_none_or(|s| enough(*c, s)));
                // Without statistics there is nothing to complete, see `refresh`.
                if stats.table(table).is_some_and(|t| !known(t)) {
                    out.push((table.to_string(), columns.to_vec()));
                }
            });
            out
        };
        let known = self.stats.read().unwrap_or_else(PoisonError::into_inner);
        let missing = unknown(&known);
        if missing.is_empty() {
            return Ok(streamed);
        }
        // Others need not wait while something is read. Two queries may read the same.
        let mut own = known.only(missing.iter().map(|(table, _)| table));
        drop(known);
        for (table, columns) in &missing {
            if let Some(t) = db.table(table) {
                own.collect_for(table, t, columns, cancel)?;
            }
        }
        self.stats.write().unwrap_or_else(PoisonError::into_inner).learn(own);
        Ok(streamed)
    }

    /// The rewritten plan, its estimate, and the same for the GPU, which reads every
    /// row: unlike the CPU backends it does not skip zones that cannot match.
    fn prepare(&self, plan: &ValidatedPlan, db: &Database) -> (ValidatedPlan, Estimate, Estimate) {
        let stats = self.stats.read().unwrap_or_else(PoisonError::into_inner);
        let better = rewrite(plan, db, &stats);
        let e = estimate(&better, &stats);
        let mut on_gpu = e.clone();
        if self.gpu.is_ok() && e.uses.iter().any(|u| u.read_fraction < 1.0) {
            on_gpu.features = unpruned_features(&better, &stats);
        }
        (better, e, on_gpu)
    }

    fn vectorized(&self, threads: usize) -> Backend {
        Backend::Vectorized(self.options.vectorized.with_threads(threads))
    }

    fn id(&self, kind: BackendKind, e: &Estimate, threads: usize) -> BackendId {
        let threads = usable(threads, e) as u16;
        match kind {
            BackendKind::Vectorized => BackendId::Vectorized { threads },
            BackendKind::Jit => BackendId::Jit { threads },
            BackendKind::Gpu => BackendId::Gpu,
        }
    }

    fn candidates(&self, a: &Adaptive, e: &Estimate, on_gpu: &Estimate, compilable: bool, threads: usize) -> Vec<Candidate> {
        let mut out = Vec::new();
        let mut add = |kind| {
            let cold = kind != BackendKind::Vectorized && !a.warm.contains(&(e.fingerprint, kind));
            let e = if kind == BackendKind::Gpu { on_gpu } else { e };
            let mut c = Candidate::new(a.models.current(), &e.features, self.id(kind, e, threads), cold);
            if kind == BackendKind::Gpu && cold {
                c.one_time += e.features.bytes_scanned * TRANSFER_NS_PER_BYTE;
            }
            out.push(c);
        };
        add(BackendKind::Vectorized);
        if compilable && self.options.jit {
            add(BackendKind::Jit);
        }
        if compilable && self.gpu.is_ok() && !self.gpu_failed.load(Ordering::Relaxed) {
            add(BackendKind::Gpu);
        }
        out
    }

    fn attempt(
        &self,
        b: BackendId,
        plan: &ValidatedPlan,
        split: Option<&Split>,
        db: &Database,
        (threads, limits): (usize, Limits),
        cancel: &Cancel,
    ) -> Result<Attempt> {
        let start = Instant::now();
        let (result, one_time) = match (b, split) {
            (BackendId::Vectorized { .. }, _) | (_, None) => {
                (execute_with(plan, db, self.vectorized(threads), limits, cancel)?, Duration::ZERO)
            }
            (BackendId::Jit { .. }, Some(s)) => {
                let o = JitOptions { threads };
                match self.jit.execute_with(&s.aggregate, db, o, cancel)? {
                    JitOutcome::Executed(r, stats) => (self.finish(s, r, threads, limits, cancel)?, stats.compile_time),
                    JitOutcome::Unsupported(_) => return Ok(Attempt::Refused),
                }
            }
            (BackendId::Gpu, Some(s)) => {
                let Ok(gpu) = &self.gpu else { return Ok(Attempt::Refused) };
                match gpu.execute_with(&s.aggregate, db, cancel)? {
                    GpuOutcome::Done { result, timings: t } => {
                        (self.finish(s, result, threads, limits, cancel)?, t.compile + t.prepare + t.transfer)
                    }
                    GpuOutcome::Unsupported(_) => return Ok(Attempt::Refused),
                    GpuOutcome::DeviceFailure(_) => {
                        self.gpu_failed.store(true, Ordering::Relaxed);
                        return Ok(Attempt::Refused);
                    }
                }
            }
        };
        Ok(Attempt::Done { result, one_time, execute: start.elapsed().saturating_sub(one_time) })
    }

    /// Apply the operators above the aggregate to its result, with the same threads as
    /// the vectorized backend would. It starts them only if there are enough groups.
    fn finish(&self, split: &Split, r: QueryResult, threads: usize, limits: Limits, cancel: &Cancel) -> Result<QueryResult> {
        let Some(above) = &split.above else { return Ok(r) };
        let mut db = Database::default();
        db.insert(INNER, Table::from_rows(r.schema.fields, &r.rows)?);
        let plan = validate(above.clone(), &db)?;
        execute_with(&plan, &db, self.vectorized(threads), limits, cancel)
    }
}

/// Workers take pieces of 65,536 rows, so small inputs do not occupy all threads.
fn usable(threads: usize, e: &Estimate) -> usize {
    let pieces = (e.features.rows_scanned / 65_536.0).ceil().max(1.0);
    (threads as f64).min(pieces) as usize
}

fn remember(set: &mut HashSet<(u64, BackendKind)>, entry: (u64, BackendKind)) {
    if set.len() >= MAX_REMEMBERED {
        set.clear();
    }
    set.insert(entry);
}

/// Name of the aggregate's result inside the plan for the operators above it.
const INNER: &str = "aggregate";

/// A plan cut above its topmost aggregate, since the JIT and the GPU stop there.
struct Split {
    aggregate: ValidatedPlan,
    above: Option<Plan>,
}

impl Split {
    /// `None` unless only filters, projections, sorts and limits lie above an
    /// aggregate, and only filters and projections between it and a scan.
    fn new(plan: &ValidatedPlan, db: &Database) -> Option<Split> {
        let mut n = plan.root();
        while let Node::Filter { input, .. } | Node::Project { input, .. } | Node::Sort { input, .. }
        | Node::Limit { input, .. } = n
        {
            n = input;
        }
        let Node::Aggregate { input, .. } = n else { return None };
        let mut below = &**input;
        while let Node::Filter { input, .. } | Node::Project { input, .. } = below {
            below = input;
        }
        if !matches!(below, Node::Scan { .. }) {
            return None;
        }
        if std::ptr::eq(n, plan.root()) {
            return Some(Split { aggregate: plan.clone(), above: None });
        }
        let root = |root: Node| Plan { root, ..plan.plan().clone() };
        let aggregate = validate(root(n.clone()), db).ok()?;
        let fields = &aggregate.output_schema().fields;
        let all: Vec<usize> = (0..fields.len()).collect();
        let above = replace_aggregate(plan.root(), &scan(INNER, &all));
        let tables = vec![(INNER.to_string(), aggregate.output_schema().fingerprint())];
        Some(Split { aggregate, above: Some(Plan { tables, recursions: vec![], root: above }) })
    }
}

fn replace_aggregate(n: &Node, with: &Node) -> Node {
    let inner = |n: &Node| Box::new(replace_aggregate(n, with));
    match n {
        Node::Filter { predicate, input } => Node::Filter { predicate: predicate.clone(), input: inner(input) },
        Node::Project { exprs, input } => Node::Project { exprs: exprs.clone(), input: inner(input) },
        Node::Sort { keys, input } => Node::Sort { keys: keys.clone(), input: inner(input) },
        Node::Limit { count, skip, input } => Node::Limit { count: *count, skip: *skip, input: inner(input) },
        _ => with.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_jqir::{build::*, *};
    use jssdb_types::{DataType, Field, Value};

    /// What the uncalibrated model prefers for these queries, and what is tried instead.
    const USUAL: BackendKind = BackendKind::Jit;
    const TRIED: BackendKind = BackendKind::Vectorized;

    /// An engine that tries the other backend in every run, with a time limit of 50
    /// times `measured`, the time that the usual one seems to take.
    fn exploring(measured: Duration, rows: usize, sums: i32) -> (Engine, Database, ValidatedPlan) {
        let learner = LearnerConfig {
            explore_every: 1, min_samples: 3, explore_factor: 50.0, block_runs: 1 << 40,
            budget: Duration::from_secs(1 << 30), ..Default::default()
        };
        let engine = Engine::new(EngineOptions { gpu: false, threads: 1, learner, ..Default::default() });
        let mut db = Database::default();
        let fields = vec![Field::new("k", DataType::Int64, false), Field::new("x", DataType::Float64, false)];
        let row = |r: usize| vec![Value::Int64(r as i64 % 7), Value::Float64(r as f64 * 0.1)];
        db.insert("t", Table::from_rows(fields, &(0..rows).map(row).collect::<Vec<_>>()).unwrap());
        engine.refresh(&db);
        let sum = |i: i32| {
            agg(&format!("s{i}"), AggFunc::Sum, Some(arith(ArithOp::Mul, col(1), float(f64::from(i) + 0.3))))
        };
        let n = scan("t", &[0, 1]).aggregate(vec![("k", col(0))], (0..sums).map(sum).collect());
        let p = validate(n.into_plan(&db), &db).unwrap();
        let (_, estimate, on_gpu) = engine.prepare(&p, &db);
        let mut a = engine.adaptive();
        // Without a one-time cost the limit depends on `measured` alone.
        a.warm.insert((estimate.fingerprint, BackendKind::Jit));
        let c = engine.candidates(&a, &estimate, &on_gpu, true, 1);
        for _ in 0..3 {
            let d = a.learner.decide(estimate.fingerprint, &c).unwrap();
            assert_eq!((d.backend().kind(), d.choice()), (USUAL, Choice::Baseline));
            a.learner.observe(d, Outcome::Finished { one_time: Duration::ZERO, execute: measured });
        }
        drop(a);
        (engine, db, p)
    }

    #[test]
    fn a_trial_over_its_time_limit_is_stopped_and_counts_against_the_backend() {
        // 50 ns are over before the first zone.
        let (e, db, p) = exploring(Duration::from_nanos(1), 1000, 2);
        let want = execute_with(&p, &db, Backend::Reference, Limits::default(), &Cancel::new()).unwrap();
        let mut spent = vec![Duration::ZERO];
        for _ in 0..10 {
            let (r, trace) = e.execute(&p, &db).unwrap();
            assert!(r.same_as(&want));
            assert_eq!((trace.backend.kind(), trace.choice), (USUAL, Choice::Baseline));
            spent.push(e.adaptive().learner.spent());
        }
        // Three stopped runs are enough to block the backend. Runs that taught nothing
        // would be repeated, and charged, for ever.
        assert!(spent[..4].is_sorted_by(|a, b| a < b), "{spent:?}");
        assert!(spent[3..].iter().all(|s| *s == spent[3]), "{spent:?}");
    }

    #[test]
    fn a_token_of_the_caller_ends_a_trial_with_an_error_and_teaches_nothing() {
        // The learner would allow the trial 50 hours, and it takes about a second.
        let (e, db, p) = exploring(Duration::from_secs(3600), 1 << 20, 60);
        let start = Instant::now();
        assert!(e.execute_on(TRIED, &p, &db).unwrap().is_some());
        let full = start.elapsed();
        let version = e.adaptive().learner.version();
        let records = e.save_telemetry();
        for i in 0..6 {
            let cancel = Cancel::new();
            let (limited, want) = match i % 2 {
                0 => (cancel.with_timeout(full / 10), Error::DeadlineExceeded),
                _ => (cancel.clone(), Error::Cancelled),
            };
            let before = e.adaptive().learner.spent();
            let r = std::thread::scope(|s| {
                s.spawn(|| {
                    if i % 2 == 1 {
                        std::thread::sleep(full / 10);
                        cancel.cancel();
                    }
                });
                e.execute_with(&p, &db, &limited)
            });
            assert_eq!(r.err(), Some(want));
            // Only trials are charged, so this was one, and the backend is not judged
            // after more than the three runs that would do it.
            assert!(e.adaptive().learner.spent() > before, "run {i} was no trial");
        }
        assert_eq!(e.adaptive().learner.version(), version);
        assert_eq!(e.save_telemetry(), records);
        let (_, trace) = e.execute(&p, &db).unwrap();
        assert_eq!((trace.backend.kind(), trace.choice), (TRIED, Choice::Explore));
    }

    #[test]
    fn a_token_that_has_fired_never_reaches_the_learner() {
        let (e, db, p) = exploring(Duration::from_secs(3600), 1000, 2);
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(e.execute_with(&p, &db, &cancel).err(), Some(Error::Cancelled));
        assert_eq!(e.execute_on_with(BackendKind::Jit, &p, &db, &cancel).err(), Some(Error::Cancelled));
        assert_eq!(e.adaptive().learner.spent(), Duration::ZERO);
        assert!(e.execute(&p, &db).is_ok());
    }
}
