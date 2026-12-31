//! Everything that talks to `wgpu`: device selection, the column cache, uploads,
//! dispatch and readback.

use crate::lower::{Caps, GROUP_ROWS, Part, Program};
use crate::{DeviceInfo, GpuOptions, Timings};
use jssdb_storage::{Column, ColumnData};
use jssdb_types::Cancel;
use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use wgpu::{BufferUsages as Usage, Features};

const STAGING_BYTES: u64 = 32 << 20;
const STAGING_BUFFERS: usize = 3;
/// Dispatches queued at once, so that other users of the GPU get their turn.
const MAX_IN_FLIGHT: usize = 4;
const MAX_PIPELINES: usize = 64;
/// Far beyond any healthy chunk. Reaching it counts as a lost device.
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Fault {
    TooLarge(String),
    OutOfMemory(String),
    Failed(String),
    /// Not a fault of the device: the caller stopped the query.
    Stopped(jssdb_types::Error),
}

type Outcome<T> = std::result::Result<T, Fault>;

fn failed<T>(why: impl std::fmt::Display) -> Outcome<T> {
    Err(Fault::Failed(why.to_string()))
}

/// Filled in by callbacks. `wgpu` reports errors there instead of returning them.
#[derive(Default)]
struct Reports {
    first: Mutex<Option<Fault>>,
    lost: AtomicBool,
}

impl Reports {
    fn put(&self, f: Fault) {
        if let Ok(mut first) = self.first.lock() {
            first.get_or_insert(f);
        }
    }
    fn check(&self) -> Outcome<()> {
        if self.lost.load(Ordering::SeqCst) {
            return failed("the device was lost");
        }
        match self.first.lock().map(|mut f| f.take()) {
            Ok(None) => Ok(()),
            Ok(Some(f)) => Err(f),
            Err(_) => failed("the error report is unreadable"),
        }
    }
}

pub struct Device {
    pub info: DeviceInfo,
    pub caps: Caps,
    options: GpuOptions,
    device: wgpu::Device,
    queue: wgpu::Queue,
    reports: Arc<Reports>,
    timestamps: bool,
}

/// One chunk of one column's values or validity.
type ChunkKey = (u64, Part, usize);

struct Resident {
    buffer: wgpu::Buffer,
    bytes: u64,
    last_used: u64,
    column: Weak<u64>,
}

#[derive(Default)]
pub struct State {
    cache: HashMap<ChunkKey, Resident>,
    resident: u64,
    clock: u64,
    pipelines: HashMap<String, wgpu::ComputePipeline>,
    staging: Vec<Staging>,
    next_staging: usize,
    #[cfg(test)]
    pub fail_allocations: usize,
}

struct Staging {
    buffer: wgpu::Buffer,
    /// The submission after which the buffer is mapped again.
    busy: Option<wgpu::SubmissionIndex>,
}

/// `wgpu`'s native futures are ready at once; anything else would be a hang.
fn ready<F: Future>(f: F) -> Option<F::Output> {
    match std::pin::pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}

fn lap(at: &mut Instant) -> Duration {
    let now = Instant::now();
    now - std::mem::replace(at, now)
}

/// All of the atomics, because loading one is not part of the MIN_MAX feature.
const NEEDED: Features = Features::SHADER_INT64
    .union(Features::SHADER_INT64_ATOMIC_MIN_MAX)
    .union(Features::SHADER_INT64_ATOMIC_ALL_OPS);

/// Set to 1, it lets a software renderer stand in where there is no GPU. That is far slower
/// than the CPU backends, but shows whether results are right.
const SOFTWARE: &str = "JSSDB_SOFTWARE_GPU";

/// How good a device is, or why it cannot be used.
fn rate(ty: wgpu::DeviceType, has: Features, software: bool) -> std::result::Result<(u8, &'static str), String> {
    let kind = match ty {
        wgpu::DeviceType::DiscreteGpu => (3, "discrete"),
        wgpu::DeviceType::IntegratedGpu => (2, "integrated"),
        wgpu::DeviceType::VirtualGpu => (1, "virtual"),
        wgpu::DeviceType::Cpu if software => (0, "software"),
        wgpu::DeviceType::Cpu => return Err("is a software renderer".into()),
        wgpu::DeviceType::Other => return Err("is of an unknown kind".into()),
    };
    let missing = NEEDED - has;
    if !missing.is_empty() {
        return Err(format!("lacks {missing:?}"));
    }
    Ok(kind)
}

impl Device {
    pub fn open(mut options: GpuOptions) -> std::result::Result<Device, String> {
        if cfg!(target_endian = "big") {
            return Err("the host is big-endian".into());
        }
        let mut d = wgpu::InstanceDescriptor::new_without_display_handle();
        d.backends = wgpu::Backends::VULKAN;
        d.flags = wgpu::InstanceFlags::empty();
        // Fail an allocation before the system starts paging video memory.
        d.memory_budget_thresholds.for_resource_creation = Some(95);
        let instance = wgpu::Instance::new(d);
        let adapters = ready(instance.enumerate_adapters(wgpu::Backends::VULKAN)).unwrap_or_default();
        let software = std::env::var(SOFTWARE).is_ok_and(|v| v == "1");
        let mut best: Option<(u8, &'static str, wgpu::Adapter)> = None;
        let mut rejected = Vec::new();
        for a in adapters {
            match rate(a.get_info().device_type, a.features(), software) {
                Ok((score, kind)) => {
                    if best.as_ref().is_none_or(|b| score > b.0) {
                        best = Some((score, kind, a));
                    }
                }
                Err(why) => rejected.push(format!("{} {why}", a.get_info().name)),
            }
        }
        let Some((_, kind, adapter)) = best else {
            return Err(if rejected.is_empty() { "no Vulkan device".into() } else { rejected.join("; ") });
        };
        if kind != "discrete" {
            options.chunk_rows = options.chunk_rows.min(1 << 22);
        }
        let has = adapter.limits();
        let limits = wgpu::Limits {
            max_storage_buffers_per_shader_stage: has.max_storage_buffers_per_shader_stage.min(64),
            max_compute_workgroup_storage_size: has.max_compute_workgroup_storage_size.min(1 << 16),
            ..Default::default()
        };
        let caps = Caps {
            storage_buffers: limits.max_storage_buffers_per_shader_stage as usize,
            workgroup_bytes: limits.max_compute_workgroup_storage_size as usize,
        };
        let clock = Features::TIMESTAMP_QUERY | Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        let timestamps = adapter.features().contains(clock);
        let request = adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("jssdb"),
            required_features: if timestamps { NEEDED | clock } else { NEEDED },
            required_limits: limits,
            ..Default::default()
        });
        let (device, queue) = match ready(request) {
            Some(Ok(d)) => d,
            Some(Err(e)) => return Err(format!("cannot open the device: {e}")),
            None => return Err("cannot open the device".into()),
        };
        let reports = Arc::new(Reports::default());
        let r = reports.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            r.put(match e {
                wgpu::Error::OutOfMemory { .. } => Fault::OutOfMemory("out of device memory".into()),
                e => Fault::Failed(e.to_string()),
            });
        }));
        let r = reports.clone();
        device.set_device_lost_callback(move |_, _| r.lost.store(true, Ordering::SeqCst));
        let i = adapter.get_info();
        let info = DeviceInfo { name: i.name, driver: format!("{} {}", i.driver, i.driver_info), kind };
        Ok(Device { info, caps, options, device, queue, reports, timestamps })
    }

    #[cfg(test)]
    pub fn destroy(&self) {
        self.device.destroy();
    }

    /// The program's totals: counters, then maxima.
    pub fn run(&self, state: &mut State, p: &Program, t: &mut Timings, cancel: &Cancel) -> Outcome<Vec<u64>> {
        // Leftovers of an earlier query must not fail this one.
        let _ = self.reports.check();
        let mut outcome = self.attempt(state, p, t, cancel);
        if matches!(outcome, Err(Fault::OutOfMemory(_))) {
            // Other programs may hold what we counted on. Give everything back, retry once.
            state.reset();
            self.wait(None)?;
            outcome = self.attempt(state, p, t, cancel);
        }
        if matches!(outcome, Err(Fault::OutOfMemory(_) | Fault::Failed(_))) {
            // Buffers of a failed query may lack their contents.
            state.reset();
        }
        outcome
    }

    fn wait(&self, submission: Option<wgpu::SubmissionIndex>) -> Outcome<()> {
        let poll = wgpu::PollType::Wait { submission_index: submission, timeout: Some(TIMEOUT) };
        if let Err(e) = self.device.poll(poll) {
            self.reports.lost.store(true, Ordering::SeqCst);
            return failed(format!("waiting for the device: {e}"));
        }
        self.reports.check()
    }

    fn submit(&self, e: wgpu::CommandEncoder) -> Outcome<wgpu::SubmissionIndex> {
        let submission = self.queue.submit([e.finish()]);
        self.reports.check()?;
        submission.ok_or_else(|| Fault::Failed("the device rejected a submission".into()))
    }

    fn buffer(&self, state: &mut State, size: u64, usage: Usage, mapped: bool) -> Outcome<wgpu::Buffer> {
        #[cfg(test)]
        if state.fail_allocations > 0 {
            state.fail_allocations -= 1;
            return Err(Fault::OutOfMemory("out of device memory".into()));
        }
        let _ = state;
        let b = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            // AMD's driver asks for only 4-byte alignment, but 64-bit atomics that are
            // not 8-byte aligned silently hit the wrong address. Allocations lie next
            // to each other, so even sizes keep all of them aligned.
            size: size.next_multiple_of(16),
            usage,
            mapped_at_creation: mapped,
        });
        self.reports.check()?;
        Ok(b)
    }

    fn pipeline(&self, state: &mut State, source: &str) -> Outcome<wgpu::ComputePipeline> {
        if let Some(p) = state.pipelines.get(source) {
            return Ok(p.clone());
        }
        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        if let Err(f) = self.reports.check() {
            let info = ready(module.get_compilation_info()).map(|i| i.messages);
            return failed(format!("generated shader rejected: {f:?} {info:?}"));
        }
        let p = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        self.reports.check()?;
        if state.pipelines.len() >= MAX_PIPELINES {
            state.pipelines.clear();
        }
        state.pipelines.insert(source.into(), p.clone());
        Ok(p)
    }

    /// Stopping between chunks leaves the cache intact: it holds only complete ones.
    fn attempt(&self, state: &mut State, p: &Program, t: &mut Timings, cancel: &Cancel) -> Outcome<Vec<u64>> {
        self.reports.check()?;
        // This query may have waited for others.
        cancel.check().map_err(Fault::Stopped)?;
        let mut at = Instant::now();
        let pipeline = self.pipeline(state, &p.source)?;
        t.compile += lap(&mut at);

        let chunk_rows = self.options.chunk_rows;
        let largest: u64 = p.inputs.iter().map(|i| chunk_of(*i, 0, chunk_rows).len() as u64).sum();
        if largest > self.options.memory_budget {
            let budget = self.options.memory_budget;
            return Err(Fault::TooLarge(format!("{largest} bytes per chunk exceed the budget of {budget}")));
        }
        state.drop_dead();

        let total_bytes = (p.counters + p.maxima) as u64 * 8;
        // Fresh buffers are zeroed, which is where all accumulators start.
        let totals = self.buffer(state, total_bytes, Usage::STORAGE | Usage::COPY_SRC, false)?;
        let chunks = p.rows.div_ceil(chunk_rows);
        // One pair per dispatch and one for the copy back.
        let stamps = 2 * (chunks + 1);
        let clock = (self.timestamps && stamps <= wgpu::QUERY_SET_MAX_QUERIES as usize).then(|| {
            self.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: None,
                ty: wgpu::QueryType::Timestamp,
                count: stamps as u32,
            })
        });
        let stamp_bytes = if clock.is_some() { stamps as u64 * 8 } else { 0 };
        let readback_bytes = total_bytes + stamp_bytes;
        let readback = self.buffer(state, readback_bytes, Usage::MAP_READ | Usage::COPY_DST, false)?;
        t.prepare += lap(&mut at);

        let mut submissions = Vec::new();
        for c in 0..chunks {
            cancel.check().map_err(Fault::Stopped)?;
            let columns = self.make_resident(state, p, c, t)?;
            at = Instant::now();
            let rows = chunk_rows.min(p.rows - c * chunk_rows);
            let params = self.params(state, rows, &p.literals)?;
            let mut entries = vec![bind(0, &params), bind(1, &totals)];
            entries.extend(columns.iter().enumerate().map(|(i, b)| bind(i as u32 + 2, b)));
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            });
            let mut encoder = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: None,
                    timestamp_writes: clock.as_ref().map(|q| wgpu::ComputePassTimestampWrites {
                        query_set: q,
                        beginning_of_pass_write_index: Some(2 * c as u32),
                        end_of_pass_write_index: Some(2 * c as u32 + 1),
                    }),
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(rows.div_ceil(GROUP_ROWS) as u32, 1, 1);
            }
            submissions.push(self.submit(encoder)?);
            if c >= MAX_IN_FLIGHT {
                self.wait(Some(submissions[c - MAX_IN_FLIGHT].clone()))?;
            }
            t.dispatch += lap(&mut at);
        }

        at = Instant::now();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        if let Some(q) = &clock {
            encoder.write_timestamp(q, stamps as u32 - 2);
        }
        encoder.copy_buffer_to_buffer(&totals, 0, &readback, 0, total_bytes);
        if let Some(q) = &clock {
            encoder.write_timestamp(q, stamps as u32 - 1);
            let resolved = self.buffer(state, stamp_bytes, Usage::QUERY_RESOLVE | Usage::COPY_SRC, false)?;
            encoder.resolve_query_set(q, 0..stamps as u32, &resolved, 0);
            encoder.copy_buffer_to_buffer(&resolved, 0, &readback, total_bytes, stamp_bytes);
        }
        self.submit(encoder)?;
        // Mapping completes with the wait, which saves a second round trip.
        readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.wait(None)?;
        let waited = lap(&mut at);

        let view = match readback.slice(..readback_bytes).get_mapped_range() {
            Ok(v) => v,
            Err(e) => return failed(format!("reading the result: {e}")),
        };
        let mut totals: Vec<u64> = view.as_chunks().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
        drop(view);
        let stamps = totals.split_off(p.counters + p.maxima);
        let mut copying = Duration::ZERO;
        if let Some((copy, kernels)) = stamps.as_chunks::<2>().0.split_last() {
            let period = f64::from(self.queue.get_timestamp_period());
            let time = |ticks: u64| Duration::from_nanos((ticks as f64 * period) as u64);
            copying = time(copy[1].saturating_sub(copy[0])).min(waited);
            t.kernel = Some(time(busy_ticks(kernels)));
        }
        t.dispatch += waited - copying;
        t.readback += copying + lap(&mut at);
        // Cheap proof that every dispatch ran and that 64-bit atomics hit their target.
        if totals[p.counters - 1] != p.rows as u64 {
            return failed("the device did not count every row");
        }
        Ok(totals)
    }

    fn params(&self, state: &mut State, rows: usize, literals: &[i64]) -> Outcome<wgpu::Buffer> {
        let mut words = vec![rows as i64];
        words.extend(literals);
        let bytes: &[u8] = bytemuck::cast_slice(&words);
        let b = self.buffer(state, bytes.len() as u64, Usage::STORAGE, true)?;
        match b.slice(..bytes.len() as u64).get_mapped_range_mut() {
            Ok(mut v) => v.copy_from_slice(bytes),
            Err(e) => return failed(format!("writing parameters: {e}")),
        }
        b.unmap();
        Ok(b)
    }

    /// Buffers for chunk `c` of every input, uploading what is missing.
    fn make_resident(
        &self,
        state: &mut State,
        p: &Program,
        c: usize,
        t: &mut Timings,
    ) -> Outcome<Vec<wgpu::Buffer>> {
        let mut at = Instant::now();
        state.clock += 1;
        let clock = state.clock;
        let key = |(col, part): (&Column, Part)| (**col.identity(), part, c);
        let mut missing = Vec::new();
        for i in &p.inputs {
            match state.cache.get_mut(&key(*i)) {
                Some(r) => r.last_used = clock,
                None => missing.push(*i),
            }
        }
        if !missing.is_empty() {
            let chunk = |i| chunk_of(i, c, self.options.chunk_rows);
            let needed: u64 = missing.iter().map(|i| chunk(*i).len() as u64).sum();
            if state.make_room(needed, self.options.memory_budget) {
                // Memory comes back only when no dispatch uses it any more.
                self.wait(None)?;
            }
            let mut upload = Upload::default();
            for i in missing {
                let bytes = chunk(i);
                let size = bytes.len() as u64;
                let b = self.buffer(state, size, Usage::STORAGE | Usage::COPY_DST, false)?;
                t.prepare += lap(&mut at);
                self.upload(state, &mut upload, &b, &bytes)?;
                t.transfer += lap(&mut at);
                state.resident += size;
                let column = Arc::downgrade(i.0.identity());
                state.cache.insert(key(i), Resident { buffer: b, bytes: size, last_used: clock, column });
                t.uploaded_bytes += size;
            }
            self.flush(state, &mut upload)?;
            // Waiting keeps transfer and dispatch apart in the timings.
            self.wait(None)?;
            t.transfer += lap(&mut at);
        }
        let find = |i: &(&Column, Part)| state.cache.get(&key(*i)).map(|r| r.buffer.clone());
        match p.inputs.iter().map(find).collect() {
            Some(buffers) => Ok(buffers),
            None => failed("a column chunk vanished from the cache"),
        }
    }

    /// Copy through staging buffers; full ones are sent while the next is filled.
    fn upload(
        &self,
        state: &mut State,
        u: &mut Upload,
        to: &wgpu::Buffer,
        mut bytes: &[u8],
    ) -> Outcome<()> {
        let mut offset = 0;
        while !bytes.is_empty() {
            if u.used == STAGING_BYTES {
                self.flush(state, u)?;
            }
            if u.encoder.is_none() {
                self.next_staging(state)?;
                u.encoder = Some(self.device.create_command_encoder(&Default::default()));
            }
            let n = (STAGING_BYTES - u.used).min(bytes.len() as u64);
            let (now, later) = bytes.split_at(n as usize);
            let from = &state.staging[state.next_staging].buffer;
            match from.slice(u.used..u.used + n).get_mapped_range_mut() {
                Ok(mut v) => v.copy_from_slice(now),
                Err(e) => return failed(format!("writing to staging memory: {e}")),
            }
            if let Some(e) = &mut u.encoder {
                e.copy_buffer_to_buffer(from, u.used, to, offset, n);
            }
            u.used = (u.used + n).next_multiple_of(wgpu::MAP_ALIGNMENT);
            offset += n;
            bytes = later;
        }
        Ok(())
    }

    /// Make `state.next_staging` point to a mapped buffer.
    fn next_staging(&self, state: &mut State) -> Outcome<()> {
        if state.staging.len() < STAGING_BUFFERS && state.staging.iter().all(|s| s.busy.is_some()) {
            let b = self.buffer(state, STAGING_BYTES, Usage::MAP_WRITE | Usage::COPY_SRC, true)?;
            state.next_staging = state.staging.len();
            state.staging.push(Staging { buffer: b, busy: None });
        } else if let Some(i) = state.staging.iter().position(|s| s.busy.is_none()) {
            state.next_staging = i;
        } else {
            // All are in use, so the oldest is the one after the newest.
            state.next_staging = (state.next_staging + 1) % STAGING_BUFFERS;
            let busy = state.staging[state.next_staging].busy.take();
            self.wait(busy)?;
        }
        Ok(())
    }

    fn flush(&self, state: &mut State, u: &mut Upload) -> Outcome<()> {
        if let Some(e) = u.encoder.take() {
            let s = &mut state.staging[state.next_staging];
            s.buffer.unmap();
            s.busy = Some(self.submit(e)?);
            s.buffer.slice(..).map_async(wgpu::MapMode::Write, |_| {});
        }
        u.used = 0;
        self.reports.check()
    }
}

#[derive(Default)]
struct Upload {
    encoder: Option<wgpu::CommandEncoder>,
    used: u64,
}

fn bind(binding: u32, b: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource: b.as_entire_binding() }
}

/// Bytes of rows `c * rows..(c + 1) * rows`. `rows` is a multiple of 64. Narrow numbers get
/// their plain form, the only one that shaders read.
fn chunk_of((column, part): (&Column, Part), c: usize, rows: usize) -> Cow<'_, [u8]> {
    fn owned<T: bytemuck::NoUninit>(v: Vec<T>) -> Cow<'static, [u8]> {
        bytemuck::cast_slice(&v).to_vec().into()
    }
    fn cut<T: bytemuck::NoUninit>(v: &[T], c: usize, n: usize) -> &[u8] {
        let from = (c * n).min(v.len());
        bytemuck::cast_slice(&v[from..(from + n).min(v.len())])
    }
    let range = || (c * rows).min(column.len())..((c + 1) * rows).min(column.len());
    let bytes = match (part, column.data()) {
        (Part::Validity, _) => cut(column.validity().unwrap_or(&[]), c, rows / 64),
        (_, ColumnData::NarrowInt64(n)) => return owned(n.integers(range())),
        (_, ColumnData::NarrowFloat64(d)) => return owned(d.floats(range())),
        (_, ColumnData::Bool(b)) => cut(b, c, rows / 64),
        (_, ColumnData::Int64(d)) => cut(d, c, rows),
        (_, ColumnData::Float64(d)) => cut(d, c, rows),
        (_, ColumnData::Dictionary { codes, .. }) => cut(codes, c, rows),
        (_, ColumnData::Utf8 { .. }) => &[],
    };
    bytes.into()
}

/// Length of the union of the intervals, which start in ascending order.
fn busy_ticks(intervals: &[[u64; 2]]) -> u64 {
    let (mut total, mut end) = (0, 0);
    for [a, b] in intervals {
        total += b.saturating_sub(*a.max(&end));
        end = end.max(*b);
    }
    total
}

impl State {
    pub fn resident_bytes(&self) -> u64 {
        self.resident
    }

    pub fn evict_all(&mut self) {
        self.cache.clear();
        self.resident = 0;
    }

    fn reset(&mut self) {
        self.evict_all();
        self.staging.clear();
        self.next_staging = 0;
    }

    /// Forget columns that no longer exist, for example of a replaced table.
    fn drop_dead(&mut self) {
        self.cache.retain(|_, r| r.column.strong_count() > 0);
        self.resident = self.cache.values().map(|r| r.bytes).sum();
    }

    /// Evict the least recently used chunks until `needed` more bytes fit the budget.
    /// Chunks used at the current clock stay. Returns whether anything was evicted.
    fn make_room(&mut self, needed: u64, budget: u64) -> bool {
        let mut evicted = false;
        while self.resident + needed > budget {
            let old = self.cache.iter().filter(|(_, r)| r.last_used < self.clock);
            let Some(k) = old.min_by_key(|(_, r)| r.last_used).map(|(k, _)| *k) else { break };
            if let Some(r) = self.cache.remove(&k) {
                self.resident -= r.bytes;
                evicted = true;
            }
        }
        evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_capable_hardware_is_accepted() {
        use wgpu::DeviceType::*;
        let score = |ty| rate(ty, NEEDED, false).map(|r| r.0);
        assert!(score(DiscreteGpu) > score(IntegratedGpu) && score(IntegratedGpu) > score(VirtualGpu));
        assert!(score(Cpu).is_err_and(|e| e.contains("software")));
        let stand_in = rate(Cpu, NEEDED, true).map(|r| r.0);
        assert!(stand_in.is_ok() && score(VirtualGpu) > stand_in);
        assert!(rate(Cpu, Features::SHADER_INT64, true).is_err());
        assert!(score(Other).is_err());
        assert!(rate(DiscreteGpu, Features::SHADER_INT64, false).is_err_and(|e| e.contains("ATOMIC")));
    }

    #[test]
    fn overlapping_intervals_count_once() {
        assert_eq!(busy_ticks(&[]), 0);
        assert_eq!(busy_ticks(&[[10, 20], [15, 30], [16, 18], [40, 41]]), 21);
        assert_eq!(busy_ticks(&[[9, 5]]), 0);
    }
}
