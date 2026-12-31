//! Compiled kernels: the only module with `unsafe`. `Kernel::run` is safe to call
//! with any arguments, because it checks everything the machine code relies on.

use crate::codegen::{self, Args, Layout};
use crate::program::{Acc, Program, Repr};
use cranelift_codegen::ir::{AbiParam, types::I64};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module, default_libcall_names};
use jssdb_storage::{Codes, Narrow, Column, ColumnData};
use jssdb_types::{BinnedSum, Error, ExactSum, Result, canonical_f64};
use std::ops::Range;
use std::sync::Mutex;

type Entry = unsafe extern "C" fn(*const u64) -> u64;

pub struct Kernel {
    entry: Entry,
    program: Program,
    layout: Layout,
    /// Owns the code. `None` only while dropping; the mutex makes it `Sync`.
    module: Option<Mutex<JITModule>>,
}

/// The host's instruction set, or why there is no code generator for it.
pub fn host_isa() -> std::result::Result<OwnedTargetIsa, String> {
    // Kernels assume 64-bit pointers, and i128 with its low half first.
    if cfg!(not(all(target_pointer_width = "64", target_endian = "little"))) {
        return Err("host is not 64-bit little-endian".into());
    }
    let mut flags = settings::builder();
    for (name, value) in [
        ("opt_level", "speed"),
        // In release builds too: malformed IR would otherwise become wrong code.
        ("enable_verifier", "true"),
        ("use_colocated_libcalls", "false"),
        // Large frames touch the guard page in order, without a library call.
        ("enable_probestack", "true"),
        ("probestack_strategy", "inline"),
    ] {
        flags.set(name, value).map_err(|e| format!("code generator setting {name}: {e}"))?;
    }
    let isa = cranelift_native::builder().map_err(|e| format!("host is not supported: {e}"))?;
    isa.finish(settings::Flags::new(flags)).map_err(|e| format!("host is not supported: {e}"))
}

/// # Safety
/// `module` must not contain code that is running or will be called again.
unsafe fn free(module: JITModule) {
    // SAFETY: guaranteed by the caller.
    unsafe { module.free_memory() }
}

impl Kernel {
    pub fn compile(isa: &OwnedTargetIsa, program: &Program) -> std::result::Result<Kernel, String> {
        let layout = Layout::new(program);
        let builder = JITBuilder::with_isa(isa.clone(), default_libcall_names());
        let mut module = JITModule::new(builder);
        match Self::emit(&mut module, program, &layout) {
            Ok(code) => {
                // SAFETY: `code` is the finalized function that `emit` built with
                // exactly this signature and the platform's C calling convention.
                let entry = unsafe { std::mem::transmute::<*const u8, Entry>(code) };
                Ok(Kernel { entry, program: program.clone(), layout, module: Some(module.into()) })
            }
            Err(e) => {
                // SAFETY: nobody has a pointer into the module.
                unsafe { free(module) };
                Err(format!("code generation failed: {e}"))
            }
        }
    }

    fn emit(
        module: &mut JITModule,
        program: &Program,
        layout: &Layout,
    ) -> std::result::Result<*const u8, String> {
        let mut ctx = module.make_context();
        ctx.func.signature.params.push(AbiParam::new(I64));
        ctx.func.signature.returns.push(AbiParam::new(I64));
        codegen::build(&mut ctx.func, module.isa(), program, layout);
        let id = module
            .declare_function("kernel", Linkage::Local, &ctx.func.signature)
            .map_err(|e| e.to_string())?;
        module.define_function(id, &mut ctx).map_err(|e| format!("{e:?}"))?;
        // Kernels call only through pointers they are given. Resolving a library
        // symbol could panic, so refuse if the code generator wants one.
        if ctx.compiled_code().is_none_or(|c| !c.buffer.relocs().is_empty()) {
            return Err("unexpected external symbol".into());
        }
        module.finalize_definitions().map_err(|e| e.to_string())?;
        Ok(module.get_finalized_function(id))
    }

    /// Aggregate `rows` into `state`. On an error the state is unspecified.
    pub fn run(
        &self,
        columns: &[&Column],
        params: &[u64],
        key_min: i64,
        state: &mut State,
        rows: Range<usize>,
    ) -> Result<()> {
        let (p, l) = (&self.program, &self.layout);
        assert_eq!(columns.len(), p.columns.len(), "columns of another program");
        assert_eq!(params.len(), p.params, "parameters of another program");
        assert!(p.key.is_some() || state.slots == 1, "groups without a key");
        let (bins, exact) = if p.key.is_some() { (0, l.float_sums) } else { (l.float_sums, 0) };
        assert_eq!(state.words.len(), state.slots * l.words, "state of another program");
        assert_eq!(state.bins.len(), bins, "state of another program");
        assert_eq!(state.exact.len(), state.slots * exact, "state of another program");

        let a = Args::new(p, l);
        let mut args = vec![0u64; a.len];
        args[Args::START] = rows.start as u64;
        args[Args::END] = rows.end as u64;
        args[Args::STATE] = state.words.as_mut_ptr().expose_provenance() as u64;
        args[Args::EXACT] = state.exact.as_mut_ptr().expose_provenance() as u64;
        args[Args::ADD_EXACT] = (add_exact as *const ()).expose_provenance() as u64;
        args[Args::KEY_MIN] = key_min as u64;
        args[Args::SLOTS] = state.slots as u64;
        for (i, (c, (repr, nullable))) in columns.iter().zip(&p.columns).enumerate() {
            fn whole<T>(d: &[T], len: usize) -> u64 {
                assert!(d.len() >= len, "column data is too short");
                d.as_ptr().expose_provenance() as u64
            }
            /// Codes of the width that the kernel was made for.
            fn codes(n: &Narrow, log2: u8, len: usize) -> u64 {
                assert_eq!(n.codes().width(), 1 << log2, "column has another width");
                match n.codes() {
                    Codes::U8(d) => whole(d, len),
                    Codes::U16(d) => whole(d, len),
                    Codes::U32(d) => whole(d, len),
                }
            }
            let words = rows.end.div_ceil(64);
            args[a.columns + 2 * i] = match (repr, c.data()) {
                (Repr::Int64, ColumnData::Int64(d)) => whole(d, rows.end),
                (Repr::Float64, ColumnData::Float64(d)) => whole(d, rows.end),
                (Repr::NarrowInt64 { log2, base }, ColumnData::NarrowInt64(n)) => {
                    assert_eq!(n.base(), *base, "column has another base");
                    codes(n, *log2, rows.end)
                }
                (Repr::NarrowFloat64 { log2, base, power }, ColumnData::NarrowFloat64(d)) => {
                    assert_eq!((d.numbers().base(), d.power().to_bits()), (*base, *power), "column has another scale");
                    codes(d.numbers(), *log2, rows.end)
                }
                (Repr::Bool, ColumnData::Bool(d)) => whole(d, words),
                (Repr::Codes, ColumnData::Dictionary { codes, .. }) => whole(codes, rows.end),
                (Repr::Opaque, ColumnData::Utf8 { .. }) => 0,
                _ => panic!("column has another representation"),
            };
            assert_eq!(c.validity().is_some(), *nullable, "column has another nullability");
            args[a.columns + 2 * i + 1] = c.validity().map_or(0, |v| whole(v, words));
        }
        args[a.params..a.params + params.len()].copy_from_slice(params);
        for (arg, b) in args[a.bins..].iter_mut().zip(&mut state.bins) {
            *arg = b.bins_mut().as_mut_ptr().expose_provenance() as u64;
        }

        // SAFETY: `entry` lives as long as `self.module`. The kernel was generated
        // for `self.program`, and reads and writes only
        // - the argument block, which has the length and layout both sides take
        //   from `Args::new`;
        // - elements below `rows.end` of the columns, and the bitmap words holding
        //   those rows, whose type and length were checked above; an opaque
        //   column's null data pointer is never read;
        // - `l.words` words per slot of `state.words`, and `l.float_sums` elements
        //   per slot of `state.exact`, for slots it checks against `state.slots`;
        // - bins 0 to 2046 of each `BinnedSum`.
        // `state` is borrowed mutably, so nothing else accesses it meanwhile.
        let status = unsafe { (self.entry)(args.as_ptr()) };
        match status {
            codegen::OK => Ok(()),
            codegen::OVERFLOW => Err(Error::Overflow),
            codegen::DIVISION_BY_ZERO => Err(Error::DivisionByZero),
            codegen::KEY_OUT_OF_RANGE => {
                Err(Error::Storage("a group key lies outside its column's statistics".into()))
            }
            s => unreachable!("kernel status {s}"),
        }
    }

    pub fn new_state(&self, slots: usize) -> State {
        let (p, l) = (&self.program, &self.layout);
        let mut group = vec![0u64; l.words];
        for (acc, at) in p.accs.iter().zip(&l.payload) {
            match acc {
                Acc::Min(_) => group[*at] = i64::MAX as u64,
                Acc::Max(_) => group[*at] = i64::MIN as u64,
                _ => {}
            }
        }
        let (bins, exact) = if p.key.is_some() { (0, l.float_sums) } else { (l.float_sums, 0) };
        State {
            slots,
            words: group.repeat(slots),
            bins: (0..bins).map(|_| BinnedSum::default()).collect(),
            exact: vec![ExactSum::new(); slots * exact],
        }
    }

    /// Fold `from` into `into`. The order of merges does not affect results.
    pub fn merge(&self, into: &mut State, from: &mut State) {
        let (p, l) = (&self.program, &self.layout);
        // Only ungrouped sums have bins, so these belong to the only slot.
        for (a, b) in into.bins.iter_mut().zip(&mut from.bins) {
            a.bins_mut().iter_mut().zip(b.bins_mut()).for_each(|(a, b)| *a += *b);
        }
        let groups = into.words.chunks_exact_mut(l.words).zip(from.words.chunks_exact(l.words));
        for (slot, (a, b)) in groups.enumerate().filter(|(_, (_, b))| b[0] > 0) {
            let mut counted = vec![false; l.words];
            for (i, acc) in p.accs.iter().enumerate() {
                let (n, at) = (l.counter[i], l.payload[i]);
                if n > 0 && !std::mem::replace(&mut counted[n], true) {
                    a[n] += b[n];
                }
                match acc {
                    Acc::Count(_) => {}
                    Acc::SumInt(_) => {
                        let sum = wide(a, at) + wide(b, at);
                        (a[at], a[at + 1]) = (sum as u64, (sum >> 64) as u64);
                    }
                    Acc::SumFloat(_) if p.key.is_none() => a[at] |= b[at],
                    Acc::SumFloat(_) => {
                        let e = slot * l.float_sums + l.float[i];
                        into.exact[e].merge(&from.exact[e]);
                    }
                    Acc::Min(_) => a[at] = (a[at] as i64).min(b[at] as i64) as u64,
                    Acc::Max(_) => a[at] = (a[at] as i64).max(b[at] as i64) as u64,
                }
            }
            a[0] += b[0];
        }
    }

    /// Rows that reached the aggregate in this slot.
    pub fn rows(&self, state: &State, slot: usize) -> u64 {
        state.words[slot * self.layout.words]
    }

    /// The value of an accumulator. Call it once for each: it empties float sums.
    pub fn finish(&self, state: &mut State, slot: usize, acc: usize) -> Result<Total> {
        let l = &self.layout;
        let words = &state.words[slot * l.words..][..l.words];
        let (n, at) = (words[l.counter[acc]], l.payload[acc]);
        let kind = self.program.accs[acc];
        Ok(match kind {
            Acc::Count(_) => Total::Int(n as i64),
            _ if n == 0 => Total::Null,
            // Overflow is judged on the final sum, never on a partial one.
            Acc::SumInt(_) => {
                Total::Int(i64::try_from(wide(words, at)).map_err(|_| Error::Overflow)?)
            }
            Acc::SumFloat(_) if self.program.key.is_some() => {
                Total::Float(state.exact[slot * l.float_sums + l.float[acc]].finish())
            }
            Acc::SumFloat(_) => {
                let mut sum = ExactSum::new();
                state.bins[l.float[acc]].drain_into(&mut sum);
                for (flag, x) in [
                    (codegen::SAW_NAN, f64::NAN),
                    (codegen::SAW_POS_INF, f64::INFINITY),
                    (codegen::SAW_NEG_INF, f64::NEG_INFINITY),
                ] {
                    if words[at] & flag != 0 {
                        sum.add(x);
                    }
                }
                Total::Float(sum.finish())
            }
            Acc::Min(_) | Acc::Max(_) => Total::Int(words[at] as i64),
        })
    }
}

/// A finished accumulator. MIN and MAX yield the order key of their value.
#[derive(Clone, Copy)]
pub enum Total {
    Null,
    Int(i64),
    Float(f64),
}

impl Drop for Kernel {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            let module = module.into_inner().unwrap_or_else(|e| e.into_inner());
            // SAFETY: `entry` is private and called only by `run`, which borrows
            // the kernel, so no call is running and none can follow.
            unsafe { free(module) };
        }
    }
}

/// Partial aggregate of one worker.
pub struct State {
    slots: usize,
    words: Vec<u64>,
    /// Ungrouped float sums.
    bins: Vec<BinnedSum>,
    /// Grouped float sums, all sums of one slot together.
    exact: Vec<ExactSum>,
}

fn wide(words: &[u64], at: usize) -> i128 {
    (i128::from(words[at + 1] as i64) << 64) | i128::from(words[at])
}

/// Inverse of `order_key` in the generated code; the result is canonical.
pub fn float_of_key(key: i64) -> f64 {
    let bits = key ^ (((key >> 63) as u64) >> 1) as i64;
    canonical_f64(f64::from_bits(bits as u64))
}

extern "C" fn add_exact(sum: *mut ExactSum, x: f64) {
    // SAFETY: called only by kernels, with a pointer into `State::exact` whose
    // index they have checked; see `Kernel::run`.
    unsafe { &mut *sum }.add(x);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::Inst;
    use jssdb_types::{DataType, Value};

    /// Every kind of accumulator, split so that each state holds what the other
    /// lacks. Which thread gets which rows is up to chance everywhere else.
    #[test]
    fn merging_combines_all_accumulators() {
        let xs = [f64::INFINITY, 1.0, f64::NEG_INFINITY, -2.0];
        let column = |v: &[Option<f64>]| {
            let v = v.iter().map(|v| v.map_or(Value::Null, Value::Float64));
            Column::from_values(DataType::Float64, v).unwrap()
        };
        let program = Program {
            columns: vec![(Repr::Float64, true)],
            insts: vec![Inst::Column(0)],
            nullable: vec![true],
            accs: vec![Acc::Count(None), Acc::Count(Some(0)), Acc::SumFloat(0), Acc::Min(0), Acc::Max(0)],
            ..Program::default()
        };
        let kernel = Kernel::compile(&host_isa().unwrap(), &program).unwrap();
        for (a, b, sum) in [(0, 1, xs[0]), (1, 0, xs[0]), (0, 2, f64::NAN), (3, 2, xs[2]), (1, 3, -1.0)] {
            let c = column(&[Some(xs[a]), None, Some(xs[b])]);
            let (mut one, mut two) = (kernel.new_state(1), kernel.new_state(1));
            kernel.run(&[&c], &[], 0, &mut one, 0..1).unwrap();
            kernel.run(&[&c], &[], 0, &mut two, 1..3).unwrap();
            kernel.merge(&mut one, &mut two);
            let mut total = |acc| match kernel.finish(&mut one, 0, acc).unwrap() {
                Total::Int(x) if acc < 2 => x as f64,
                Total::Int(key) => float_of_key(key),
                Total::Float(x) => x,
                Total::Null => panic!("no value"),
            };
            let got: Vec<_> = (0..5).map(|acc| total(acc).to_bits()).collect();
            let want = [3.0, 2.0, sum, xs[a].min(xs[b]), xs[a].max(xs[b])];
            assert_eq!(got, want.map(f64::to_bits));
        }
    }

    #[cfg(windows)]
    /// `MEMORY_BASIC_INFORMATION` on 64-bit Windows.
    #[repr(C)]
    #[derive(Default)]
    struct Info {
        base: usize,
        allocation: usize,
        allocation_protect: u32,
        partition: u16,
        size: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }

    #[cfg(windows)]
    unsafe extern "system" {
        fn VirtualQuery(address: *const u8, info: *mut Info, len: usize) -> usize;
    }

    #[cfg(windows)]
    fn query(address: *const u8) -> Info {
        let mut info = Info::default();
        // SAFETY: `info` is a writable buffer of the given size; the address is
        // only looked up, never dereferenced.
        assert_ne!(unsafe { VirtualQuery(address, &mut info, size_of::<Info>()) }, 0);
        info
    }

    #[cfg(windows)]
    #[test]
    fn code_is_not_writable_and_is_freed() {
        const EXECUTE_READ: u32 = 0x20;
        const FREE: u32 = 0x1_0000;
        let program = Program {
            params: 1,
            insts: vec![Inst::Param { slot: 0, ty: DataType::Int64, nan: false }],
            nullable: vec![false],
            accs: vec![Acc::SumInt(0)],
            ..Program::default()
        };
        // Another thread may be given the freed address at once, but hardly every time.
        // Memory that is never freed fails all attempts.
        let freed = (0..20).any(|_| {
            let kernel = Kernel::compile(&host_isa().unwrap(), &program).unwrap();
            let mut state = kernel.new_state(1);
            kernel.run(&[], &[7], 0, &mut state, 0..6).unwrap();
            assert!(matches!(kernel.finish(&mut state, 0, 0), Ok(Total::Int(42))));
            let code = kernel.entry as *const u8;
            assert_eq!(query(code).protect, EXECUTE_READ);
            drop(kernel);
            query(code).state == FREE
        });
        assert!(freed, "the code of a dropped kernel stays in memory");
    }
}
