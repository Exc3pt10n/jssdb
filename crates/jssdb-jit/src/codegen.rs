//! Emits one loop over a row range that evaluates a whole `Program` per row.
//!
//! A kernel has the signature `extern "C" fn(*const u64) -> u64`. Its argument
//! block is described by `Args` and its state by `Layout`.

use crate::program::{Acc, Inst, Program, Repr};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, Function, InstBuilder, MemFlagsData, SigRef, Signature, Type, Value,
    types::{F64, I8, I64, I128},
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use jssdb_jqir::{ArithOp, CmpOp};
use jssdb_types::{DataType, ExactSum};

pub const OK: u64 = 0;
pub const OVERFLOW: u64 = 1;
pub const DIVISION_BY_ZERO: u64 = 2;
pub const KEY_OUT_OF_RANGE: u64 = 3;

/// Bits of a float sum's flag word: which non-finite inputs were seen.
pub const SAW_NAN: u64 = 1;
pub const SAW_POS_INF: u64 = 2;
pub const SAW_NEG_INF: u64 = 4;

/// Word offsets in the argument block.
pub struct Args {
    /// Data and validity pointer of each column.
    pub columns: usize,
    pub params: usize,
    /// One pointer to the bins of each ungrouped float sum.
    pub bins: usize,
    pub len: usize,
}

impl Args {
    pub const START: usize = 0;
    pub const END: usize = 1;
    pub const STATE: usize = 2;
    pub const EXACT: usize = 3;
    pub const ADD_EXACT: usize = 4;
    pub const KEY_MIN: usize = 5;
    pub const SLOTS: usize = 6;
    const FIXED: usize = 7;

    pub fn new(p: &Program, l: &Layout) -> Args {
        let columns = Self::FIXED;
        let params = columns + 2 * p.columns.len();
        let bins = params + p.params;
        Args { columns, params, bins, len: bins + if p.key.is_some() { 0 } else { l.float_sums } }
    }
}

/// Word offsets in the state of one group. Without a key there is one group.
#[derive(Clone, Debug)]
pub struct Layout {
    /// Counter of non-NULL inputs of each accumulator. Word 0 counts rows.
    pub counter: Vec<usize>,
    /// Integer sum: two words. Min and max: one word. Ungrouped float sum: a flag
    /// word. Unused for counts and grouped float sums.
    pub payload: Vec<usize>,
    /// Ordinal of each float sum among the float sums.
    pub float: Vec<usize>,
    pub float_sums: usize,
    pub words: usize,
}

impl Layout {
    pub fn new(p: &Program) -> Layout {
        let mut l = Layout { counter: vec![], payload: vec![], float: vec![], float_sums: 0, words: 1 };
        let mut counted: Vec<(u32, usize)> = Vec::new();
        for acc in &p.accs {
            let counter = match acc.arg().filter(|a| p.nullable[*a as usize]) {
                None => 0,
                Some(a) => match counted.iter().find(|(i, _)| *i == a) {
                    Some((_, word)) => *word,
                    None => {
                        counted.push((a, l.words));
                        l.words += 1;
                        l.words - 1
                    }
                },
            };
            l.counter.push(counter);
            l.payload.push(l.words);
            l.float.push(l.float_sums);
            l.words += match acc {
                Acc::Count(_) => 0,
                Acc::SumInt(_) => 2,
                Acc::SumFloat(_) => {
                    l.float_sums += 1;
                    usize::from(p.key.is_none())
                }
                Acc::Min(_) | Acc::Max(_) => 1,
            };
        }
        l
    }
}

/// A filter whose remaining work is at most this many operations is applied by
/// masking instead of a jump, which cannot be mispredicted.
const MAX_MASKED_OPS: usize = 8;

/// Is masking filter `at` better than jumping over the rest of the row? Not if the
/// rest updates float bins in memory or divides: skipping that repays a jump.
fn mask_filter(p: &Program, at: usize) -> bool {
    let rest = &p.insts[at + 1..];
    let work = |i: &&Inst| !matches!(i, Inst::Column(_) | Inst::Param { .. } | Inst::Null(_));
    p.key.is_none()
        && !p.accs.iter().any(|a| matches!(a, Acc::SumFloat(_)))
        && !rest.iter().any(|i| matches!(i, Inst::Arith(ArithOp::Div, ..)))
        && rest.iter().filter(work).count() + p.accs.len() <= MAX_MASKED_OPS
}

/// Memory that Rust has checked to be mapped, large enough and aligned.
const MEM: MemFlagsData = MemFlagsData::trusted();

/// Where the accumulators live: in the state array of a group, or in variables by
/// word, where a two-word sum has only one.
enum Home {
    Vars(Vec<Option<Variable>>),
    Group { base: Value, slot: Value },
}

struct Gen<'a, 'f> {
    b: FunctionBuilder<'f>,
    p: &'a Program,
    l: &'a Layout,
    a: Args,
    args: Value,
    row: Value,
    /// Condition under which the current row passed the filters applied by
    /// masking. `None` means it certainly did.
    live: Option<Value>,
    /// Value and validity of each instruction; no validity means never NULL.
    values: Vec<(Value, Option<Value>)>,
    /// Returns its parameter, a status code.
    fail: Block,
    home: Home,
    add_exact: SigRef,
}

pub fn build(f: &mut Function, isa: &dyn TargetIsa, p: &Program, l: &Layout) {
    let mut ctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(f, &mut ctx);
    let mut sig = Signature::new(isa.default_call_conv());
    sig.params.extend([AbiParam::new(I64), AbiParam::new(F64)]);
    let add_exact = b.import_signature(sig);

    let (entry, body, latch) = (b.create_block(), b.create_block(), b.create_block());
    let (exit, fail) = (b.create_block(), b.create_block());
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    b.seal_block(entry);
    let args = b.block_params(entry)[0];

    let mut g = Gen {
        a: Args::new(p, l),
        b, p, l, args, fail, add_exact,
        row: args,
        live: None,
        values: Vec::with_capacity(p.insts.len()),
        home: Home::Vars(vec![]),
    };
    let start = g.arg(Args::START);
    let end = g.arg(Args::END);
    let state = g.arg(Args::STATE);
    // Loaded once here; whatever turns out unused is removed by the compiler.
    let columns: Vec<_> = (0..p.columns.len())
        .map(|c| (g.arg(g.a.columns + 2 * c), g.arg(g.a.columns + 2 * c + 1)))
        .collect();
    let params: Vec<_> = (0..p.params).map(|i| g.arg(g.a.params + i)).collect();
    if p.key.is_none() {
        g.load_vars(state);
    }
    let row = g.b.declare_var(I64);
    g.b.def_var(row, start);
    let any = g.b.ins().icmp(IntCC::UnsignedLessThan, start, end);
    g.b.ins().brif(any, body, &[], exit, &[]);

    g.b.switch_to_block(body);
    g.row = g.b.use_var(row);
    for (i, inst) in p.insts.iter().enumerate() {
        let v = g.inst(i, *inst, &columns, &params, latch);
        g.values.push(v);
    }
    if let Some(key) = p.key {
        g.locate(key, state);
    }
    g.accumulate();
    g.b.ins().jump(latch, &[]);

    g.b.switch_to_block(latch);
    g.b.seal_block(latch);
    let next = g.b.use_var(row);
    let next = g.add_imm(next, 1);
    g.b.def_var(row, next);
    let more = g.b.ins().icmp(IntCC::UnsignedLessThan, next, end);
    g.b.ins().brif(more, body, &[], exit, &[]);
    g.b.seal_block(body);

    g.b.switch_to_block(exit);
    g.b.seal_block(exit);
    g.store_vars(state);
    let ok = g.b.ins().iconst(I64, OK as i64);
    g.b.ins().return_(&[ok]);

    g.b.switch_to_block(fail);
    let status = g.b.append_block_param(fail, I64);
    g.b.seal_block(fail);
    g.b.set_cold_block(fail);
    g.b.ins().return_(&[status]);
    g.b.finalize(isa.frontend_config());
}

impl Gen<'_, '_> {
    fn arg(&mut self, word: usize) -> Value {
        self.b.ins().load(I64, MEM, self.args, 8 * word as i32)
    }

    fn int(&mut self, v: i64) -> Value {
        self.b.ins().iconst(I64, v)
    }

    fn add_imm(&mut self, v: Value, by: i64) -> Value {
        let by = self.int(by);
        self.b.ins().iadd(v, by)
    }

    fn mul_imm(&mut self, v: Value, by: i64) -> Value {
        let by = self.int(by);
        self.b.ins().imul(v, by)
    }

    fn and_imm(&mut self, v: Value, by: i64) -> Value {
        let by = self.int(by);
        self.b.ins().band(v, by)
    }

    fn shl(&mut self, v: Value, by: i64) -> Value {
        let by = self.int(by);
        self.b.ins().ishl(v, by)
    }

    fn shr(&mut self, v: Value, by: i64) -> Value {
        let by = self.int(by);
        self.b.ins().ushr(v, by)
    }

    /// All ones if `v` is negative, else zero.
    fn sign(&mut self, v: Value) -> Value {
        let by = self.int(63);
        self.b.ins().sshr(v, by)
    }

    fn negate(&mut self, bool: Value) -> Value {
        let one = self.b.ins().iconst(I8, 1);
        self.b.ins().bxor(bool, one)
    }

    fn both(&mut self, a: Option<Value>, b: Option<Value>) -> Option<Value> {
        match (a, b) {
            (Some(a), Some(b)) => Some(self.b.ins().band(a, b)),
            (a, b) => a.or(b),
        }
    }

    /// `v` where the condition holds, else zero.
    fn masked(&mut self, v: Value, cond: Option<Value>) -> Value {
        let Some(cond) = cond else { return v };
        let zero = self.int(0);
        self.b.ins().select(cond, v, zero)
    }

    /// Bit `row` of a bitmap, as 0 or 1.
    fn bit(&mut self, bits: Value) -> Value {
        let word = self.shr(self.row, 6);
        let offset = self.shl(word, 3);
        let at = self.b.ins().iadd(bits, offset);
        let word = self.b.ins().load(I64, MEM, at, 0);
        // Shift amounts are taken modulo 64.
        let shifted = self.b.ins().ushr(word, self.row);
        let bit = self.and_imm(shifted, 1);
        self.b.ins().ireduce(I8, bit)
    }

    fn element(&mut self, data: Value, log2_size: i64) -> Value {
        let offset = self.shl(self.row, log2_size);
        self.b.ins().iadd(data, offset)
    }

    /// The integer `base` plus the code of this row. The sum cannot overflow.
    fn narrow(&mut self, data: Value, log2: u8, base: i64) -> Value {
        let p = self.element(data, i64::from(log2));
        let code = match log2 {
            0 => self.b.ins().uload8(I64, MEM, p, 0),
            1 => self.b.ins().uload16(I64, MEM, p, 0),
            _ => self.b.ins().uload32(MEM, p, 0),
        };
        if base == 0 { code } else { self.add_imm(code, base) }
    }

    /// Leave the loop with `status` if `bad`, provided the row and value count.
    fn fail_if(&mut self, bad: Value, valid: Option<Value>, status: Value) {
        let counts = self.both(valid, self.live);
        let bad = self.both(Some(bad), counts).expect("one operand is present");
        let next = self.b.create_block();
        self.b.ins().brif(bad, self.fail, &[BlockArg::Value(status)], next, &[]);
        self.b.switch_to_block(next);
        self.b.seal_block(next);
    }

    fn inst(
        &mut self,
        at: usize,
        inst: Inst,
        columns: &[(Value, Value)],
        params: &[Value],
        latch: Block,
    ) -> (Value, Option<Value>) {
        let of = |i: u32| self.values[i as usize];
        match inst {
            Inst::Column(c) => {
                let (repr, nullable) = self.p.columns[c as usize];
                let (data, validity) = columns[c as usize];
                let v = match repr {
                    Repr::Int64 | Repr::Float64 => {
                        let p = self.element(data, 3);
                        let ty = if repr == Repr::Int64 { I64 } else { F64 };
                        self.b.ins().load(ty, MEM, p, 0)
                    }
                    Repr::Codes => {
                        let p = self.element(data, 2);
                        self.b.ins().uload32(MEM, p, 0)
                    }
                    Repr::NarrowInt64 { log2, base } => self.narrow(data, log2, base),
                    Repr::NarrowFloat64 { log2, base, power } => {
                        let n = self.narrow(data, log2, base);
                        let n = self.b.ins().fcvt_from_sint(F64, n);
                        let power = self.b.ins().f64const(f64::from_bits(power));
                        self.b.ins().fdiv(n, power)
                    }
                    Repr::Bool => self.bit(data),
                    Repr::Opaque => self.int(0),
                };
                (v, nullable.then(|| self.bit(validity)))
            }
            Inst::Param { slot, ty, .. } => (self.typed(params[slot as usize], ty), None),
            Inst::Null(ty) => {
                let zero = self.int(0);
                (self.typed(zero, ty), Some(self.b.ins().iconst(I8, 0)))
            }
            Inst::Arith(op, a, b) => {
                let ((a, va), (b, vb)) = (of(a), of(b));
                let valid = self.both(va, vb);
                (self.arith(op, a, b, valid), valid)
            }
            Inst::Compare(op, a, b) => {
                let ((x, va), (y, vb)) = (of(a), of(b));
                let valid = self.both(va, vb);
                let r = if self.b.func.dfg.value_type(x) == F64 {
                    self.compare_floats(op, (x, self.may_be_nan(a)), (y, self.may_be_nan(b)))
                } else {
                    // Booleans are 0 or 1 and codes are never negative.
                    let cc = match op {
                        CmpOp::Eq => IntCC::Equal,
                        CmpOp::Ne => IntCC::NotEqual,
                        CmpOp::Lt => IntCC::SignedLessThan,
                        CmpOp::Le => IntCC::SignedLessThanOrEqual,
                        CmpOp::Gt => IntCC::SignedGreaterThan,
                        CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
                    };
                    self.b.ins().icmp(cc, x, y)
                };
                (r, valid)
            }
            Inst::And(a, b) => {
                let (a, b) = (of(a), of(b));
                (self.b.ins().band(a.0, b.0), self.kleene(a, b, false))
            }
            Inst::Or(a, b) => {
                let (a, b) = (of(a), of(b));
                (self.b.ins().bor(a.0, b.0), self.kleene(a, b, true))
            }
            Inst::Not(a) => {
                let (a, valid) = of(a);
                (self.negate(a), valid)
            }
            Inst::IsNull(a) => match of(a).1 {
                Some(valid) => (self.negate(valid), None),
                None => (self.b.ins().iconst(I8, 0), None),
            },
            Inst::ToF64(a) => {
                let (a, valid) = of(a);
                (self.b.ins().fcvt_from_sint(F64, a), valid)
            }
            Inst::Filter(a) => {
                let (keep, valid) = of(a);
                let valid = self.both(valid, self.live);
                let keep = self.both(Some(keep), valid).expect("one operand is present");
                if mask_filter(self.p, at) {
                    self.live = Some(keep);
                } else {
                    let next = self.b.create_block();
                    self.b.ins().brif(keep, next, &[], latch, &[]);
                    self.b.switch_to_block(next);
                    self.b.seal_block(next);
                    self.live = None;
                }
                (keep, None)
            }
        }
    }

    fn typed(&mut self, bits: Value, ty: DataType) -> Value {
        match ty {
            DataType::Float64 => self.b.ins().bitcast(F64, MemFlagsData::new(), bits),
            DataType::Bool => self.b.ins().ireduce(I8, bits),
            DataType::Int64 | DataType::Utf8 => bits,
        }
    }

    fn arith(&mut self, op: ArithOp, a: Value, b: Value, valid: Option<Value>) -> Value {
        if self.b.func.dfg.value_type(a) == F64 {
            return match op {
                ArithOp::Add => self.b.ins().fadd(a, b),
                ArithOp::Sub => self.b.ins().fsub(a, b),
                ArithOp::Mul => self.b.ins().fmul(a, b),
                ArithOp::Div => self.b.ins().fdiv(a, b),
            };
        }
        let (r, overflow) = match op {
            ArithOp::Add => self.b.ins().sadd_overflow(a, b),
            ArithOp::Sub => self.b.ins().ssub_overflow(a, b),
            ArithOp::Mul => self.b.ins().smul_overflow(a, b),
            ArithOp::Div => {
                // The instruction traps where division is undefined, also on rows
                // that do not count, so those divide by one instead.
                let (zero, one, minus) = (self.int(0), self.int(1), self.int(-1));
                let min = self.int(i64::MIN);
                let by_zero = self.b.ins().icmp(IntCC::Equal, b, zero);
                let by_minus = self.b.ins().icmp(IntCC::Equal, b, minus);
                let of_min = self.b.ins().icmp(IntCC::Equal, a, min);
                let overflow = self.b.ins().band(by_minus, of_min);
                let bad = self.b.ins().bor(by_zero, overflow);
                let (e0, e1) = (self.int(DIVISION_BY_ZERO as i64), self.int(OVERFLOW as i64));
                let status = self.b.ins().select(by_zero, e0, e1);
                self.fail_if(bad, valid, status);
                let divisor = self.b.ins().select(bad, one, b);
                return self.b.ins().sdiv(a, divisor);
            }
        };
        let status = self.int(OVERFLOW as i64);
        self.fail_if(overflow, valid, status);
        r
    }

    fn may_be_nan(&self, i: u32) -> bool {
        !matches!(
            self.p.insts[i as usize],
            Inst::Param { nan: false, .. } | Inst::ToF64(_) | Inst::Null(_)
        )
    }

    /// The order in which NaN equals itself and exceeds everything else. Each
    /// operand comes with whether it may be NaN.
    fn compare_floats(&mut self, op: CmpOp, a: (Value, bool), b: (Value, bool)) -> Value {
        let ((x, x_nan), (y, y_nan)) = (a, b);
        if !y_nan {
            // `x` being NaN, the unordered case, must act as greater.
            let cc = match op {
                CmpOp::Eq => FloatCC::Equal,
                CmpOp::Ne => FloatCC::NotEqual,
                CmpOp::Lt => FloatCC::LessThan,
                CmpOp::Le => FloatCC::LessThanOrEqual,
                CmpOp::Gt => FloatCC::UnorderedOrGreaterThan,
                CmpOp::Ge => FloatCC::UnorderedOrGreaterThanOrEqual,
            };
            return self.b.ins().fcmp(cc, x, y);
        }
        match op {
            _ if !x_nan => self.compare_floats(op.flip(), b, a),
            CmpOp::Gt => self.compare_floats(CmpOp::Lt, b, a),
            CmpOp::Le | CmpOp::Ge | CmpOp::Ne => {
                let opposite = match op {
                    CmpOp::Le => CmpOp::Gt,
                    CmpOp::Ge => CmpOp::Lt,
                    _ => CmpOp::Eq,
                };
                let r = self.compare_floats(opposite, a, b);
                self.negate(r)
            }
            CmpOp::Eq | CmpOp::Lt => {
                let (cc, x_class) = if op == CmpOp::Eq {
                    (FloatCC::Equal, FloatCC::Unordered)
                } else {
                    (FloatCC::LessThan, FloatCC::Ordered)
                };
                let plain = self.b.ins().fcmp(cc, x, y);
                let x_fits = self.b.ins().fcmp(x_class, x, x);
                let y_nan = self.b.ins().fcmp(FloatCC::Unordered, y, y);
                let special = self.b.ins().band(x_fits, y_nan);
                self.b.ins().bor(plain, special)
            }
        }
    }

    /// Validity of AND (`dominant` false) or OR (`dominant` true): both sides are
    /// known, or one is known to be the dominant value. The caller's plain AND or
    /// OR of the values is right in each of these cases.
    fn kleene(
        &mut self,
        a: (Value, Option<Value>),
        b: (Value, Option<Value>),
        dominant: bool,
    ) -> Option<Value> {
        if a.1.is_none() && b.1.is_none() {
            return None;
        }
        let mut decides = |(v, valid): (Value, Option<Value>)| {
            let v = if dominant { v } else { self.negate(v) };
            self.both(Some(v), valid).expect("one operand is present")
        };
        let (da, db) = (decides(a), decides(b));
        let decided = self.b.ins().bor(da, db);
        let known = self.both(a.1, b.1).expect("one side is nullable");
        Some(self.b.ins().bor(known, decided))
    }

    fn load_vars(&mut self, state: Value) {
        let mut types = vec![Some(I64); self.l.words];
        for (acc, word) in self.p.accs.iter().zip(&self.l.payload) {
            if matches!(acc, Acc::SumInt(_)) {
                (types[*word], types[*word + 1]) = (Some(I128), None);
            }
        }
        let vars = types.into_iter().enumerate().map(|(word, ty)| {
            let ty = ty?;
            let var = self.b.declare_var(ty);
            let v = self.read(state, word, ty);
            self.b.def_var(var, v);
            Some(var)
        });
        let vars = vars.collect();
        self.home = Home::Vars(vars);
    }

    fn store_vars(&mut self, state: Value) {
        let Home::Vars(vars) = &self.home else { return };
        for (word, var) in vars.clone().into_iter().enumerate() {
            if let Some(var) = var {
                let v = self.b.use_var(var);
                self.write(state, word, v);
            }
        }
    }

    fn read(&mut self, base: Value, word: usize, ty: Type) -> Value {
        let at = 8 * word as i32;
        let lo = self.b.ins().load(I64, MEM, base, at);
        if ty == I64 {
            return lo;
        }
        let hi = self.b.ins().load(I64, MEM, base, at + 8);
        self.b.ins().iconcat(lo, hi)
    }

    fn write(&mut self, base: Value, word: usize, v: Value) {
        let at = 8 * word as i32;
        if self.b.func.dfg.value_type(v) == I64 {
            self.b.ins().store(MEM, v, base, at);
            return;
        }
        let (lo, hi) = self.b.ins().isplit(v);
        self.b.ins().store(MEM, lo, base, at);
        self.b.ins().store(MEM, hi, base, at + 8);
    }

    fn get(&mut self, word: usize, ty: Type) -> Value {
        match &self.home {
            Home::Vars(vars) => {
                let var = vars[word].expect("every payload has a variable");
                self.b.use_var(var)
            }
            Home::Group { base, .. } => self.read(*base, word, ty),
        }
    }

    fn set(&mut self, word: usize, v: Value) {
        match &self.home {
            Home::Vars(vars) => {
                let var = vars[word].expect("every payload has a variable");
                self.b.def_var(var, v);
            }
            Home::Group { base, .. } => self.write(*base, word, v),
        }
    }

    /// Point `home` at the state of the row's group.
    fn locate(&mut self, key: u32, state: Value) {
        let (key, valid) = self.values[key as usize];
        let (min, slots) = (self.arg(Args::KEY_MIN), self.arg(Args::SLOTS));
        let mut slot = self.b.ins().isub(key, min);
        if let Some(valid) = valid {
            let null = self.add_imm(slots, -1);
            slot = self.b.ins().select(valid, slot, null);
        }
        // Memory safety must not hang on the column's statistics being right.
        let outside = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, slot, slots);
        let status = self.int(KEY_OUT_OF_RANGE as i64);
        self.fail_if(outside, None, status);
        let offset = self.mul_imm(slot, 8 * self.l.words as i64);
        let base = self.b.ins().iadd(state, offset);
        self.home = Home::Group { base, slot };
    }

    fn accumulate(&mut self) {
        let mut counted = vec![false; self.l.words];
        self.count(0, self.live);
        counted[0] = true;
        for (i, acc) in self.p.accs.iter().enumerate() {
            let Some(arg) = acc.arg() else { continue };
            let (v, valid) = self.values[arg as usize];
            let cond = self.both(valid, self.live);
            let counter = self.l.counter[i];
            if !std::mem::replace(&mut counted[counter], true) {
                self.count(counter, cond);
            }
            let payload = self.l.payload[i];
            match acc {
                Acc::Count(_) => {}
                Acc::SumInt(_) => {
                    let v = self.masked(v, cond);
                    let v = self.b.ins().sextend(I128, v);
                    let sum = self.get(payload, I128);
                    let sum = self.b.ins().iadd(sum, v);
                    self.set(payload, sum);
                }
                Acc::SumFloat(_) => self.sum_float(i, v, cond),
                Acc::Min(_) | Acc::Max(_) => {
                    let v = self.order_key(v);
                    let best = self.get(payload, I64);
                    let cc = if matches!(acc, Acc::Min(_)) {
                        IntCC::SignedLessThan
                    } else {
                        IntCC::SignedGreaterThan
                    };
                    let better = self.b.ins().icmp(cc, v, best);
                    let better = self.both(Some(better), cond).expect("one operand is present");
                    let best = self.b.ins().select(better, v, best);
                    self.set(payload, best);
                }
            }
        }
    }

    fn count(&mut self, word: usize, cond: Option<Value>) {
        let n = self.get(word, I64);
        let n = match cond {
            Some(c) => {
                let c = self.b.ins().uextend(I64, c);
                self.b.ins().iadd(n, c)
            }
            None => self.add_imm(n, 1),
        };
        self.set(word, n);
    }

    /// Map a value to an i64 of the same order. `kernel::float_of_key` inverts it.
    fn order_key(&mut self, v: Value) -> Value {
        let ty = self.b.func.dfg.value_type(v);
        if ty != F64 {
            return if ty == I8 { self.b.ins().uextend(I64, v) } else { v };
        }
        // Flipping the magnitude of negative numbers makes their bits ascend, and NaN
        // gets the largest key. -0 lands just below +0, which is harmless: no number
        // lies between them and both are reported as +0.
        let bits = self.b.ins().bitcast(I64, MemFlagsData::new(), v);
        let sign = self.sign(bits);
        let flip = self.shr(sign, 1);
        let key = self.b.ins().bxor(bits, flip);
        let nan = self.b.ins().fcmp(FloatCC::Unordered, v, v);
        let top = self.int(i64::MAX);
        self.b.ins().select(nan, top, key)
    }

    fn sum_float(&mut self, acc: usize, v: Value, cond: Option<Value>) {
        let nth = self.l.float[acc];
        if let Home::Group { slot, .. } = self.home {
            // One bin array per group would be far too big; call `ExactSum::add`.
            let (call, next) = (self.b.create_block(), self.b.create_block());
            match cond {
                Some(c) => self.b.ins().brif(c, call, &[], next, &[]),
                None => self.b.ins().jump(call, &[]),
            };
            self.b.switch_to_block(call);
            self.b.seal_block(call);
            let size = size_of::<ExactSum>() as i64;
            let index = self.mul_imm(slot, self.l.float_sums as i64);
            let index = self.add_imm(index, nth as i64);
            let offset = self.mul_imm(index, size);
            let base = self.arg(Args::EXACT);
            let at = self.b.ins().iadd(base, offset);
            let f = self.arg(Args::ADD_EXACT);
            self.b.ins().call_indirect(self.add_exact, f, &[at, v]);
            self.b.ins().jump(next, &[]);
            self.b.switch_to_block(next);
            self.b.seal_block(next);
            return;
        }
        // `BinnedSum::add`. A value that does not count adds zero to bin 0.
        let bits = self.b.ins().bitcast(I64, MemFlagsData::new(), v);
        let bits = self.masked(bits, cond);
        let field = self.shr(bits, 52);
        let exp = self.and_imm(field, 0x7ff);
        let (zero, special) = (self.int(0), self.int(0x7ff));
        let is_special = self.b.ins().icmp(IntCC::Equal, exp, special);
        let (rare, usual, next) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.ins().brif(is_special, rare, &[], usual, &[]);

        self.b.switch_to_block(usual);
        self.b.seal_block(usual);
        let normal = self.b.ins().icmp(IntCC::NotEqual, exp, zero);
        let normal = self.b.ins().uextend(I64, normal);
        let hidden = self.shl(normal, 52);
        let fraction = self.and_imm(bits, (1 << 52) - 1);
        let mantissa = self.b.ins().bor(fraction, hidden);
        let sign = self.sign(bits);
        let signed = self.b.ins().bxor(mantissa, sign);
        let signed = self.b.ins().isub(signed, sign);
        let wide = self.b.ins().sextend(I128, signed);
        let bins = self.arg(self.a.bins + nth);
        let offset = self.shl(exp, 4);
        let bin = self.b.ins().iadd(bins, offset);
        let sum = self.read(bin, 0, I128);
        let sum = self.b.ins().iadd(sum, wide);
        self.write(bin, 0, sum);
        self.b.ins().jump(next, &[]);

        self.b.switch_to_block(rare);
        self.b.seal_block(rare);
        self.b.set_cold_block(rare);
        let nan = self.b.ins().fcmp(FloatCC::Unordered, v, v);
        let negative = self.b.ins().icmp(IntCC::SignedLessThan, bits, zero);
        let (n, p, m) = (SAW_NAN, SAW_POS_INF, SAW_NEG_INF);
        let (n, p, m) = (self.int(n as i64), self.int(p as i64), self.int(m as i64));
        let infinite = self.b.ins().select(negative, m, p);
        let flag = self.b.ins().select(nan, n, infinite);
        let word = self.l.payload[acc];
        let flags = self.get(word, I64);
        let flags = self.b.ins().bor(flags, flag);
        self.set(word, flags);
        self.b.ins().jump(next, &[]);

        self.b.switch_to_block(next);
        self.b.seal_block(next);
    }
}
