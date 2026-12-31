//! Optional GPU backend: filters and aggregates over one table, on Vulkan through
//! `wgpu`. Results are exact and equal to the reference interpreter's. Whatever is
//! not supported is reported as such, so that the caller can use another backend.
#![forbid(unsafe_code)]

mod device;
mod lower;

use device::{Device, Fault, State};
use jssdb_execution::QueryResult;
use jssdb_jqir::ValidatedPlan;
use jssdb_storage::Database;
use jssdb_types::{Cancel, Result};
use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Why there is no usable GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unavailable(pub String);

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unavailable ({})", self.0)
    }
}
impl std::error::Error for Unavailable {}

#[derive(Clone, Copy, Debug)]
pub struct GpuOptions {
    /// Upper bound on column data kept in device memory.
    pub memory_budget: u64,
    /// Rows per buffer and per dispatch. Rounded to a multiple of 65,536 between
    /// that and 2^24. Smaller chunks keep the GPU responsive if it is slow.
    pub chunk_rows: usize,
}

impl Default for GpuOptions {
    fn default() -> Self {
        GpuOptions { memory_budget: 4 << 30, chunk_rows: MAX_CHUNK_ROWS }
    }
}

/// An i64 column chunk then fills the 128 MiB every WebGPU-class device can bind.
const MAX_CHUNK_ROWS: usize = 1 << 24;

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub name: String,
    pub driver: String,
    /// `discrete`, `integrated` or `virtual`. Software devices are never used.
    pub kind: &'static str,
}

/// Where the time went. All fields but `kernel` and `uploaded_bytes` are disjoint
/// pieces of `total`, the wall time of the whole call.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    /// Checking the plan and generating the shader text.
    pub lower: Duration,
    /// Waiting for other queries: the engine runs one at a time.
    pub queue: Duration,
    /// Compiling the shader; next to nothing if the plan's shape was seen before.
    pub compile: Duration,
    /// Allocating buffers, and evicting others to make room.
    pub prepare: Duration,
    /// Moving column data from host memory to device memory, staging included.
    pub transfer: Duration,
    /// From the first dispatch until the results are complete.
    pub dispatch: Duration,
    /// How long the shader ran, by the device's own clock. This is not a query time.
    /// It lies within `dispatch`, or within `prepare` and `transfer` if later chunks
    /// still had to be uploaded meanwhile. `None` if the device has no timestamps.
    pub kernel: Option<Duration>,
    /// Bringing the result back and decoding it.
    pub readback: Duration,
    pub total: Duration,
    pub uploaded_bytes: u64,
}

#[derive(Clone, Debug)]
pub enum GpuOutcome {
    Done { result: QueryResult, timings: Timings },
    /// This plan cannot run here. Use another backend.
    Unsupported(String),
    /// The device failed, for example out of memory or lost. The query has no
    /// result; use another backend. After a loss every later query ends here too,
    /// until a new engine is created.
    DeviceFailure(String),
}

pub struct GpuEngine {
    device: Device,
    state: Mutex<State>,
}

impl GpuEngine {
    pub fn new() -> std::result::Result<GpuEngine, Unavailable> {
        Self::with_options(GpuOptions::default())
    }

    pub fn with_options(o: GpuOptions) -> std::result::Result<GpuEngine, Unavailable> {
        let chunk_rows = o.chunk_rows.clamp(1, MAX_CHUNK_ROWS).next_multiple_of(lower::GROUP_ROWS);
        let device = Device::open(GpuOptions { chunk_rows, ..o }).map_err(Unavailable)?;
        Ok(GpuEngine { device, state: Mutex::default() })
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.device.info
    }

    /// Bytes of column data in device memory now.
    pub fn resident_bytes(&self) -> u64 {
        self.state.lock().map_or(0, |s| s.resident_bytes())
    }

    /// Drop all column data from device memory. Compiled shaders stay.
    pub fn evict_all(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.evict_all();
        }
    }

    /// Run a plan. `Err` is the query's own error, as every backend reports it.
    pub fn execute(&self, plan: &ValidatedPlan, db: &Database) -> Result<GpuOutcome> {
        self.execute_with(plan, db, &Cancel::new())
    }

    /// Like `execute`, but stops with an error soon after `cancel` fires. It is
    /// checked between chunks; what the device was given already runs to its end.
    pub fn execute_with(&self, plan: &ValidatedPlan, db: &Database, cancel: &Cancel) -> Result<GpuOutcome> {
        cancel.check()?;
        let start = Instant::now();
        if !plan.plan().recursions.is_empty() {
            return Ok(GpuOutcome::Unsupported("recursion".into()));
        }
        plan.check_dependencies(db)?;
        db.load_for(plan.root(), cancel)?;
        let program = match lower::lower(plan, db, &self.device.caps) {
            Ok(p) => p,
            Err(why) => return Ok(GpuOutcome::Unsupported(why)),
        };
        let mut t = Timings { lower: start.elapsed(), ..Timings::default() };
        let waiting = Instant::now();
        let Ok(mut state) = self.state.lock() else {
            return Ok(GpuOutcome::DeviceFailure("an earlier query panicked".into()));
        };
        t.queue = waiting.elapsed();
        let totals = match self.device.run(&mut state, &program, &mut t, cancel) {
            Ok(totals) => totals,
            Err(Fault::Stopped(e)) => return Err(e),
            Err(Fault::TooLarge(why)) => return Ok(GpuOutcome::Unsupported(why)),
            Err(Fault::OutOfMemory(why) | Fault::Failed(why)) => {
                return Ok(GpuOutcome::DeviceFailure(why));
            }
        };
        drop(state);
        let decoding = Instant::now();
        let result = program.finish(plan, &totals)?;
        t.readback += decoding.elapsed();
        t.total = start.elapsed();
        Ok(GpuOutcome::Done { result, timings: t })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_jqir::{build::*, *};
    use jssdb_storage::Table;
    use jssdb_types::{DataType, Field, Value};

    fn setup() -> Option<(GpuEngine, Database, ValidatedPlan)> {
        let engine = match GpuEngine::new() {
            Ok(e) => e,
            Err(e) => {
                println!("SKIPPED: GPU {e}");
                return None;
            }
        };
        let rows: Vec<_> = (0..1000).map(|i| vec![Value::Int64(i)]).collect();
        let mut db = Database::default();
        let fields = vec![Field::new("a", DataType::Int64, false)];
        db.insert("t", Table::from_rows(fields, &rows).unwrap());
        let aggs = vec![agg("s", AggFunc::Sum, Some(col(0)))];
        let plan = scan("t", &[0]).aggregate(vec![], aggs).into_plan(&db);
        let plan = validate(plan, &db).unwrap();
        Some((engine, db, plan))
    }

    fn sum(o: &GpuOutcome) -> &Value {
        let GpuOutcome::Done { result, .. } = o else { panic!("{o:?}") };
        &result.rows[0][0]
    }

    #[test]
    fn a_lost_device_is_reported_not_fatal() {
        let Some((engine, db, plan)) = setup() else { return };
        assert_eq!(sum(&engine.execute(&plan, &db).unwrap()), &Value::Int64(499_500));
        engine.device.destroy();
        for _ in 0..3 {
            let o = engine.execute(&plan, &db).unwrap();
            assert!(matches!(o, GpuOutcome::DeviceFailure(_)), "{o:?}");
        }
        engine.evict_all();
    }

    #[test]
    fn a_stopped_query_leaves_the_engine_usable() {
        let Some((engine, db, plan)) = setup() else { return };
        let fired = Cancel::new();
        fired.cancel();
        assert_eq!(engine.execute_with(&plan, &db, &fired).err(), Some(jssdb_types::Error::Cancelled));
        // Fired while the query waits for another one, so it is noticed in the device code.
        let cancel = Cancel::new();
        std::thread::scope(|s| {
            let held = engine.state.lock().unwrap();
            let waiting = s.spawn(|| engine.execute_with(&plan, &db, &cancel));
            std::thread::sleep(Duration::from_millis(50));
            cancel.cancel();
            drop(held);
            assert_eq!(waiting.join().unwrap().err(), Some(jssdb_types::Error::Cancelled));
        });
        assert_eq!(engine.resident_bytes(), 0);
        assert_eq!(sum(&engine.execute(&plan, &db).unwrap()), &Value::Int64(499_500));
    }

    #[test]
    fn running_out_of_memory_evicts_and_retries_once() {
        let Some((engine, db, plan)) = setup() else { return };
        engine.state.lock().unwrap().fail_allocations = 1;
        assert_eq!(sum(&engine.execute(&plan, &db).unwrap()), &Value::Int64(499_500));
        engine.evict_all();
        engine.state.lock().unwrap().fail_allocations = 2;
        let o = engine.execute(&plan, &db).unwrap();
        assert!(matches!(&o, GpuOutcome::DeviceFailure(m) if m.contains("memory")), "{o:?}");
        assert_eq!(engine.resident_bytes(), 0);
        assert_eq!(sum(&engine.execute(&plan, &db).unwrap()), &Value::Int64(499_500));
    }
}
