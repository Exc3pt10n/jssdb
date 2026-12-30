//! A linear cost model per backend, and its calibration from telemetry.

use crate::median;
use crate::telemetry::Record;
use std::collections::BTreeMap;
use std::fmt;

/// A way to execute a plan. Plain data: the optimizer knows no backend itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackendId {
    Vectorized { threads: u16 },
    Jit { threads: u16 },
    Gpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackendKind {
    Vectorized,
    Jit,
    Gpu,
}

impl BackendId {
    pub fn kind(self) -> BackendKind {
        match self {
            BackendId::Vectorized { .. } => BackendKind::Vectorized,
            BackendId::Jit { .. } => BackendKind::Jit,
            BackendId::Gpu => BackendKind::Gpu,
        }
    }
    fn threads(self) -> f64 {
        match self {
            BackendId::Vectorized { threads } | BackendId::Jit { threads } => f64::from(threads.max(1)),
            BackendId::Gpu => 1.0,
        }
    }
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let threads = |s: &str| s.parse().ok().filter(|t| (1..=1024).contains(t));
        match s.split_at_checked(1)? {
            ("v", t) => Some(BackendId::Vectorized { threads: threads(t)? }),
            ("j", t) => Some(BackendId::Jit { threads: threads(t)? }),
            ("g", "") => Some(BackendId::Gpu),
            _ => None,
        }
    }
}

impl fmt::Display for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendId::Vectorized { threads } => write!(f, "v{threads}"),
            BackendId::Jit { threads } => write!(f, "j{threads}"),
            BackendId::Gpu => f.write_str("g"),
        }
    }
}

macro_rules! plan_features {
    ($($(#[$m:meta])* $name:ident),+ $(,)?) => {
        /// Estimated amounts of work in a plan, independent of the backend.
        #[derive(Clone, Copy, Debug, Default, PartialEq)]
        pub struct PlanFeatures { $($(#[$m])* pub $name: f64),+ }
        impl PlanFeatures {
            pub const COUNT: usize = [$(stringify!($name)),+].len();
            pub fn to_array(&self) -> [f64; Self::COUNT] { [$(self.$name),+] }
            pub fn from_array(a: [f64; Self::COUNT]) -> Self {
                let [$($name),+] = a;
                PlanFeatures { $($name),+ }
            }
        }
    };
}

plan_features! {
    /// After zone pruning, over all scans.
    rows_scanned,
    /// Of the columns the plan reads, after zone pruning.
    bytes_scanned,
    /// Result rows per scanned row, at most 1.
    selectivity,
    /// Relational operators in the plan.
    operators,
    /// Input rows times expression nodes, summed over all expressions.
    expression_rows,
    /// Input rows times aggregate functions.
    aggregate_rows,
    /// Input rows of aggregates with keys, each of which needs a lookup.
    grouped_rows,
    groups,
    build_rows,
    probe_rows,
    join_output_rows,
    /// `n log n`, or less below a small limit.
    sort_work,
    output_rows,
    output_bytes,
}

/// Terms of the model. A coefficient is nanoseconds per unit of its term.
const TERMS: usize = 14;
const TERM_NAMES: [&str; TERMS] = [
    "query", "thread", "byte scanned", "row scanned", "expression row", "aggregate row", "grouped row", "group",
    "build row", "probe row", "joined row", "sort step", "output row", "byte transferred",
];

/// Terms that workers share are divided by the thread count. Join builds, group
/// merging, sorting and result assembly are treated as serial.
fn terms(f: &PlanFeatures, b: BackendId) -> [f64; TERMS] {
    let t = b.threads();
    let transferred = if b == BackendId::Gpu { f.bytes_scanned + f.output_bytes } else { 0.0 };
    [
        1.0, t, f.bytes_scanned / t, f.rows_scanned / t, f.expression_rows / t, f.aggregate_rows / t,
        f.grouped_rows / t, f.groups, f.build_rows, f.probe_rows / t, f.join_output_rows / t, f.sort_work, f.output_rows,
        transferred,
    ]
}

/// Highest coefficient calibration may produce: a millisecond per unit, and a
/// second per query.
fn bound(term: usize) -> f64 {
    if term == 0 { 1e9 } else { 1e6 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Coefficients {
    execute: [f64; TERMS],
    /// One-time cost per plan operator, if the plan is not compiled yet.
    compile_per_operator: f64,
    calibrated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CostModel {
    version: u32,
    kinds: BTreeMap<BackendKind, Coefficients>,
}

/// Nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prediction {
    pub execute: f64,
    /// Compilation or similar one-time work; 0 if nothing has to be compiled.
    pub one_time: f64,
}

impl CostModel {
    /// UNCALIBRATED PLACEHOLDERS: guesses that only order backends plausibly. No
    /// value was measured. Use `calibrate` before relying on any prediction.
    pub fn placeholder() -> Self {
        let kind = |execute, compile_per_operator| Coefficients { execute, compile_per_operator, calibrated: false };
        let cpu = [5e3, 2e4, 0.05, 0.5, 0.3, 0.5, 2.0, 50.0, 20.0, 5.0, 5.0, 10.0, 100.0, 0.0];
        let jit = [5e3, 2e4, 0.05, 0.3, 0.1, 0.5, 1.5, 50.0, 20.0, 4.0, 4.0, 10.0, 100.0, 0.0];
        let gpu = [2e5, 0.0, 0.005, 0.02, 0.01, 0.05, 0.1, 5.0, 2.0, 0.5, 0.5, 1.0, 100.0, 0.1];
        let kinds = [
            (BackendKind::Vectorized, kind(cpu, 0.0)),
            (BackendKind::Jit, kind(jit, 1e6)),
            (BackendKind::Gpu, kind(gpu, 5e6)),
        ];
        CostModel { version: 0, kinds: kinds.into() }
    }

    /// 0 for the placeholder; each calibration adds one.
    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn is_calibrated(&self, kind: BackendKind) -> bool {
        self.kinds[&kind].calibrated
    }

    /// Predict the time for one run. `compile` says that compiled code for the plan
    /// is needed and not cached.
    pub fn predict(&self, f: &PlanFeatures, backend: BackendId, compile: bool) -> Prediction {
        let c = &self.kinds[&backend.kind()];
        let one_time = if compile { c.compile_per_operator * f.operators } else { 0.0 };
        Prediction { execute: dot(&terms(f, backend), &c.execute), one_time }
    }

    /// Nanoseconds per unit of every term, by name.
    pub fn coefficients(&self, kind: BackendKind) -> Vec<(&'static str, f64)> {
        TERM_NAMES.into_iter().zip(self.kinds[&kind].execute).collect()
    }
}

fn dot(a: &[f64; TERMS], b: &[f64; TERMS]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The model in use and its predecessors, so that a bad one can be taken back.
#[derive(Clone, Debug)]
pub struct ModelStore {
    versions: Vec<CostModel>,
}

impl Default for ModelStore {
    fn default() -> Self {
        ModelStore { versions: vec![CostModel::placeholder()] }
    }
}

impl ModelStore {
    const KEPT: usize = 16;

    pub fn current(&self) -> &CostModel {
        self.versions.last().expect("never empty")
    }
    pub fn install(&mut self, model: CostModel) {
        if self.versions.len() == Self::KEPT {
            // The placeholder stays as the last resort.
            self.versions.remove(1);
        }
        self.versions.push(model);
    }
    /// Return to the previous model. False if there is none.
    pub fn rollback(&mut self) -> bool {
        self.versions.len() > 1 && self.versions.pop().is_some()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CalibrationConfig {
    /// Records per backend kind.
    pub min_records: usize,
    /// Distinct queries per backend kind. A quarter of them is held out.
    pub min_queries: usize,
    /// Largest accepted ratio between prediction and time on held-out queries:
    /// the median and the 90th percentile.
    pub max_median_error: f64,
    pub max_p90_error: f64,
}

impl Default for CalibrationConfig {
    fn default() -> Self {
        CalibrationConfig { min_records: 40, min_queries: 8, max_median_error: 1.5, max_p90_error: 4.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FitReport {
    pub training_records: usize,
    pub held_out_records: usize,
    pub median_error: f64,
    pub p90_error: f64,
    /// Terms absent from the training data. They keep their previous coefficient,
    /// so predictions for plans that use them are not calibrated.
    pub unobserved: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rejection {
    TooFewRecords { records: usize, queries: usize },
    /// Held-out queries were predicted badly.
    PoorFit { median_error: f64, p90_error: f64 },
    /// The model in use predicts the held-out queries as well, within 1%.
    NoImprovement { median_error: f64, current: f64 },
}

pub type FitOutcome = Result<FitReport, Rejection>;

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationReport {
    /// `None` if no backend kind got an acceptable fit.
    pub model: Option<CostModel>,
    pub fits: BTreeMap<BackendKind, FitOutcome>,
}

/// Fit coefficients to observed execution times by bounded non-negative least
/// squares on relative errors, one backend kind at a time. A kind whose fit is
/// rejected keeps the coefficients of `current`. Deterministic.
pub fn calibrate<'a>(
    current: &CostModel,
    records: impl IntoIterator<Item = &'a Record>,
    config: &CalibrationConfig,
) -> CalibrationReport {
    let mut by_kind: BTreeMap<BackendKind, Vec<&Record>> = BTreeMap::new();
    for r in records {
        by_kind.entry(r.backend.kind()).or_default().push(r);
    }
    let mut model = CostModel { version: current.version + 1, kinds: current.kinds.clone() };
    let mut fits = BTreeMap::new();
    for (kind, records) in by_kind {
        let fit = fit_kind(&current.kinds[&kind], &records, config);
        let outcome = fit.map(|(coefficients, report)| {
            model.kinds.insert(kind, coefficients);
            report
        });
        fits.insert(kind, outcome);
    }
    let accepted = fits.values().any(Result::is_ok);
    CalibrationReport { model: accepted.then_some(model), fits }
}

type Sample = ([f64; TERMS], f64);

fn fit_kind(
    current: &Coefficients,
    records: &[&Record],
    config: &CalibrationConfig,
) -> Result<(Coefficients, FitReport), Rejection> {
    let mut queries: Vec<u64> = records.iter().map(|r| r.fingerprint).collect();
    queries.sort_unstable();
    queries.dedup();
    if records.len() < config.min_records.max(4) || queries.len() < config.min_queries.max(4) {
        return Err(Rejection::TooFewRecords { records: records.len(), queries: queries.len() });
    }
    // Whole queries are held out: repetitions of one query are no independent test.
    let held = |r: &Record| queries.binary_search(&r.fingerprint).is_ok_and(|i| i % 4 == 0);
    let sample = |r: &&Record| (terms(&r.features, r.backend), (r.execute_ns as f64).max(1000.0));
    let (test, train): (Vec<&Record>, Vec<&Record>) = records.iter().partition(|r| held(r));
    let test: Vec<Sample> = test.iter().map(sample).collect();
    let samples: Vec<Sample> = train.iter().map(sample).collect();
    let execute = least_squares(&samples, &current.execute);
    let errors = |c: &[f64; TERMS]| {
        let mut e: Vec<f64> = test.iter().map(|(x, y)| dot(x, c).max(1.0) / y).map(|q| q.max(1.0 / q)).collect();
        e.sort_unstable_by(f64::total_cmp);
        (e[(e.len() - 1) / 2], e[(e.len() - 1) * 9 / 10])
    };
    let ((median_error, p90_error), (old, _)) = (errors(&execute), errors(&current.execute));
    // Negated, so that NaN is rejected too.
    if !(median_error <= config.max_median_error && p90_error <= config.max_p90_error) {
        return Err(Rejection::PoorFit { median_error, p90_error });
    }
    if current.calibrated && old <= median_error * 1.01 {
        return Err(Rejection::NoImprovement { median_error, current: old });
    }
    let unobserved = (0..TERMS).filter(|j| samples.iter().all(|(x, _)| x[*j] == 0.0));
    let compile = train.iter().filter(|r| r.compile_ns > 0);
    let compile = compile.map(|r| r.compile_ns as f64 / r.features.operators.max(1.0)).collect();
    let coefficients = Coefficients {
        execute,
        compile_per_operator: median(compile).unwrap_or(current.compile_per_operator).min(1e10),
        calibrated: true,
    };
    let report = FitReport {
        training_records: samples.len(),
        held_out_records: test.len(),
        median_error,
        p90_error,
        unobserved: unobserved.map(|j| TERM_NAMES[j]).collect(),
    };
    Ok((coefficients, report))
}

/// Predicting a tenth is as wrong as predicting tenfold. A plain relative error
/// punishes the former far less and so favours low predictions; later rounds undo
/// that by weighting with measured over predicted time.
///
/// Coordinate descent on the normal equations, with a tiny pull towards `prior`
/// that decides what the data leave open, such as terms that always move together.
#[allow(clippy::needless_range_loop)] // Matrix code reads better with indices.
fn least_squares(samples: &[Sample], prior: &[f64; TERMS]) -> [f64; TERMS] {
    const PULL: f64 = 1e-9;
    let mut c = *prior;
    let mut weights = vec![1.0; samples.len()];
    // Later rounds discount outliers of the earlier ones.
    for _ in 0..8 {
        let (mut g, mut b) = ([[0.0; TERMS]; TERMS], [0.0; TERMS]);
        for ((x, y), w) in samples.iter().zip(&weights) {
            for i in 0..TERMS {
                b[i] += w * x[i] / y;
                for j in 0..TERMS {
                    g[i][j] += w * (x[i] / y) * (x[j] / y);
                }
            }
        }
        for _ in 0..20_000 {
            let mut moved = 0.0f64;
            for i in 0..TERMS {
                if g[i][i] <= 0.0 {
                    continue;
                }
                let pull = PULL * g[i][i];
                let others: f64 = (0..TERMS).filter(|j| *j != i).map(|j| g[i][j] * c[j]).sum();
                let new = ((b[i] - others + pull * prior[i]) / (g[i][i] + pull)).clamp(0.0, bound(i));
                moved = moved.max((new - c[i]).abs() * g[i][i].sqrt());
                c[i] = new;
            }
            if moved < 1e-10 {
                break;
            }
        }
        let residuals: Vec<f64> = samples.iter().map(|(x, y)| (dot(x, &c) / y - 1.0).abs()).collect();
        // Huber weights: twice the typical error counts in full.
        let limit = 2.0 * median(residuals.clone()).unwrap_or(0.0) + 1e-6;
        let balance = |(x, y): &Sample| (y / dot(x, &c).max(1.0)).clamp(0.01, 100.0);
        weights = residuals.iter().zip(samples).map(|(r, s)| (limit / r).min(1.0) * balance(s)).collect();
    }
    c
}
