//! Runs a plan on whichever backend is expected to be cheapest: rewrite, estimate,
//! choose, execute, learn. Every backend returns the exact result, so the choice
//! affects time only. See `docs/engine.md`.
#![forbid(unsafe_code)]

mod calibration;

pub use calibration::calibration_run;

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_gpu::{GpuEngine, GpuOutcome};
use jssdb_jit::{JitEngine, JitOptions, JitOutcome};
use jssdb_jqir::{Node, Plan, ValidatedPlan, build::scan, print, validate};
use jssdb_optimizer::{
    Advisor, AdvisorConfig, BackendId, BackendKind, CalibrationConfig, CalibrationReport, Candidate,
    Choice, Estimate, Learner, LearnerConfig, ModelStore, Outcome, Recommendation, Record,
    Statistics, TelemetryLog, calibrate, estimate, unpruned_features, rewrite,
};
use jssdb_storage::{Database, Table};
use jssdb_types::{Error, Result};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct EngineOptions {
    pub vectorized: VectorOptions,
    /// Worker threads of both CPU backends.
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
        for (name, table) in db.tables() {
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

    /// Use telemetry from an earlier run, and calibrate with it.
    pub fn load_telemetry(&self, bytes: &[u8]) -> Result<CalibrationReport> {
        self.adaptive().log = TelemetryLog::load(bytes, self.options.telemetry_records)?.0;
        Ok(self.calibrate())
    }
    pub fn save_telemetry(&self) -> String {
        self.adaptive().log.save()
    }

    /// Layout changes that would repay their cost for the queries seen so far.
    pub fn advise(&self) -> Vec<Recommendation> {
        let stats = self.stats.read().unwrap_or_else(PoisonError::into_inner);
        let a = &mut *self.adaptive();
        a.advisor.advise(&a.log, &stats)
    }

    pub fn execute(&self, plan: &ValidatedPlan, db: &Database) -> Result<(QueryResult, Trace)> {
        let (better, e, on_gpu) = self.prepare(plan, db);
        let split = Split::new(&better, db);
        loop {
            let decision = {
                let a = &mut *self.adaptive();
                let mut candidates = self.candidates(a, &e, &on_gpu, split.is_some());
                candidates.retain(|c| !a.refused.contains(&(e.fingerprint, c.backend.kind())));
                a.learner.decide(e.fingerprint, &candidates).expect("one backend runs everything")
            };
            let (backend, choice) = (decision.backend(), decision.choice());
            let start = Instant::now();
            let attempt = self.attempt(backend, &better, split.as_ref(), db);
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
                // A wrong estimate may have put the larger join input on the build
                // side. The plan as written must not fail because of that.
                Err(Error::ResourceLimit(_)) if print(better.plan()) != print(plan.plan()) => {
                    a.learner.observe(decision, Outcome::Discarded { elapsed });
                    let result = execute(plan, db, self.vectorized(), self.options.limits)?;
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
        let (better, e, on_gpu) = self.prepare(plan, db);
        let split = Split::new(&better, db);
        let backend = self.id(kind, &e);
        if kind != BackendKind::Vectorized && split.is_none() {
            return Ok(None);
        }
        Ok(match self.attempt(backend, &better, split.as_ref(), db)? {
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
    pub fn predictions(&self, plan: &ValidatedPlan, db: &Database) -> Vec<Candidate> {
        let (better, e, on_gpu) = self.prepare(plan, db);
        let split = Split::new(&better, db);
        self.candidates(&self.adaptive(), &e, &on_gpu, split.is_some())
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

    fn vectorized(&self) -> Backend {
        Backend::Vectorized(self.options.vectorized.with_threads(self.options.threads))
    }

    /// Workers take pieces of 65,536 rows, so small inputs do not occupy all threads.
    fn id(&self, kind: BackendKind, e: &Estimate) -> BackendId {
        let pieces = (e.features.rows_scanned / 65_536.0).ceil().max(1.0);
        let threads = (self.options.threads as f64).min(pieces) as u16;
        match kind {
            BackendKind::Vectorized => BackendId::Vectorized { threads },
            BackendKind::Jit => BackendId::Jit { threads },
            BackendKind::Gpu => BackendId::Gpu,
        }
    }

    fn candidates(&self, a: &Adaptive, e: &Estimate, on_gpu: &Estimate, compilable: bool) -> Vec<Candidate> {
        let mut out = Vec::new();
        let mut add = |kind| {
            let cold = kind != BackendKind::Vectorized && !a.warm.contains(&(e.fingerprint, kind));
            let e = if kind == BackendKind::Gpu { on_gpu } else { e };
            let mut c = Candidate::new(a.models.current(), &e.features, self.id(kind, e), cold);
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

    fn attempt(&self, b: BackendId, plan: &ValidatedPlan, split: Option<&Split>, db: &Database) -> Result<Attempt> {
        let start = Instant::now();
        let (result, one_time) = match (b, split) {
            (BackendId::Vectorized { .. }, _) | (_, None) => {
                (execute(plan, db, self.vectorized(), self.options.limits)?, Duration::ZERO)
            }
            (BackendId::Jit { .. }, Some(s)) => {
                match self.jit.execute(&s.aggregate, db, JitOptions { threads: self.options.threads })? {
                    JitOutcome::Executed(r, stats) => (self.finish(s, r)?, stats.compile_time),
                    JitOutcome::Unsupported(_) => return Ok(Attempt::Refused),
                }
            }
            (BackendId::Gpu, Some(s)) => {
                let Ok(gpu) = &self.gpu else { return Ok(Attempt::Refused) };
                match gpu.execute(&s.aggregate, db)? {
                    GpuOutcome::Done { result, timings: t } => {
                        (self.finish(s, result)?, t.compile + t.prepare + t.transfer)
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

    /// Apply the operators above the aggregate to its result.
    fn finish(&self, split: &Split, r: QueryResult) -> Result<QueryResult> {
        self.options.limits.check(r.rows.len())?;
        let Some(above) = &split.above else { return Ok(r) };
        let mut db = Database::default();
        db.insert(INNER, Table::from_rows(r.schema.fields, &r.rows)?);
        let plan = validate(above.clone(), &db)?;
        execute(&plan, &db, Backend::Vectorized(self.options.vectorized.with_threads(1)), self.options.limits)
    }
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
        let root = |root: Node| Plan { tables: plan.plan().tables.clone(), root };
        let aggregate = validate(root(n.clone()), db).ok()?;
        let fields = &aggregate.output_schema().fields;
        let all: Vec<usize> = (0..fields.len()).collect();
        let above = replace_aggregate(plan.root(), &scan(INNER, &all));
        let tables = vec![(INNER.to_string(), aggregate.output_schema().fingerprint())];
        Some(Split { aggregate, above: Some(Plan { tables, root: above }) })
    }
}

fn replace_aggregate(n: &Node, with: &Node) -> Node {
    let inner = |n: &Node| Box::new(replace_aggregate(n, with));
    match n {
        Node::Filter { predicate, input } => Node::Filter { predicate: predicate.clone(), input: inner(input) },
        Node::Project { exprs, input } => Node::Project { exprs: exprs.clone(), input: inner(input) },
        Node::Sort { keys, input } => Node::Sort { keys: keys.clone(), input: inner(input) },
        Node::Limit { count, input } => Node::Limit { count: *count, input: inner(input) },
        _ => with.clone(),
    }
}
