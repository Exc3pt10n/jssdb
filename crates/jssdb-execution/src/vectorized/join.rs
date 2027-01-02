//! Hash join: building the index over the build side and probing it.
//!
//! Workers build together. They share arrays of relaxed atomics, which need no
//! further ordering: an insert reads only its own slot and the finished columns, and
//! probing starts after all inserts. Scheduling decides the order of rows with equal
//! keys, which no result depends on: rows are bags until sorted, and sorting breaks
//! ties by value.

use super::keyset::{CACHED, KeySet, Ranks};
use super::*;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64};

/// Finds the first build row for a key. Rows are stored plus one and 0 means none,
/// because zeroed memory is free until it is used.
enum JoinIndex<'a> {
    /// Unique keys: the build columns themselves are stored in key order, so row
    /// `key - min` has the key if `present`, which is empty if every row is there.
    Direct { min: i64, rows: usize, present: Vec<u8> },
    /// First row for key `min + i`; used when build keys are dense integers.
    Dense { min: i64, first: Vec<u32> },
    /// First row for each key that occurs, in the order of the keys; used for other integers that are not too far apart.
    Ranked { ranks: Ranks<'a>, first: Vec<u32> },
    /// Open addressing with one slot per distinct key: low half of the hash, first row.
    Hash { slots: Vec<u64>, hash: IntHash },
}

type RowsByCode<'a> = (&'a Dictionary, Arc<Vec<u32>>);

/// Build side of a hash join: columns plus key -> first row, chained by `next`.
pub(super) struct JoinTable<'a> {
    probe_keys: Vec<usize>,
    build_keys: Vec<usize>,
    /// Types of the output columns; `None` for those no later operator reads.
    probe_types: Vec<Option<DataType>>,
    build_types: Vec<Option<DataType>>,
    cols: Vec<Vector<'a>>,
    index: JoinIndex<'a>,
    /// Next row with the same key, stored like in the index.
    next: Vec<u32>,
    /// For a text key: the first build row for each code of a dictionary, stored like in
    /// the index.
    by_code: Mutex<Vec<RowsByCode<'a>>>,
    /// Largest dictionary for which that pays.
    max_codes: usize,
    /// No key occurs twice, so `next` need not be followed.
    unique: bool,
    /// The memory of all of this.
    held: Held<'a>,
    pub(super) kind: JoinKind,
    /// Over the left and then the right columns.
    pub(super) condition: Option<&'a Expr>,
    /// Of a flipped join, whose build side is the left one: not 0 for the build rows that
    /// found a match. Without a condition or output, that is only noted for the first row
    /// of each key until the probing has ended.
    marks: Option<Vec<AtomicU8>>,
    /// For some of the keys: which values the build side has, and the probe column.
    sets: Vec<(Arc<KeySet<'a>>, usize)>,
}

/// Hash the keys of some rows, leaving out those with a NULL.
fn hash_rows(cols: &[Vector], keys: &[usize], hash: &IntHash, rows: impl Iterator<Item = usize>, out: &mut Vec<(u32, u64)>) {
    use std::hash::{BuildHasher, Hasher};
    out.clear();
    if let [k] = keys
        && let Vector { data: Data::I64(d), valid: None } = &cols[*k]
    {
        out.extend(rows.map(|i| (i as u32, hash.hash_one(d[i]))));
        return;
    }
    let one = |i: usize| {
        let mut h = hash.build_hasher();
        for k in keys {
            if cols[*k].valid.as_ref().is_some_and(|v| !get_bit(v, i)) {
                return None;
            }
            match &cols[*k].data {
                Data::I64(d) => h.write_i64(d[i]),
                Data::ConstI64(c) => h.write_i64(*c),
                Data::F64(d) => h.write_u64(canonical_f64(d[i]).to_bits()),
                Data::ConstF64(c) => h.write_u64(canonical_f64(*c).to_bits()),
                Data::Bool(b) => h.write_u64(u64::from(get_bit(b, i))),
                d => h.write(d.text(i).as_bytes()),
            }
        }
        Some((i as u32, h.finish()))
    };
    out.extend(rows.filter_map(one));
}

/// Equality of two non-null key cells of one type. Equal cells have equal hashes.
#[inline]
pub(super) fn same_cell(a: &Vector, i: usize, b: &Vector, j: usize) -> bool {
    let float = |d: &Data, i: usize| match d {
        Data::F64(d) => canonical_f64(d[i]).to_bits(),
        Data::ConstF64(c) => canonical_f64(*c).to_bits(),
        _ => unreachable!("validated key types"),
    };
    match (&a.data, &b.data) {
        (Data::I64(_) | Data::ConstI64(_), _) => int_at(a, i) == int_at(b, j),
        (Data::Bool(x), Data::Bool(y)) => get_bit(x, i) == get_bit(y, j),
        (x @ (Data::F64(_) | Data::ConstF64(_)), y) => float(x, i) == float(y, j),
        (x, y) => x.text(i) == y.text(j),
    }
}

/// Rows of `v` as output of a join. `None` marks a column that nobody reads.
pub(super) fn gather<'a>(v: &Vector<'a>, ty: Option<DataType>, rows: &[u32]) -> Vector<'a> {
    if let (Some(_), Data::Dict(codes, d)) = (ty, &v.data) {
        let bits = |b: &Bits| k::pack(rows.len(), |i| get_bit(b, rows[i] as usize)).into();
        let codes = rows.iter().map(|r| codes[*r as usize]).collect();
        return Vector { data: Data::Dict(codes, d), valid: v.valid.as_ref().map(bits) };
    }
    let mut g = Gathered::with_capacity(ty, rows.len());
    g.append(v, rows);
    g.finish(ty)
}

/// Called with probe rows and the build rows that go with them.
type Pairs<'f> = &'f mut dyn FnMut(&[u32], &[u32]) -> Result<()>;

/// Only NULL.
fn nulls<'a>(ty: Option<DataType>, len: usize) -> Vector<'a> {
    let none = || vec![0; len.div_ceil(64)].into();
    let data = match ty {
        None => return Vector { data: Data::Unused, valid: None },
        Some(DataType::Int64) => Data::ConstI64(0),
        Some(DataType::Float64) => Data::ConstF64(0.0),
        Some(DataType::Utf8) => Data::ConstStr(""),
        Some(DataType::Bool) => Data::Bool(none()),
    };
    Vector { data, valid: Some(none()) }
}

impl<'a> JoinTable<'a> {
    fn matches(&self, cols: &[Vector], i: u32, row: u32) -> bool {
        let mut keys = self.probe_keys.iter().zip(&self.build_keys);
        keys.all(|(p, b)| same_cell(&cols[*p], i as usize, &self.cols[*b], row as usize))
    }

    /// Find a row slot by slot, checking keys. Only for rows that share half a hash
    /// with a different key.
    #[cold]
    fn search(&self, slots: &[u64], h: u64, cols: &[Vector], i: u32) -> Option<u32> {
        let mut at = home(h, slots.len());
        loop {
            let row = (slots[at] as u32).checked_sub(1)?;
            if slots[at] >> 32 == h & LOW && self.matches(cols, i, row) {
                return Some(row);
            }
            at = (at + 1) & (slots.len() - 1);
        }
    }

    /// The build rows for the codes of the only key, if it comes in codes. Strings are
    /// then looked up once and not for every row.
    fn rows_by_code(&self, cols: &[Vector<'a>]) -> Option<Arc<Vec<u32>>> {
        let (JoinIndex::Hash { .. }, [key]) = (&self.index, &self.probe_keys[..]) else { return None };
        let d = match cols[*key].data {
            Data::Dict(_, d) if d.len() <= self.max_codes => d,
            _ => return None,
        };
        // The other workers wait, since they need the same.
        let mut known = self.by_code.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, rows)) = known.iter().find(|(e, _)| std::ptr::eq(*e, d)) {
            return Some(rows.clone());
        }
        let mut rows = vec![0; d.len()];
        let (mut left, mut right) = (vec![], vec![]);
        for start in (0..d.len()).step_by(BATCH) {
            let len = BATCH.min(d.len() - start);
            let texts = (start..start + len).map(|c| Cow::Borrowed(d.get(c as u32))).collect();
            let mut cols = vec![Vector { data: Data::Unused, valid: None }; *key];
            cols.push(Vector { data: Data::Str(texts), valid: None });
            self.first_rows(&Batch { len, cols, sel: ones(len).into() }, &mut left, &mut right);
            left.iter().zip(&right).for_each(|(i, row)| rows[start + *i as usize] = row + 1);
        }
        let rows = Arc::new(rows);
        known.push((d, rows.clone()));
        Some(rows)
    }

    /// Find the first build row for each live probe row; those without one are left
    /// out. Hits are often unpredictable branches, which would also keep the CPU from
    /// loading ahead, so write every candidate and advance only on a hit.
    /// Returns whether the rows are in order.
    fn first_rows(&self, b: &Batch<'a>, left: &mut Vec<u32>, right: &mut Vec<u32>) -> bool {
        let live = k::count(&b.sel) as usize;
        left.resize(live + 1, 0);
        right.resize(live + 1, 0);
        // As slices, whose place in memory the compiler knows to be fixed.
        let (to_left, to_right) = (&mut left[..], &mut right[..]);
        let mut n = 0;
        let mut put = |i: u32, row: u32, hit: bool| {
            to_left[n] = i;
            to_right[n] = row;
            n += usize::from(hit);
        };
        if let Some(rows) = self.rows_by_code(&b.cols) {
            let key = &b.cols[self.probe_keys[0]];
            let Data::Dict(codes, _) = &key.data else { unreachable!("checked there") };
            k::for_each_set(&active(&b.sel, &key.valid), |i| {
                let row = rows[codes[i] as usize];
                put(i as u32, row.wrapping_sub(1), row != 0);
            });
            left.truncate(n);
            right.truncate(n);
            return true;
        }
        let place = |k: i64, min: i64| (k as u64).wrapping_sub(min as u64) as usize;
        match &self.index {
            JoinIndex::Direct { min, rows, present } if present.is_empty() => {
                let (sel, d) = live_ints(b, self.probe_keys[0]);
                k::for_each_set(&sel, |i| {
                    let at = place(d[i], *min);
                    put(i as u32, at as u32, at < *rows);
                });
            }
            JoinIndex::Direct { min, present, .. } => {
                let (sel, d) = live_ints(b, self.probe_keys[0]);
                k::for_each_set(&sel, |i| {
                    let at = place(d[i], *min);
                    put(i as u32, at as u32, present.get(at).is_some_and(|p| *p != 0));
                });
            }
            JoinIndex::Dense { min, first } => {
                let (sel, d) = live_ints(b, self.probe_keys[0]);
                k::for_each_set(&sel, |i| {
                    let row = first.get(place(d[i], *min)).copied().unwrap_or(0);
                    put(i as u32, row.wrapping_sub(1), row != 0);
                });
            }
            JoinIndex::Ranked { ranks, first } => {
                let (sel, d) = live_ints(b, self.probe_keys[0]);
                k::for_each_set(&sel, |i| {
                    // All keys with a place have a row.
                    if let Some(at) = ranks.place(d[i]) {
                        put(i as u32, first[at] - 1, true);
                    }
                });
            }
            JoinIndex::Hash { slots, hash } => {
                let mut rows = Vec::with_capacity(live);
                k::for_each_set(&b.sel, |i| rows.push(i));
                let mut open = Vec::new();
                hash_rows(&b.cols, &self.probe_keys, hash, rows.into_iter(), &mut open);
                // Every round looks at the next slot of all undecided rows. A slot with
                // the same half hash is taken for a hit and checked afterwards.
                let (mut found, mut hits) = (vec![(0, 0, 0); live + 1], 0);
                let mut step = 0;
                while !open.is_empty() {
                    let mut kept = 0;
                    for j in 0..open.len() {
                        let (i, h) = open[j];
                        let slot = slots[(home(h, slots.len()) + step) & (slots.len() - 1)];
                        let (used, alike) = (slot as u32 != 0, slot >> 32 == h & LOW);
                        found[hits] = (i, slot as u32, h);
                        hits += usize::from(used & alike);
                        open[kept] = (i, h);
                        kept += usize::from(used & !alike);
                    }
                    open.truncate(kept);
                    step += 1;
                }
                for &(i, row, h) in &found[..hits] {
                    if self.matches(&b.cols, i, row - 1) {
                        put(i, row - 1, true);
                    } else if let Some(row) = self.search(slots, h, &b.cols, i) {
                        put(i, row, true);
                    }
                }
            }
        }
        left.truncate(n);
        right.truncate(n);
        !matches!(self.index, JoinIndex::Hash { .. })
    }

    /// Join one probe batch, emitting output batches of bounded size.
    /// `probe` needs the keys in plain form.
    pub(super) fn settle_keys(&self, b: &mut Batch, simd: SimdLevel) {
        for k in &self.probe_keys {
            if b.cols[*k].is_narrow() {
                b.cols[*k] = b.cols[*k].settle(b.len, Some(&b.sel), simd);
            }
        }
    }

    pub(super) fn probe(&self, b: &Batch<'a>, o: VectorOptions, emit: Sink<'_, 'a>) -> Result<()> {
        if let Some(marks) = &self.marks {
            return self.probe_marking(marks, b, o, emit);
        }
        if self.kind != JoinKind::Inner {
            return self.probe_rows(b, o, emit);
        }
        let max = o.batch;
        let (mut left, mut right) = (Vec::new(), Vec::new());
        // If every row has one match, in order, the probe columns stay as they are.
        let in_order = self.first_rows(b, &mut left, &mut right) && self.unique;
        let mut flush = |left: &[u32], right: &[u32]| emit(self.pairs(b, left, right, in_order && left.len() == b.len));
        self.each_pair(left, right, max, &mut flush)
    }

    /// The output columns of some pairs of rows. `all`: these are all rows of `b`, in order.
    fn pairs(&self, b: &Batch<'a>, left: &[u32], right: &[u32], all: bool) -> Batch<'a> {
        self.some_pairs(b, left, right, all, &|_| true)
    }

    /// The same before the condition is checked. Semi and anti joins do not put out the pairs, so they need no other columns.
    fn candidates(&self, b: &Batch<'a>, left: &[u32], right: &[u32], all: bool) -> Batch<'a> {
        if self.kind == JoinKind::Left {
            return self.pairs(b, left, right, all);
        }
        let mut used = vec![false; self.probe_types.len() + self.build_types.len()];
        self.condition.iter().for_each(|c| mark(c, &mut used));
        self.some_pairs(b, left, right, all, &|c| used[c])
    }

    /// Only columns that are `wanted`, by their place in the output.
    fn some_pairs(&self, b: &Batch<'a>, left: &[u32], right: &[u32], all: bool, wanted: &dyn Fn(usize) -> bool) -> Batch<'a> {
        // The left columns of the query come first, whichever side they are on here.
        let (first_l, first_r) = if self.marks.is_some() { (self.build_types.len(), 0) } else { (0, self.probe_types.len()) };
        let l = b.cols.iter().zip(&self.probe_types).enumerate().map(|(i, (c, t))| match t.filter(|_| wanted(first_l + i)) {
            Some(_) if all => c.clone(),
            t => gather(c, t, left),
        });
        let r = self.cols.iter().zip(&self.build_types).enumerate().map(|(i, (c, t))| gather(c, t.filter(|_| wanted(first_r + i)), right));
        let (cols, len) = (if self.marks.is_some() { r.chain(l).collect() } else { l.chain(r).collect() }, left.len());
        Batch { len, cols, sel: ones(len).into() }
    }

    /// Call `flush` with all pairs of rows with equal keys, given the first of each probe row.
    fn each_pair(&self, left: Vec<u32>, right: Vec<u32>, max: usize, flush: Pairs) -> Result<()> {
        if self.unique {
            return if left.is_empty() { Ok(()) } else { flush(&left, &right) };
        }
        let (mut l, mut r) = (Vec::with_capacity(max), Vec::with_capacity(max));
        for (i, first) in left.into_iter().zip(right) {
            let mut row = first + 1;
            while row != 0 {
                l.push(i);
                r.push(row - 1);
                if l.len() == max {
                    flush(&l, &r)?;
                    l.clear();
                    r.clear();
                }
                row = self.next[row as usize - 1];
            }
        }
        if l.is_empty() { Ok(()) } else { flush(&l, &r) }
    }

    /// The pairs that also meet the condition.
    fn hits(&self, mut pairs: Batch<'a>, o: VectorOptions) -> Result<Batch<'a>> {
        if let Some(c) = self.condition {
            let hit = Eval { batch: &pairs, sel: &pairs.sel, simd: o.simd }.eval(c)?;
            let Data::Bool(bits) = &hit.data else { unreachable!("validated condition") };
            pairs.sel = zip(&active(&pairs.sel, &hit.valid), bits, |x, y| x & y).into();
        }
        Ok(pairs)
    }

    /// A flipped join: note the build rows that match, and emit the pairs of a left join.
    fn probe_marking(&self, marks: &[AtomicU8], b: &Batch<'a>, o: VectorOptions, emit: Sink<'_, 'a>) -> Result<()> {
        // Most are often marked already, and reading them leaves the other CPUs' caches alone.
        let mark = |row: u32| {
            let m = &marks[row as usize];
            if m.load(Ordering::Relaxed) == 0 {
                m.store(1, Ordering::Relaxed);
            }
        };
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let in_order = self.first_rows(b, &mut left, &mut right) && self.unique;
        let outer = self.kind == JoinKind::Left;
        if self.condition.is_none() && !outer {
            right.iter().for_each(|row| mark(*row));
            return Ok(());
        }
        self.each_pair(left, right, o.batch, &mut |left, right| {
            let pairs = self.hits(self.candidates(b, left, right, in_order && left.len() == b.len), o)?;
            k::for_each_set(&pairs.sel, |i| mark(right[i]));
            // Semi and anti joins have nothing to emit yet, but a chain can be long.
            emit(if outer { pairs } else { Batch { len: 0, cols: vec![], sel: vec![].into() } })
        })
    }

    /// Which probe rows cannot find a partner, if those are not needed.
    pub(super) fn sets(&self) -> &[(Arc<KeySet<'a>>, usize)] {
        let wanted = self.marks.is_some() || matches!(self.kind, JoinKind::Inner | JoinKind::Semi);
        if wanted { &self.sets } else { &[] }
    }

    pub(super) fn probe_width(&self) -> usize {
        self.probe_types.len()
    }

    /// Whether leaving out a probe row changes nothing but what the join yields for it, and the output begins with
    /// the probe columns.
    pub(super) fn is_plain(&self) -> bool {
        self.marks.is_none() && self.condition.is_none_or(infallible)
    }

    pub(super) fn marks(&self) -> &[AtomicU8] {
        self.marks.as_deref().expect("only of flipped joins")
    }

    /// Up to `max` build rows from `start` on, those with a match or those without.
    pub(super) fn marked(&self, start: usize, max: usize, matched: bool, more: &[Option<DataType>]) -> Option<Batch<'a>> {
        let marks = &self.marks()[start..];
        let len = max.min(marks.len());
        let sel = k::pack(len, |i| (marks[i].load(Ordering::Relaxed) != 0) == matched);
        if sel.iter().all(|w| *w == 0) {
            return None;
        }
        let own = self.cols.iter().map(|c| c.slice(start, len));
        Some(Batch { len, cols: own.chain(more.iter().map(|t| nulls(*t, len))).collect(), sel: sel.into() })
    }

    /// The joins that depend on whether a probe row has a match at all.
    fn probe_rows(&self, b: &Batch<'a>, o: VectorOptions, emit: Sink<'_, 'a>) -> Result<()> {
        let mut matched = vec![0u64; b.len.div_ceil(64)];
        let mut set = |i: u32| matched[i as usize / 64] |= 1 << (i % 64);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        self.first_rows(b, &mut left, &mut right);
        let outer = self.kind == JoinKind::Left;
        if self.condition.is_none() && !outer {
            left.iter().for_each(|i| set(*i));
        } else {
            self.each_pair(left, right, o.batch, &mut |left, right| {
                let pairs = self.hits(self.candidates(b, left, right, false), o)?;
                k::for_each_set(&pairs.sel, |i| set(left[i]));
                if outer { emit(pairs) } else { Ok(()) }
            })?;
        }
        let semi = self.kind == JoinKind::Semi;
        let sel = zip(&b.sel, &matched, |live, hit| live & if semi { hit } else { !hit });
        if sel.iter().all(|w| *w == 0) {
            return Ok(());
        }
        let mut cols = b.cols.clone();
        if outer {
            cols.extend(self.build_types.iter().map(|t| nulls(*t, b.len)));
        }
        emit(Batch { len: b.len, cols, sel: sel.into() })
    }
}

/// The live rows whose integer key is not NULL, and the keys. One loop over a plain
/// slice then serves every case, which also keeps it small enough to be inlined.
fn live_ints<'v>(b: &'v Batch, c: usize) -> (Cow<'v, [u64]>, Cow<'v, [i64]>) {
    let keys = match &b.cols[c].data {
        Data::I64(d) => Cow::Borrowed(&d[..]),
        Data::ConstI64(c) => vec![*c; b.len].into(),
        _ => unreachable!("integer key"),
    };
    (active(&b.sel, &b.cols[c].valid), keys)
}

/// The part of a hash that a slot keeps. Unit tests keep one bit, so that different
/// keys often look alike.
const LOW: u64 = if cfg!(test) { 1 } else { u32::MAX as u64 };

/// Where to start looking for a hash among `slots`, a power of two of at least 2.
/// The high bits depend on every bit of the key.
#[inline]
fn home(h: u64, slots: usize) -> usize {
    (h >> (64 - slots.trailing_zeros())) as usize
}

/// Zeroed atomics. The memory is first touched, and so paid for, by the workers.
macro_rules! atomics {
    ($atomic:ident, $n:expr) => {
        vec![0; $n].into_iter().map($atomic::new).collect::<Vec<_>>()
    };
}

/// The plain values again; compiles to nothing.
macro_rules! plain {
    ($v:expr) => {
        $v.into_iter().map(|x| x.into_inner()).collect::<Vec<_>>()
    };
}

/// Swap a shared value. `alone` avoids the locked instruction, which costs more than
/// the rest of an insert.
macro_rules! swap {
    ($slot:expr, $new:expr, $alone:expr) => {{
        let (slot, new) = (&$slot, $new);
        if $alone {
            let old = slot.load(Ordering::Relaxed);
            slot.store(new, Ordering::Relaxed);
            old
        } else {
            slot.swap(new, Ordering::Relaxed)
        }
    }};
}

/// Call `f` with row and key for each row whose key is not NULL.
#[inline(always)]
pub(super) fn each_int(v: &Vector, rows: Range<usize>, mut f: impl FnMut(usize, i64)) {
    match v {
        Vector { data: Data::I64(d), valid: None } => {
            rows.clone().zip(&d[rows]).for_each(|(i, k)| f(i, *k));
        }
        _ => rows.for_each(|i| {
            if let Some(k) = int_at(v, i) {
                f(i, k);
            }
        }),
    }
}

type Job<'j> = Box<dyn FnOnce() + Send + 'j>;

/// Takes the output of pipelines that have none.
pub(super) struct Nothing;

impl<'a> Partial<'a> for Nothing {
    fn consume(&mut self, _: &Batch<'a>) -> Result<()> {
        Ok(())
    }
}

/// Entries of an index with more gaps than keys.
const MAX_SPARSE: usize = 1 << 22;

/// How many times larger the right side must be for a flipped join. Inserting a row costs
/// a few times as much as looking one up, but the left side is then no longer streamed.
const FLIP: usize = 3;

impl<'a> Exec<'a> {
    /// Should a semi, anti or left join build on its left side? Looks at a few batches of
    /// both, since only that tells what filters and joins leave.
    pub(super) fn flip_pays(&self, left: &[Pipeline<'a>], right: &[Pipeline<'a>]) -> Result<bool> {
        let batches = self.input_rows(right) / self.opts.batch;
        if batches < 4 {
            return Ok(false);
        }
        let few = (batches / 4).min(16);
        let Some(l) = self.estimate(left, few, self.input_rows(right) / FLIP)? else { return Ok(false) };
        Ok(self.estimate(right, few, (l * FLIP).max(4 * self.opts.batch))?.is_none())
    }

    /// About how many rows the pipelines yield, or `None` if more than `max`. Looks at `few`
    /// batches of each.
    fn estimate(&self, pipelines: &[Pipeline<'a>], few: usize, max: usize) -> Result<Option<usize>> {
        let batch = self.opts.batch;
        let mut sum = 0;
        let mut window = Window::default();
        for p in pipelines {
            window.leave();
            if matches!(p.source, Source::Parts(_)) {
                return Ok(None);
            }
            let kept: Vec<_> = (0..p.batches(batch)).filter(|i| !p.pruned(*i, batch)).collect();
            let few = few.min(kept.len());
            let mut found = 0;
            for i in 0..few {
                self.cancel.check()?;
                let Some(b) = p.read(kept[i * kept.len() / few], self.opts, &mut window, None)? else { continue };
                let r = p.apply(0, b, self.opts, self.cancel, &mut |b| {
                    found += k::count(&b.sel) as usize;
                    // Any error ends it. A real one comes back when the pipeline runs.
                    if sum + found * kept.len() / few > max { Err(Error::Cancelled) } else { Ok(()) }
                });
                if r.is_err() {
                    return Ok(None);
                }
            }
            sum += found * kept.len() / few.max(1);
        }
        Ok(Some(sum))
    }

    /// Run or prepare the probing of a flipped join.
    pub(super) fn probe_flipped(&self, table: JoinTable<'a>, mut right: Vec<Pipeline<'a>>) -> Result<Vec<Pipeline<'a>>> {
        let (kind, all_noted) = (table.kind, table.condition.is_some() || table.unique);
        let nulls = if kind == JoinKind::Left { table.probe_types.clone() } else { vec![] };
        let table = Arc::new(table);
        right.iter_mut().for_each(|p| p.probe(table.clone()));
        let rest = |stage| Pipeline {
            source: Source::Marked { table: table.clone(), matched: kind == JoinKind::Semi, nulls: nulls.clone() },
            ops: vec![],
            stage,
            top: None,
        };
        if kind == JoinKind::Left {
            // Which rows found nothing is known once all others are through.
            right.push(rest(right.iter().map(|p| p.stage + 1).max().unwrap_or(0)));
            return Ok(right);
        }
        self.fold(&right, || Nothing)?;
        if !all_noted {
            let marks = table.marks();
            self.by_rows(marks.len(), |rows| {
                for i in rows.filter(|i| marks[*i].load(Ordering::Relaxed) == 1) {
                    let mut row = table.next[i];
                    while row != 0 {
                        marks[row as usize - 1].store(2, Ordering::Relaxed);
                        row = table.next[row as usize - 1];
                    }
                }
            })?;
        }
        Ok(vec![rest(0)])
    }

    /// Run `f` on pieces of `0..rows`, on several threads if that is worth it.
    pub(super) fn by_rows(&self, rows: usize, f: impl Fn(Range<usize>) + Sync) -> Result<()> {
        let piece = self.opts.batch * MORSEL_BATCHES;
        let next = AtomicUsize::new(0);
        let work = || {
            loop {
                let begin = next.fetch_add(piece, Ordering::Relaxed);
                if begin >= rows {
                    return Ok(());
                }
                self.cancel.check()?;
                f(begin..(begin + piece).min(rows));
            }
        };
        spread(self.workers(rows), &|| next.load(Ordering::Relaxed) < rows, &work).into_iter().collect()
    }

    pub(super) fn workers(&self, rows: usize) -> usize {
        self.opts.threads.min(rows.div_ceil(self.opts.batch * MORSEL_BATCHES)).max(1)
    }

    /// The build side as whole columns with their memory, and its number of rows.
    fn build_side(&self, all: Vec<Pipeline<'a>>, types: &[Option<DataType>], probe_rows: usize) -> Result<(Vec<Vector<'a>>, Held<'a>, usize)> {
        if let [Pipeline { source: Source::Table { cols, rows, .. }, ops, .. }] = &all[..]
            && ops.is_empty()
            && cols.iter().flatten().all(|c| !c.streamed)
        {
            // A whole table is used where it is.
            let cols: Vec<Option<&'a Column>> = cols.iter().map(|c| c.map(|c| c.column)).collect();
            let listed = 2 * rows <= probe_rows;
            let unused = || Vector { data: Data::Unused, valid: None };
            let read = |c: &Option<&'a Column>| {
                let Some(c) = c else { return Ok(unused()) };
                let v = read_column(c, 0, *rows);
                Ok(match v.data {
                    Data::Texts(..) if listed => {
                        let some = self.opts.batch * MORSEL_BATCHES;
                        let list = |from: usize| (from..(from + some).min(*rows)).map(|i| v.data.shared(i));
                        let texts = self.one_after_another((0..*rows).step_by(some).map(list).collect());
                        Vector { data: Data::Str(texts), valid: v.valid }
                    }
                    _ if v.is_narrow() => self.spell_out(c, *rows)?,
                    _ => v,
                })
            };
            // Except for narrow numbers, and texts of which most are likely read more than once:
            // finding them through a list of references is faster.
            let texts = cols.iter().flatten().filter(|c| listed && matches!(c.data(), ColumnData::Utf8 { .. })).count();
            let narrow = cols.iter().flatten().filter(|c| read_column(c, 0, 0).is_narrow()).count();
            let held = self.memory.hold(texts * rows * size_of::<Cow<str>>() + narrow * rows * 8)?;
            return Ok((cols.iter().map(read).collect::<Result<_>>()?, held, *rows));
        }
        let parts = self.fold(&all, || self.collector(types))?;
        let count = parts.iter().map(|p| p.len).sum();
        let mut held = self.memory.nothing();
        let mut by_col: Vec<Vec<Gathered>> = types.iter().map(|_| vec![]).collect();
        for p in parts {
            by_col.iter_mut().zip(p.cols).for_each(|(c, g)| c.push(g));
            held.join(p.held);
        }
        let mut cols = vec![];
        for (pieces, t) in by_col.into_iter().zip(types) {
            // The pieces are freed once they are copied, except for the texts.
            let copied = if pieces.len() > 1 { pieces.iter().map(|p| p.bytes() - p.text).sum() } else { 0 };
            if copied > 0 {
                let flat: usize = pieces.iter().filter(|p| matches!(p.data, Data::Flat(..))).map(Gathered::bytes).sum();
                held.add(flat.max(count * Gathered::width(*t)))?;
            }
            cols.push(self.concat(pieces, count)?.finish(*t));
            held.sub(copied);
        }
        Ok((cols, held, count))
    }

    /// A whole column of narrow numbers with 8 bytes for each.
    fn spell_out(&self, c: &'a Column, rows: usize) -> Result<Vector<'a>> {
        let whole = read_column(c, 0, rows);
        macro_rules! decode {
            ($kind:ident, $zero:expr) => {{
                let mut out = vec![$zero; rows];
                let some = self.opts.batch * MORSEL_BATCHES;
                let job = |(i, to): (usize, &'_ mut [_])| {
                    for (j, to) in to.chunks_mut(self.opts.batch).enumerate() {
                        let v = read_column(c, i * some + j * self.opts.batch, to.len()).settle(to.len(), None, self.opts.simd);
                        let Data::$kind(from) = &v.data else { unreachable!("a column has one type") };
                        to.copy_from_slice(from);
                    }
                };
                let job = &job;
                self.run_all(out.chunks_mut(some).enumerate().map(|x| Box::new(move || job(x)) as Job).collect())?;
                Data::$kind(out.into())
            }};
        }
        let data = match whole.data {
            Data::NarrowI64(..) => decode!(I64, 0i64),
            Data::NarrowF64(..) => decode!(F64, 0f64),
            data => data,
        };
        Ok(Vector { data, valid: whole.valid })
    }

    /// Join the pieces of one column that the workers gathered.
    fn concat(&self, mut pieces: Vec<Gathered<'a>>, count: usize) -> Result<Gathered<'a>> {
        if pieces.len() == 1 {
            return Ok(pieces.remove(0));
        }
        let text = pieces.iter().map(|p| p.text).sum();
        let valid = if pieces.iter().all(|p| p.valid.is_empty()) {
            vec![]
        } else {
            let bits = |p: &Gathered| p.valid.iter().copied().chain(std::iter::repeat(true)).take(p.len).collect::<Vec<_>>();
            pieces.iter().flat_map(bits).collect()
        };
        macro_rules! copy {
            ($kind:ident, $zero:expr) => {{
                let mut out = vec![$zero; count];
                let mut rest = &mut out[..];
                let mut jobs: Vec<Job> = vec![];
                for p in &pieces {
                    let Data::$kind(from) = &p.data else { unreachable!("workers share one plan") };
                    let (to, more) = rest.split_at_mut(from.len());
                    rest = more;
                    jobs.push(Box::new(move || to.copy_from_slice(from)));
                }
                self.run_all(jobs)?;
                Data::$kind(out.into())
            }};
        }
        // Workers that saw no rows know no dictionary.
        let codes = pieces.iter().find_map(|p| if let Data::Dict(_, d) = p.data { Some(d) } else { None });
        let codes = codes.filter(|d| pieces.iter().all(|p| match p.data {
            Data::Dict(_, e) => std::ptr::eq(*d, e),
            _ => p.len == 0,
        }));
        if let Some(d) = codes {
            pieces.retain(|p| p.len > 0);
            let mut all = vec![0u32; count];
            let mut rest = &mut all[..];
            let mut jobs: Vec<Job> = vec![];
            for p in &pieces {
                let Data::Dict(from, _) = &p.data else { unreachable!("looked at all pieces") };
                let (to, more) = rest.split_at_mut(from.len());
                rest = more;
                jobs.push(Box::new(move || to.copy_from_slice(from)));
            }
            self.run_all(jobs)?;
            return Ok(Gathered { data: Data::Dict(all.into(), d), len: count, valid, text });
        }
        pieces.iter_mut().for_each(Gathered::spell_out);
        if pieces.iter().any(|p| matches!(p.data, Data::Flat(..))) {
            let mut all = Flat::default();
            for p in pieces {
                match &p.data {
                    Data::Flat(f, _) => all.extend(&f.offsets, &f.bytes),
                    d => (0..p.len).for_each(|i| all.push(d.text(i))),
                }
            }
            return Ok(Gathered { data: all.into(), len: count, valid, text: 0 });
        }
        let data = match &pieces[0].data {
            Data::I64(_) => copy!(I64, 0i64),
            Data::F64(_) => copy!(F64, 0f64),
            Data::Str(_) => {
                let text = |p: Gathered<'a>| match p.data { Data::Str(s) => s.into_iter(), _ => unreachable!("workers share one plan") };
                Data::Str(self.one_after_another(pieces.into_iter().map(text).collect()))
            }
            _ => Data::Unused,
        };
        Ok(Gathered { data, len: count, valid, text })
    }

    /// Put the values of lists into one. Several threads do it, since the memory is touched for the first time here.
    fn one_after_another<T: Send>(&self, lists: Vec<impl ExactSizeIterator<Item = T> + Send>) -> Vec<T> {
        let count = lists.iter().map(ExactSizeIterator::len).sum();
        let mut all = Vec::with_capacity(count);
        let mut rest = &mut all.spare_capacity_mut()[..count];
        let mut jobs = vec![];
        for from in lists {
            let (to, more) = rest.split_at_mut(from.len());
            rest = more;
            jobs.push((to, from));
        }
        let (jobs, written) = (Mutex::new(jobs), AtomicUsize::new(0));
        let left = || jobs.lock().unwrap_or_else(PoisonError::into_inner);
        // Nobody can cancel this, so all places get a value.
        let work = || {
            loop {
                let Some((to, from)) = left().pop() else { return };
                let done = to.iter_mut().zip(from).map(|(to, x)| _ = to.write(x)).count();
                written.fetch_add(done, Ordering::Relaxed);
            }
        };
        spread(self.workers(count), &|| !left().is_empty(), &work);
        assert_eq!(written.into_inner(), count, "a list was shorter than it said");
        // SAFETY: there is room for `count` values. Each of the first `count` places belongs to one list only, and so many
        // values were written in total, so each place has one. After a panic the values are merely not dropped.
        unsafe { all.set_len(count) };
        all
    }

    fn run_all(&self, jobs: Vec<Job>) -> Result<()> {
        let jobs = Mutex::new(jobs);
        let left = || jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let work = || {
            loop {
                self.cancel.check()?;
                let Some(job) = left().pop() else { return Ok(()) };
                job();
            }
        };
        spread(self.opts.threads, &|| !left().is_empty(), &work).into_iter().collect()
    }

    /// The table over the `side` that `input` yields. `probe_rows` is an upper bound, to
    /// judge which index pays.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build(
        &self,
        on: &[(usize, usize)],
        side: &'a Node,
        input: Vec<Pipeline<'a>>,
        read: &[bool],
        probe_rows: usize,
        probe_types: Vec<Option<DataType>>,
        build_types: Vec<Option<DataType>>,
        flipped: bool,
    ) -> Result<JoinTable<'a>> {
        let types = self.types(side)?;
        let gathered: Vec<_> = types.iter().zip(read).map(|(t, r)| r.then_some(*t)).collect();
        let rows = self.build_side(input, &gathered, probe_rows)?;
        let known = if let [(_, c)] = on { self.int_bounds(side, *c) } else { None };
        self.index(on, &gathered, rows, known, probe_rows, probe_types, build_types, flipped)
    }

    /// The table over some columns. `known` are bounds of the only key, if it is an integer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn index(
        &self,
        on: &[(usize, usize)],
        types: &[Option<DataType>],
        (cols, mut held, count): (Vec<Vector<'a>>, Held<'a>, usize),
        known: Option<(i64, i64)>,
        probe_rows: usize,
        probe_types: Vec<Option<DataType>>,
        build_types: Vec<Option<DataType>>,
        flipped: bool,
    ) -> Result<JoinTable<'a>> {
        if count >= u32::MAX as usize {
            return Err(Error::ResourceLimit("join build side exceeds 2^32 rows".into()));
        }
        held.add(if flipped { count } else { 0 })?;
        let probe_keys = on.iter().map(|(l, _)| *l).collect();
        let build_keys: Vec<usize> = on.iter().map(|(_, r)| *r).collect();
        let mut table = JoinTable {
            probe_keys,
            build_keys,
            probe_types,
            build_types,
            cols,
            index: JoinIndex::Dense { min: 0, first: vec![] },
            next: vec![],
            by_code: Mutex::default(),
            max_codes: (probe_rows / 4).min(1 << 18),
            unique: true,
            held,
            kind: JoinKind::Inner,
            condition: None,
            marks: flipped.then(|| atomics!(AtomicU8, count)),
            sets: vec![],
        };
        if on.len() == 1 && types[table.build_keys[0]] == Some(DataType::Int64) {
            let c = table.build_keys[0];
            let (min, range) = match known.map(|b| (b.0, range(b))) {
                Some((min, range)) if range <= 2 * count as i128 => (min, range),
                _ => self.key_range(&table.cols[c], count)?,
            };
            // Reordering moves every output column once and saves a lookup per probe.
            let moved = table.build_types.iter().flatten().count() * count;
            // Marks go by the place of the rows, and rows without a key count, too.
            let pays = !flipped && range <= 2 * count as i128 + 1024 && moved <= probe_rows + count;
            if pays && self.store_by_key(&mut table, count, min, range as usize)? {
                return Ok(table);
            }
            // An array is much faster to look into than a hash table, so many probes pay for
            // one with many gaps, as long as it does not leave the caches.
            let sparse = range <= (probe_rows / 8).min(MAX_SPARSE) as i128 && self.memory.has_plenty(4 * range as usize);
            if sparse || range <= 4 * count as i128 + 1024 {
                self.index_dense(&mut table, count, min, range as usize)?;
                if 4 * range as usize > CACHED {
                    self.add_set(&mut table, 0, count, (min, range), 4 * range as usize, probe_rows)?;
                }
                return Ok(table);
            }
            if let Some((ranks, held)) = self.ranks(&table.cols[c], count, (min, range))? {
                table.held.join(held);
                // It lies in the cache when it sorts out rows, so that pays nearly always.
                if probe_rows >= 4 * count {
                    table.sets.push((ranks.set.clone(), table.probe_keys[0]));
                }
                self.index_ranked(&mut table, count, ranks)?;
                return Ok(table);
            }
        }
        self.index_hash(&mut table, count)?;
        for (i, c) in table.build_keys.clone().into_iter().enumerate() {
            if types[c] == Some(DataType::Int64) {
                let bounds = self.key_range(&table.cols[c], count)?;
                self.add_set(&mut table, i, count, bounds, 16 * count, probe_rows)?;
            }
        }
        Ok(table)
    }

    /// Note the values of the `i`-th key if that pays. The index takes about so many `bytes`.
    fn add_set(&self, t: &mut JoinTable<'a>, i: usize, count: usize, bounds: (i64, i128), bytes: usize, probe_rows: usize) -> Result<()> {
        let set = self.keys_for(&t.cols[t.build_keys[i]], count, bounds, bytes, probe_rows)?;
        t.sets.extend(set.map(|s| (Arc::new(s), t.probe_keys[i])));
        Ok(())
    }

    /// Smallest key and the size of the range that all keys lie in.
    fn key_range(&self, keys: &Vector, count: usize) -> Result<(i64, i128)> {
        let (min, max) = (AtomicI64::new(i64::MAX), AtomicI64::new(i64::MIN));
        self.by_rows(count, |rows| {
            let (mut lo, mut hi) = (i64::MAX, i64::MIN);
            each_int(keys, rows, |_, k| (lo, hi) = (lo.min(k), hi.max(k)));
            min.fetch_min(lo, Ordering::Relaxed);
            max.fetch_max(hi, Ordering::Relaxed);
        })?;
        let (min, max) = (min.into_inner(), max.into_inner());
        Ok(if min > max { (0, 1) } else { (min, range((min, max))) })
    }

    /// Bring the output columns into key order. False, with nothing changed, if a key
    /// occurs twice, a column is not made of plain numbers or the memory is too small.
    fn store_by_key(&self, t: &mut JoinTable<'a>, count: usize, min: i64, range: usize) -> Result<bool> {
        let simple = |(v, t): (&Vector, &Option<DataType>)| {
            t.is_none() || v.valid.is_none() && matches!(v.data, Data::I64(_) | Data::F64(_))
        };
        if range >= u32::MAX as usize || !t.cols.iter().zip(&t.build_types).all(simple) {
            return Ok(false);
        }
        let Ok(mut held) = self.memory.hold(range * (1 + 8 * t.build_types.iter().flatten().count())) else {
            return Ok(false);
        };
        let alone = self.workers(count) == 1;
        let keys = &t.cols[t.build_keys[0]];
        let present = atomics!(AtomicU8, range);
        let new = |t: &Option<DataType>| if t.is_some() { atomics!(AtomicU64, range) } else { vec![] };
        let new: Vec<_> = t.build_types.iter().map(new).collect();
        let (twice, found) = (AtomicBool::new(false), AtomicUsize::new(0));
        self.by_rows(count, |rows| {
            if twice.load(Ordering::Relaxed) {
                return;
            }
            // Pairs of row and place.
            let mut to = Vec::with_capacity(rows.len());
            let mut again = 0;
            each_int(keys, rows, |i, k| {
                let at = (k as u64).wrapping_sub(min as u64) as usize;
                again |= swap!(present[at], 1, alone);
                to.push((i as u32, at as u32));
            });
            if again != 0 {
                return twice.store(true, Ordering::Relaxed);
            }
            found.fetch_add(to.len(), Ordering::Relaxed);
            for (new, old) in new.iter().zip(&t.cols).filter(|(n, _)| !n.is_empty()) {
                let put = |at: u32, x: u64| new[at as usize].store(x, Ordering::Relaxed);
                match &old.data {
                    Data::I64(d) => to.iter().for_each(|(i, at)| put(*at, d[*i as usize] as u64)),
                    Data::F64(d) => to.iter().for_each(|(i, at)| put(*at, d[*i as usize].to_bits())),
                    _ => unreachable!("checked above"),
                }
            }
        })?;
        if twice.into_inner() {
            return Ok(false);
        }
        let back = |(new, ty): (Vec<AtomicU64>, &Option<DataType>)| {
            let new = new.into_iter().map(AtomicU64::into_inner);
            let data = match ty {
                Some(DataType::Int64) => Data::I64(new.map(|x| x as i64).collect()),
                Some(_) => Data::F64(new.map(f64::from_bits).collect()),
                None => Data::Unused,
            };
            Vector { data, valid: None }
        };
        t.cols = new.into_iter().zip(&t.build_types).map(back).collect();
        let present = if found.into_inner() == range { vec![] } else { plain!(present) };
        held.sub(range - present.len());
        t.held = held;
        t.index = JoinIndex::Direct { min, rows: range, present };
        Ok(true)
    }

    fn index_dense(&self, t: &mut JoinTable<'a>, count: usize, min: i64, range: usize) -> Result<()> {
        let first = self.index_places(t, count, range, |k| (k as u64).wrapping_sub(min as u64) as usize)?;
        t.index = JoinIndex::Dense { min, first };
        Ok(())
    }

    fn index_ranked(&self, t: &mut JoinTable<'a>, count: usize, ranks: Ranks<'a>) -> Result<()> {
        let first = self.index_places(t, count, ranks.len(), |k| ranks.place(k).expect("the set has all keys"))?;
        t.index = JoinIndex::Ranked { ranks, first };
        Ok(())
    }

    /// The first row for each of `places`, and the chains of the others.
    fn index_places(&self, t: &mut JoinTable<'a>, count: usize, places: usize, place: impl Fn(i64) -> usize + Sync) -> Result<Vec<u32>> {
        let alone = self.workers(count) == 1;
        t.held.add(4 * (places + count))?;
        let (first, next) = (atomics!(AtomicU32, places), atomics!(AtomicU32, count));
        let twice = AtomicBool::new(false);
        self.by_rows(count, |rows| {
            let mut again = false;
            each_int(&t.cols[t.build_keys[0]], rows, |i, k| {
                let old = swap!(first[place(k)], i as u32 + 1, alone);
                if old != 0 {
                    next[i].store(old, Ordering::Relaxed);
                    again = true;
                }
            });
            twice.fetch_or(again, Ordering::Relaxed);
        })?;
        (t.next, t.unique) = (plain!(next), !twice.into_inner());
        Ok(plain!(first))
    }

    fn index_hash(&self, t: &mut JoinTable<'a>, count: usize) -> Result<()> {
        let alone = self.workers(count) == 1;
        // At most half full, so that searches are short and always end.
        let size = (2 * count).next_power_of_two().max(2);
        t.held.add(8 * size + 4 * count)?;
        let (slots, next) = (atomics!(AtomicU64, size), atomics!(AtomicU32, count));
        let (twice, hash) = (AtomicBool::new(false), IntHash::new());
        self.by_rows(count, |rows| {
            let (mut again, mut hashed) = (false, vec![]);
            for start in rows.clone().step_by(BATCH) {
                let piece = start..(start + BATCH).min(rows.end);
                hash_rows(&t.cols, &t.build_keys, &hash, piece, &mut hashed);
                // Load all slots first: these loads overlap, those between the
                // unpredictable branches below would not.
                let warm = hashed.iter().fold(0, |x, (_, h)| x ^ slots[home(*h, size)].load(Ordering::Relaxed));
                std::hint::black_box(warm);
                for (i, h) in &hashed {
                    again |= insert(&slots, *h, *i, &next, alone, |row| {
                        t.build_keys.iter().all(|c| same_cell(&t.cols[*c], *i as usize, &t.cols[*c], row))
                    });
                }
            }
            twice.fetch_or(again, Ordering::Relaxed);
        })?;
        t.index = JoinIndex::Hash { slots: plain!(slots), hash };
        (t.next, t.unique) = (plain!(next), !twice.into_inner());
        Ok(())
    }
}

/// Make `row` the first of its key; true if the key was there already. `same` compares
/// its key with that of another row. A slot never changes its key once it has one.
#[inline]
fn insert(slots: &[AtomicU64], h: u64, row: u32, next: &[AtomicU32], alone: bool, same: impl Fn(usize) -> bool) -> bool {
    let new = (h & LOW) << 32 | (u64::from(row) + 1);
    let mut at = home(h, slots.len());
    let mut old = slots[at].load(Ordering::Relaxed);
    loop {
        let equal = old != 0 && old >> 32 == h & LOW && same(old as u32 as usize - 1);
        if old != 0 && !equal {
            at = (at + 1) & (slots.len() - 1);
            old = slots[at].load(Ordering::Relaxed);
            continue;
        }
        if equal {
            next[row as usize].store(old as u32, Ordering::Relaxed);
        }
        if alone {
            slots[at].store(new, Ordering::Relaxed);
            return equal;
        }
        match slots[at].compare_exchange_weak(old, new, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return equal,
            Err(now) => old = now,
        }
    }
}

/// Number of integers from the first to the second bound.
pub(super) fn range((min, max): (i64, i64)) -> i128 {
    max as i128 - min as i128 + 1
}

#[cfg(test)]
mod tests {
    use crate::{Backend, Limits, VectorOptions, execute};
    use jssdb_jqir::{AggFunc, build::*, validate};
    use jssdb_storage::{Database, Table};
    use jssdb_types::{DataType, Field, Value};

    /// `LOW` is one bit here, so half of all occupied slots look like a match.
    #[test]
    fn keys_with_equal_half_hashes_are_told_apart() {
        const N: i64 = 20_000;
        let table = |name: &str, factor: i64| {
            let fields = vec![Field::new(format!("{name}k"), DataType::Int64, false), Field::new(format!("{name}v"), DataType::Int64, false)];
            let row = |i: i64| vec![Value::Int64((i * factor % N) << 30), Value::Int64(i * factor % N)];
            Table::from_rows(fields, &(0..N).map(row).collect::<Vec<_>>()).unwrap()
        };
        let mut db = Database::default();
        db.insert("t", table("t", 7));
        db.insert("u", table("u", 11));
        // Both the keys and the values must agree; a third of the build side is missing.
        let right = scan("u", &[0, 1]).filter(cmp(jssdb_jqir::CmpOp::Ge, col(1), int(N / 3)));
        let same = agg("same", AggFunc::Count, None);
        let joined = scan("t", &[0, 1]).join(right, &[(0, 0)]);
        for (equal, want) in [(jssdb_jqir::CmpOp::Eq, N - N / 3), (jssdb_jqir::CmpOp::Ne, 0)] {
            let p = joined.clone().filter(cmp(equal, col(1), col(3))).aggregate(vec![], vec![same.clone()]);
            let p = validate(p.into_plan(&db), &db).unwrap();
            for threads in [1, 8] {
                let o = VectorOptions::default().with_batch(64).with_threads(threads);
                let got = execute(&p, &db, Backend::Vectorized(o), Limits::default()).unwrap();
                assert_eq!(got.rows, [[Value::Int64(want)]]);
            }
        }
    }
}
