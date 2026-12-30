//! Keeping what the learner found out for the next process.

use crate::{Engine, EngineOptions};
use jssdb_gpu::GpuEngine;
use jssdb_hardware::detect_cpu;
use jssdb_optimizer::Loaded;
use jssdb_types::Result;

/// The hardware, the build and the options that times depend on. Not the number of
/// threads, which is part of each `BackendId`, nor the caches, which on a hybrid CPU
/// depend on the core that asks.
pub(crate) fn environment(o: &EngineOptions, gpu: Option<&GpuEngine>) -> String {
    let h = detect_cpu();
    let cpu = h.cpu_name.as_deref().unwrap_or("unknown");
    let gpu = gpu.map_or("none".into(), |g| format!("{}, driver {}", g.info().name, g.info().driver));
    format!(
        "build {}; {} {}; cpu {cpu}, {} cores, {}; gpu {gpu}; {:?}",
        env!("JSSDB_BUILD_ID"), h.os, h.architecture, h.logical_cores, h.simd_extensions.join(" "),
        o.vectorized.with_threads(1)
    )
}

impl Engine {
    /// The backends chosen so far and the times behind them, as text for `load_learned`.
    /// It contains hashes of queries, but no names or values.
    pub fn save_learned(&self) -> String {
        self.adaptive().learner.save(&self.environment)
    }

    /// Go on with what an earlier process learned, instead of what is known now. Nothing
    /// is taken over from another machine, GPU driver or build of the engine.
    pub fn load_learned(&self, bytes: &[u8]) -> Result<Loaded> {
        self.adaptive().learner.load(bytes, &self.environment)
    }
}
