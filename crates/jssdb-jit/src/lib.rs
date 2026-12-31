//! Native code generation for `scan -> filters / projections -> aggregate`.
//!
//! The whole pipeline becomes one machine-code loop over the raw column arrays.
//! Plans, representations or hosts outside the supported shape are reported as
//! `JitOutcome::Unsupported`, and the caller falls back to another backend.
//! See docs/jit.md.
#![deny(unsafe_op_in_unsafe_fn)]

mod codegen;
mod kernel;
mod program;

use cranelift_codegen::isa::OwnedTargetIsa;
use jssdb_execution::{QueryResult, spread};
use jssdb_jqir::ValidatedPlan;
use jssdb_storage::{ColumnData, Database, ZONE_ROWS};
use jssdb_types::{Cancel, DataType, Result, Value};
use kernel::{Kernel, State, Total, float_of_key};
use program::{Decode, Lowered, Program};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct JitOptions {
    /// Upper bound on worker threads for one query. Zero counts as one.
    pub threads: usize,
}

impl Default for JitOptions {
    fn default() -> Self {
        JitOptions { threads: std::thread::available_parallelism().map_or(1, usize::from) }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct JitStats {
    /// Whether the kernel was already in the cache.
    pub cache_hit: bool,
    /// Time spent generating code; zero on a cache hit.
    pub compile_time: Duration,
    /// Everything else, from binding the plan to the finished rows.
    pub execution_time: Duration,
}

#[derive(Clone, Debug)]
pub enum JitOutcome {
    Executed(QueryResult, JitStats),
    /// Nothing was executed; the text says why.
    Unsupported(String),
}

/// Compiles plans and keeps the kernels. Meant to be shared between threads.
pub struct JitEngine {
    isa: std::result::Result<OwnedTargetIsa, String>,
    cache: Mutex<Cache>,
    capacity: usize,
}

type Compiled = std::result::Result<Kernel, String>;

/// Kernels by program. A slot is filled outside the lock, by whoever is first.
#[derive(Default)]
struct Cache {
    slots: HashMap<Program, (Arc<OnceLock<Compiled>>, u64)>,
    clock: u64,
}

impl Default for JitEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl JitEngine {
    /// Kernels kept by an engine made with `new`.
    pub const DEFAULT_CAPACITY: usize = 64;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    /// An engine that keeps at most `kernels` kernels, and at least one.
    pub fn with_capacity(kernels: usize) -> Self {
        JitEngine { isa: kernel::host_isa(), cache: Mutex::default(), capacity: kernels.max(1) }
    }

    pub fn cached_kernels(&self) -> usize {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).slots.len()
    }

    /// Run a plan. `Err` is an error of the query itself, such as an overflow, or
    /// a schema that changed since validation.
    pub fn execute(
        &self,
        plan: &ValidatedPlan,
        db: &Database,
        options: JitOptions,
    ) -> Result<JitOutcome> {
        self.execute_with(plan, db, options, &Cancel::new())
    }

    /// Like `execute`, but stops with an error soon after `cancel` fires. It is
    /// checked before every zone, while compiling cannot be interrupted.
    pub fn execute_with(
        &self,
        plan: &ValidatedPlan,
        db: &Database,
        options: JitOptions,
        cancel: &Cancel,
    ) -> Result<JitOutcome> {
        cancel.check()?;
        let start = Instant::now();
        if !plan.plan().recursions.is_empty() {
            return Ok(JitOutcome::Unsupported("recursion".into()));
        }
        plan.check_dependencies(db)?;
        db.load_for(plan.root(), cancel)?;
        let isa = match &self.isa {
            Ok(isa) => isa,
            Err(e) => return Ok(JitOutcome::Unsupported(e.clone())),
        };
        let q = match program::lower(plan, db) {
            Ok(q) => q,
            Err(e) => return Ok(JitOutcome::Unsupported(e)),
        };
        let slot = self.slot(&q.program);
        let mut compile_time = None;
        let compiled = slot.get_or_init(|| {
            let start = Instant::now();
            let kernel = Kernel::compile(isa, &q.program);
            compile_time = Some(start.elapsed());
            kernel
        });
        let kernel = match compiled {
            Ok(k) => k,
            Err(e) => return Ok(JitOutcome::Unsupported(e.clone())),
        };
        let state = run(kernel, &q, options.threads, cancel)?;
        let rows = rows(kernel, &q, state)?;
        let result = QueryResult { schema: plan.output_schema().clone(), rows, ordered: false };
        let cache_hit = compile_time.is_none();
        let compile_time = compile_time.unwrap_or_default();
        let execution_time = start.elapsed().saturating_sub(compile_time);
        Ok(JitOutcome::Executed(result, JitStats { cache_hit, compile_time, execution_time }))
    }

    /// The cache slot of a program, made if necessary. An evicted kernel lives on
    /// until the last query using it ends, and its code is freed then.
    fn slot(&self, program: &Program) -> Arc<OnceLock<Compiled>> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.clock += 1;
        let now = cache.clock;
        if let Some((slot, used)) = cache.slots.get_mut(program) {
            *used = now;
            return slot.clone();
        }
        if cache.slots.len() >= self.capacity {
            let oldest = cache.slots.iter().min_by_key(|(_, (_, used))| *used);
            if let Some(key) = oldest.map(|(k, _)| k.clone()) {
                cache.slots.remove(&key);
            }
        }
        let slot = Arc::new(OnceLock::new());
        cache.slots.insert(program.clone(), (slot.clone(), now));
        slot
    }
}

/// Aggregate the table, one zone at a time, on up to `threads` threads. All
/// accumulators are order-independent, so neither the number of threads nor the
/// assignment of zones to them can change the result.
fn run(kernel: &Kernel, q: &Lowered, threads: usize, cancel: &Cancel) -> Result<State> {
    let zones: Vec<usize> = (0..q.zones()).filter(|z| q.zone_may_match(*z)).collect();
    let (rows, slots) = (q.table.rows(), q.key.as_ref().map_or(1, |k| k.slots));
    let key_min = q.key.as_ref().map_or(0, |k| k.min);
    let cursor = AtomicUsize::new(0);
    let work = || {
        let mut state = kernel.new_state(slots);
        while let Some(z) = zones.get(cursor.fetch_add(1, Ordering::Relaxed)) {
            let start = z * ZONE_ROWS;
            let range = start..(start + ZONE_ROWS).min(rows);
            let zone = || kernel.run(&q.columns, &q.params, key_min, &mut state, range);
            if let Err(e) = cancel.check().and_then(|()| zone()) {
                // The query has failed; leave nothing for the other workers.
                cursor.store(zones.len(), Ordering::Relaxed);
                return Err(e);
            }
        }
        Ok(state)
    };
    let more = || cursor.load(Ordering::Relaxed) < zones.len();
    let mut parts = spread(threads.min(zones.len()), &more, &work).into_iter();
    let mut total = parts.next().expect("this thread took part")?;
    for part in parts {
        kernel.merge(&mut total, &mut part?);
    }
    Ok(total)
}

fn rows(kernel: &Kernel, q: &Lowered, mut state: State) -> Result<Vec<Vec<Value>>> {
    let mut rows = Vec::new();
    for slot in 0..q.key.as_ref().map_or(1, |k| k.slots) {
        let mut row = Vec::new();
        if let Some(k) = &q.key {
            if kernel.rows(&state, slot) == 0 {
                continue;
            }
            row.push(match k.column.data() {
                _ if slot == k.slots - 1 => Value::Null,
                ColumnData::Dictionary { dictionary, .. } => {
                    Value::Utf8(dictionary.get(slot as u32).into())
                }
                _ => Value::Int64(k.min + slot as i64),
            });
        }
        // Finishing consumes an accumulator, which several outputs may share.
        let accs = 0..q.program.accs.len();
        let totals = accs.map(|a| kernel.finish(&mut state, slot, a)).collect::<Result<Vec<_>>>()?;
        for (acc, decode) in &q.outputs {
            row.push(match (totals[*acc], decode) {
                (Total::Null, _) => Value::Null,
                (Total::Int(0), Decode::Literal(_)) => Value::Null,
                (Total::Int(_), Decode::Literal(s)) => Value::Utf8(s.to_string()),
                (Total::Float(x), _) => Value::Float64(x),
                (Total::Int(x), Decode::Plain(DataType::Float64)) => Value::Float64(float_of_key(x)),
                (Total::Int(x), Decode::Plain(DataType::Bool)) => Value::Bool(x != 0),
                (Total::Int(x), Decode::Plain(_)) => Value::Int64(x),
                (Total::Int(x), Decode::Text(c)) => match c.data() {
                    ColumnData::Dictionary { dictionary, .. } => {
                        Value::Utf8(dictionary.get(x as u32).into())
                    }
                    _ => unreachable!("lowering checked the representation"),
                },
            });
        }
        rows.push(row);
    }
    Ok(rows)
}
