//! Grouping. Keys become one integer where `Packing` can do that; other keys are kept
//! as columns and found through their hash.
//!
//! Workers group locally, or scatter rows by key if there are many groups. Then
//! partitions of the keys are finished independently of each other.

use super::few::Few;
use super::join::{gather, same_cell};
use super::pack::{Packing, Seen};
use super::states::GroupState;
use super::*;
use std::hash::BuildHasher;
use std::sync::{Arc, LazyLock};

impl<'a> Exec<'a> {
    pub(super) fn aggregate(
        &self,
        node: &Node,
        keys: &'a [(String, Expr)],
        aggs: &'a [Aggregate],
        input: &'a Node,
    ) -> Result<Vec<Chunk<'a>>> {
        let (shape, p) = self.shape(node, keys, aggs, input)?;
        let Shape { types, key_types, arg_types, packing, .. } = &shape;
        if keys.is_empty() {
            let simd = self.opts.simd;
            let mut parts = self.fold(&p, || Totals::new(&shape, simd, self.cancel, self.memory))?.into_iter();
            let mut total = parts.next().expect("at least one worker");
            parts.for_each(|p| total.merge(p));
            let one = |(v, t): (Value, &DataType)| from_values(*t, std::iter::once(v));
            let cols = total.finish()?.into_iter().zip(types).map(one).collect::<Result<_>>()?;
            return Ok(vec![Chunk { len: 1, cols, _held: Held::default() }]);
        }
        // Direct indexing pays when the slots fit in cache, or when there are
        // enough rows per slot to repay clearing the array.
        let input_rows = self.input_rows(&p);
        let range = packing.as_ref().map_or(u64::MAX, |p| p.size);
        let bounds = (0, range as i64 - 1);
        let (threads, small) = (self.opts.threads, range <= 1 << 16 || range <= 1 << 18 && range * 16 <= input_rows as u64);
        // Partitions that fit in cache once they are grouped.
        let partitions = |entries: usize| (4 * threads).max(entries >> 16).min(MAX_PARTITIONS);
        let router = if !small && threads > 1 && range <= 4 * input_rows as u64 {
            Router::range(bounds, partitions(range as usize))
        } else {
            Router::Hash { partitions: partitions(input_rows) }
        };
        let new = |dense| shape.groups(dense);
        let local = (small || threads == 1 && range <= input_rows as u64).then_some(bounds);
        // Scattering all rows would take more than it may, see `consume`.
        let width: usize = key_types.iter().chain(arg_types).map(|t| Gathered::width(*t)).sum();
        let too_many = matches!(router, Router::Hash { .. }) && input_rows.saturating_mul(width) > self.memory.limit() / 2;
        let mut parts = self.fold(&p, || Spread {
            groups: new(local),
            full: vec![],
            shape: &shape,
            few: packing.as_ref().filter(|_| local.is_some()).and_then(|p| Few::new(p.size, aggs, arg_types)),
            seen: 0,
            adaptive: threads > 1 && !small,
            scattering: matches!(router, Router::Range { .. }),
            router,
            types: key_types.iter().chain(arg_types).copied().collect(),
            parts: vec![],
            lists: vec![],
            hashes: vec![],
            memory: self.memory,
            held: self.memory.nothing(),
            expected: input_rows / threads / router.partitions() * 9 / 8,
            check_at: if too_many && !self.persist { input_rows / threads / 8 } else { usize::MAX },
            judged: self.persist,
            // Each worker may find every group, and arrays are up to twice as large as needed.
            most_groups: self.memory.limit() / (shape.width() * threads * 3 / 2),
            input_rows,
            passed: 0,
            range,
        })?;
        for p in &mut parts {
            if let Some(mut few) = p.few.take() {
                few.drain(&mut p.groups, 0);
                p.groups.count()?;
            }
        }
        if parts.len() == 1 && parts[0].parts.is_empty() && parts[0].full.is_empty() {
            return Ok(vec![parts.remove(0).groups.finish(types)?]);
        }
        let in_runs = parts.iter().any(|p| !p.full.is_empty());
        let mut tables = vec![];
        for p in &mut parts {
            tables.append(&mut p.full);
            tables.push(std::mem::replace(&mut p.groups, new(None)));
        }
        let parts_keys: Vec<Vec<Vector>> = tables.iter_mut().map(|g| g.take_cells(key_types)).collect();
        if shape.keeps_values() {
            let (next, ready) = (AtomicUsize::new(0), tables.iter_mut().map(Mutex::new).collect::<Vec<_>>());
            parallel(ready.len().min(threads), |_| {
                while let Some(g) = ready.get(next.fetch_add(1, Ordering::Relaxed)) {
                    g.lock().unwrap_or_else(PoisonError::into_inner).settle()?;
                }
                Ok(())
            })?;
        } else {
            tables.iter_mut().try_for_each(Groups::settle)?;
        }
        // Merge by key partition, so that workers never touch the same group.
        let found: usize = tables.iter().map(Groups::len).sum();
        let scattered = parts.iter().any(|p| !p.parts.is_empty());
        let router = if scattered || found >= MIN_PARALLEL_MERGE || shape.keeps_values() {
            router
        } else {
            Router::Hash { partitions: 1 }
        };
        let n = router.partitions();
        let mut rows: Vec<Vec<(Vec<Gathered>, Held)>> = (0..n).map(|_| vec![]).collect();
        for p in &mut parts {
            for (cols, r) in p.parts.drain(..).zip(&mut rows) {
                let held = p.held.split(cols.iter().map(Gathered::bytes).sum());
                r.push((cols, held));
            }
        }
        let rows: Vec<_> = rows.into_iter().map(std::sync::Mutex::new).collect();
        let workers = threads.min(n);
        let _routes = self.memory.hold(found * 4)?;
        let routes = parallel(workers, |w| {
            tables.iter().skip(w).step_by(workers).map(|t| t.route(router)).collect::<Result<Vec<_>>>()
        })?;
        let next = AtomicUsize::new(0);
        let work = || {
            let mut out = Vec::new();
            loop {
                let part = next.fetch_add(1, Ordering::Relaxed);
                if part >= n {
                    return Ok(out);
                }
                let mut g = new(router.bounds(part));
                if in_runs {
                    // Hardly any group is in two tables.
                    g.expect(routes.iter().flatten().map(|r| r[part].len()).sum());
                }
                for (i, (t, k)) in tables.iter().zip(&parts_keys).enumerate() {
                    g.merge(t, k, &routes[i % workers][i / workers][part])?;
                }
                let mine = std::mem::take(&mut *rows[part].lock().expect("no worker panicked"));
                g.expect(mine.iter().map(|(cols, _)| cols[0].len).sum());
                for (cols, _held) in mine {
                    g.absorb(cols, key_types, arg_types, self.opts.batch)?;
                }
                out.push(g.finish(types)?);
            }
        };
        let done = spread(workers, &|| next.load(Ordering::Relaxed) < n, &work);
        Ok(done.into_iter().collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
    }
}

/// How many columns an aggregate has among the arguments. COUNT(*) has an empty one.
fn places(a: &Aggregate) -> usize {
    1 + usize::from(a.by.is_some())
}

/// The arguments of all aggregates one after the other, `None` for COUNT(*).
fn args(aggs: &[Aggregate]) -> impl Iterator<Item = Option<&Expr>> {
    aggs.iter().flat_map(|a| std::iter::once(a.arg.as_ref()).chain(a.by.iter().map(Some)))
}

/// What an aggregate groups and computes.
pub(super) struct Shape<'a> {
    keys: &'a [(String, Expr)],
    pub(super) aggs: &'a [Aggregate],
    /// Of the output.
    pub(super) types: Vec<DataType>,
    /// Packed keys are one integer key.
    pub(super) key_types: Vec<Option<DataType>>,
    /// Of all aggregates one after the other, `None` for COUNT(*).
    pub(super) arg_types: Vec<Option<DataType>>,
    packing: Option<Arc<Packing<'a>>>,
    simd: SimdLevel,
    cancel: &'a Cancel,
    pub(super) memory: &'a Memory,
}

impl<'a> Shape<'a> {
    pub(super) fn integers(&self) -> bool {
        self.key_types == [Some(DataType::Int64)]
    }

    /// Each aggregate with the types of its arguments.
    pub(super) fn states(&self) -> impl Iterator<Item = (&'a Aggregate, &[Option<DataType>])> {
        let mut left = &self.arg_types[..];
        self.aggs.iter().map(move |a| {
            let (own, rest) = left.split_at(places(a));
            left = rest;
            (a, own)
        })
    }

    /// Whether the work left at the end grows with the rows and not only with the groups.
    fn keeps_values(&self) -> bool {
        self.aggs.iter().any(|a| matches!(a.func, AggFunc::Quantile(_)))
    }

    /// No groups yet. With bounds of the only key, they are found by indexing.
    pub(super) fn groups(&self, dense: Option<(i64, i64)>) -> Groups<'a> {
        let store = match dense {
            Some((min, max)) => Store::dense(min, max),
            None if self.integers() => Store::Ints { index: Slots::new(), keys: Ints::default() },
            None => Store::Cells { index: Slots::new(), hashes: vec![], keys: self.key_types.iter().map(|t| Gathered::new(*t)).collect() },
        };
        let states = self.states().map(|(a, t)| GroupState::new(a, t, self.simd)).collect();
        Groups {
            key_exprs: self.keys, aggs: self.aggs, packing: self.packing.clone(), simd: self.simd, cancel: self.cancel, store,
            held: self.memory.nothing(), states, ids: vec![], seen: vec![], repeated: 0, in_runs: false, hashes: vec![],
        }
    }

    /// About what a group takes, without texts.
    pub(super) fn width(&self) -> usize {
        let keys: usize = self.key_types.iter().map(|t| Gathered::width(*t)).sum();
        let states = self.states().map(|(a, t)| GroupState::width(a, t));
        // The index is between a third and two thirds full.
        keys + 24 + states.sum::<usize>()
    }
}

impl<'a> Exec<'a> {
    /// Prepare an aggregate and its input.
    pub(super) fn shape(&self, node: &Node, keys: &'a [(String, Expr)], aggs: &'a [Aggregate], input: &'a Node) -> Result<(Shape<'a>, Vec<Pipeline<'a>>)> {
        let schema = self.schema(input)?;
        let mut used = vec![false; schema.fields.len()];
        keys.iter().for_each(|(_, e)| mark(e, &mut used));
        aggs.iter().flat_map(|a| a.args()).for_each(|e| mark(e, &mut used));
        let p = self.pipelines(input, &used)?;
        let types = self.types(node)?;
        let packing = if keys.is_empty() { None } else { Packing::new(keys, &types, input, self) };
        let arg_types = args(aggs).map(|e| e.map(|e| expr_field(e, &schema)).transpose());
        let arg_types = arg_types.map(|t| Ok(t?.map(|t| t.0))).collect::<Result<_>>()?;
        let key_types = types[..keys.len()].iter().map(|t| Some(*t)).collect();
        let key_types = if packing.is_some() { vec![Some(DataType::Int64)] } else { key_types };
        let (simd, cancel, memory) = (self.opts.simd, self.cancel, self.memory);
        Ok((Shape { keys, aggs, types, key_types, arg_types, packing: packing.map(Arc::new), simd, cancel, memory }, p))
    }
}

/// Fewer groups than this merge faster on one thread than on several.
const MIN_PARALLEL_MERGE: usize = 20_000;
/// More would make scattering slow: each partition is written to in turn.
const MAX_PARTITIONS: usize = 128;

/// The same on every worker, unlike the hashes of their tables.
pub(super) const SHARED: IntHash = IntHash(0x2545_f491_4f6c_dd1d);
/// For keys that are columns, the same for all tables of this process. Nobody can choose keys that all collide.
pub(super) static CELLS: LazyLock<IntHash> = LazyLock::new(IntHash::new);

/// Finds a group by the hash of its key. Open addressing; a slot holds the high half of
/// the hash, which also decides where to look first, and the group id plus one.
struct Slots {
    slots: Vec<u64>,
    used: usize,
    hash: IntHash,
}

/// The part of a hash that a slot keeps. Unit tests drop most of it, so that different
/// keys often look alike.
const KEPT: u64 = if cfg!(test) { 0x7 << 61 } else { (u32::MAX as u64) << 32 };

impl Slots {
    fn new() -> Self {
        Slots { slots: vec![0; 64], used: 0, hash: IntHash::new() }
    }

    /// Groups that fit while a third of the slots stays free, so that searches are short.
    fn capacity(&self) -> usize {
        self.slots.len() / 3 * 2
    }

    fn size_for(groups: usize) -> usize {
        (groups + groups / 2 + 3).next_power_of_two()
    }

    /// The group with this hash for which `same` holds, or else `fresh`, which is added.
    #[inline]
    fn locate(&mut self, h: u64, fresh: u32, mut same: impl FnMut(u32) -> bool) -> u32 {
        let h = h & KEPT;
        let mask = self.slots.len() - 1;
        let mut at = (h >> (64 - self.slots.len().trailing_zeros())) as usize;
        loop {
            let slot = self.slots[at];
            if slot as u32 == 0 {
                self.slots[at] = h | (u64::from(fresh) + 1);
                self.used += 1;
                if self.used >= self.capacity() {
                    self.grow(2 * self.slots.len());
                }
                return fresh;
            }
            let id = slot as u32 - 1;
            if slot & !LOW_HALF == h && same(id) {
                return id;
            }
            at = (at + 1) & mask;
        }
    }

    #[cold]
    fn grow(&mut self, size: usize) {
        let old = std::mem::replace(&mut self.slots, written(size));
        for slot in old.into_iter().filter(|s| *s != 0) {
            let mut at = (slot >> (64 - size.trailing_zeros())) as usize;
            while self.slots[at] != 0 {
                at = (at + 1) & (size - 1);
            }
            self.slots[at] = slot;
        }
    }
}

/// Zeros in memory that has been written. Most of it would be read before that otherwise, and then the system
/// first lends each page to the thread and interrupts all others when it is written.
fn written(len: usize) -> Vec<u64> {
    let mut out = Vec::with_capacity(len);
    // So that the compiler does not ask the system for zeros instead.
    std::hint::black_box(&mut out).resize(len, 0);
    out
}

const LOW_HALF: u64 = u32::MAX as u64;

/// Integer keys in the order of their groups. NULL has a zero here.
#[derive(Default)]
struct Ints {
    keys: Vec<i64>,
    /// The group of NULL.
    null: Option<u32>,
}

impl Ints {
    fn get(&self, g: usize) -> Option<i64> {
        (self.null != Some(g as u32)).then(|| self.keys[g])
    }
}

/// The keys of the groups and how to find them.
enum Store<'a> {
    /// Slot `key - min` holds the group id plus one; 0 is empty.
    Dense { min: i64, slots: Vec<u32>, keys: Ints },
    Ints { index: Slots, keys: Ints },
    /// With the hash of each key by `CELLS`, so that groups can be merged without reading their keys again.
    Cells { index: Slots, hashes: Vec<u64>, keys: Vec<Gathered<'a>> },
}

impl Store<'_> {
    fn dense(min: i64, max: i64) -> Self {
        let slots = vec![0; (max as i128 - min as i128) as usize + 1];
        Store::Dense { min, slots, keys: Ints::default() }
    }
}

/// Call `f` with row and key of each live row.
#[inline(always)]
pub(super) fn each_key(v: &Vector, live: &[u64], mut f: impl FnMut(usize, Option<i64>)) {
    match v {
        Vector { data: Data::I64(d), valid: None } => k::for_each_set(live, |i| f(i, Some(d[i]))),
        v => k::for_each_set(live, |i| f(i, int_at(v, i))),
    }
}

/// Hash the keys of the live rows. Equal keys, of which NULL is one, have equal hashes.
pub(super) fn hash_cells(keys: &[Vector], len: usize, live: &[u64], hash: &IntHash, out: &mut Vec<u64>) {
    use std::hash::Hasher;
    out.clear();
    out.resize(len, hash.0);
    for v in keys {
        let valid = active(live, &v.valid);
        macro_rules! feed {
            (|$h:ident, $i:ident| $e:expr) => {
                k::for_each_set(&valid, |$i| {
                    let mut $h = IntHasher(out[$i]);
                    $e;
                    out[$i] = $h.finish();
                })
            };
        }
        match &v.data {
            Data::I64(d) => feed!(|h, i| h.write_i64(d[i])),
            Data::ConstI64(c) => feed!(|h, i| h.write_i64(*c)),
            Data::F64(d) => feed!(|h, i| h.write_u64(canonical_f64(d[i]).to_bits())),
            Data::ConstF64(c) => feed!(|h, i| h.write_u64(canonical_f64(*c).to_bits())),
            Data::Bool(b) => feed!(|h, i| h.write_u64(u64::from(get_bit(b, i)))),
            d => feed!(|h, i| h.write(d.text(i).as_bytes())),
        }
        if v.valid.is_some() {
            // Without this, (NULL, 1) and (1, NULL) would always collide.
            let missing = zip(live, &valid, |l, v| l & !v);
            k::for_each_set(&missing, |i| out[i] = out[i].rotate_left(23) ^ 0x9e37_79b9_7f4a_7c15);
        }
    }
}

fn pick<'a>(v: &Vector<'a>, rows: &[u32]) -> Vector<'a> {
    let ty = match v.data {
        Data::I64(_) | Data::ConstI64(_) => DataType::Int64,
        Data::F64(_) | Data::ConstF64(_) => DataType::Float64,
        Data::Bool(_) => DataType::Bool,
        _ => DataType::Utf8,
    };
    gather(v, Some(ty), rows)
}

/// Whether two rows have the same key.
#[inline]
fn same_key(a: &[Vector], i: usize, b: &[Vector], j: usize) -> bool {
    let null = |v: &Vector, i: usize| v.valid.as_ref().is_some_and(|b| !get_bit(b, i));
    a.iter().zip(b).all(|(a, b)| match (null(a, i), null(b, j)) {
        (false, false) => same_cell(a, i, b, j),
        (x, y) => x == y,
    })
}

/// The live rows whose key differs from that of the live row before.
fn heads(keys: &[Vector], len: usize, live: &[u64]) -> Vec<u64> {
    let mut out = vec![0; len.div_ceil(64)];
    let mut last = usize::MAX;
    k::for_each_set(live, |i| {
        let same = last != usize::MAX
            && match keys {
                [Vector { data: Data::Texts(at, text), valid: None }] => {
                    let bytes = |i: usize| &text.as_bytes()[at[i]..at[i + 1]];
                    same_bytes(bytes(last), bytes(i))
                }
                _ => same_key(keys, i, keys, last),
            };
        out[i / 64] |= u64::from(!same) << (i % 64);
        last = i;
    });
    out
}

/// Equality without a call for texts of 8 to 16 bytes, such as most numbers of documents.
#[inline]
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    match (a.first_chunk::<8>(), a.last_chunk::<8>(), b.first_chunk::<8>(), b.last_chunk::<8>()) {
        (Some(a0), Some(a1), Some(b0), Some(b1)) if a.len() <= 16 => a.len() == b.len() && a0 == b0 && a1 == b1,
        _ => a == b,
    }
}

/// The hash for one table of a hash that is the same for all.
#[inline]
fn mixed(own: u64, hash: u64) -> u64 {
    use std::hash::Hasher;
    let mut h = IntHasher(own);
    h.write_u64(hash);
    h.finish()
}

impl Gathered<'_> {
    /// Whether the key cell in row `g` equals that in row `i` of `v`.
    #[inline]
    fn holds(&self, g: usize, v: &Vector, i: usize) -> bool {
        let (mine, other) = (self.valid.get(g) == Some(&false), v.valid.as_ref().is_some_and(|b| !get_bit(b, i)));
        if mine || other {
            return mine == other;
        }
        let same = |x: f64, y: f64| canonical_f64(x).to_bits() == canonical_f64(y).to_bits();
        match (&self.data, &v.data) {
            (Data::I64(a), Data::I64(b)) => a[g] == b[i],
            (Data::I64(a), Data::ConstI64(b)) => a[g] == *b,
            (Data::I64(a), Data::Bool(b)) => (a[g] != 0) == get_bit(b, i),
            (Data::F64(a), Data::F64(b)) => same(a[g], b[i]),
            (Data::F64(a), Data::ConstF64(b)) => same(a[g], *b),
            (Data::Dict(a, d), Data::Dict(b, e)) if std::ptr::eq(*d, *e) => a[g] == b[i],
            (a, b) => a.text(g) == b.text(i),
        }
    }
}

pub(super) struct Groups<'a> {
    key_exprs: &'a [(String, Expr)],
    aggs: &'a [Aggregate],
    /// How the one key in `store` was made of `key_exprs`.
    packing: Option<Arc<Packing<'a>>>,
    pub(super) simd: SimdLevel,
    cancel: &'a Cancel,
    store: Store<'a>,
    pub(super) held: Held<'a>,
    pub(super) states: Vec<GroupState>,
    ids: Vec<u32>,
    seen: Vec<Seen<'a>>,
    /// Rows with the key of the row before. Only counted if keys are columns.
    repeated: usize,
    /// Whether many rows had the key of the row before lately.
    in_runs: bool,
    hashes: Vec<u64>,
}

impl<'a> Groups<'a> {
    /// Needed before sums are read.
    pub(super) fn settle(&mut self) -> Result<()> {
        self.states.iter_mut().try_for_each(|s| s.settle(&mut self.held, self.cancel))
    }

    pub(super) fn len(&self) -> usize {
        match &self.store {
            Store::Dense { keys, .. } | Store::Ints { keys, .. } => keys.keys.len(),
            Store::Cells { keys, .. } => keys[0].len,
        }
    }

    /// Before up to `more` new groups: grow what is full. Small tables just grow, so that
    /// a query with few groups keeps small arrays.
    fn reserve(&mut self, more: usize) -> Result<()> {
        let len = self.len();
        if len < BATCH {
            return Ok(());
        }
        if let Store::Ints { index, .. } | Store::Cells { index, .. } = &mut self.store
            && index.capacity() <= len + more
        {
            let (old, new) = (index.slots.len(), Slots::size_for(len + more).max(2 * index.slots.len()));
            self.held.add(8 * new)?;
            index.grow(new);
            self.held.sub(8 * old);
        }
        match &mut self.store {
            Store::Dense { keys, .. } | Store::Ints { keys, .. } => reserve(&mut keys.keys, more, &mut self.held)?,
            Store::Cells { keys, hashes, .. } => {
                reserve(hashes, more, &mut self.held)?;
                keys.iter_mut().try_for_each(|k| k.reserve(more, &mut self.held))?;
            }
        }
        self.states.iter_mut().try_for_each(|s| s.reserve(more, &mut self.held))
    }

    /// Count what the groups hold by now.
    fn count(&mut self) -> Result<()> {
        let store = match &self.store {
            Store::Dense { slots, keys, .. } => 4 * slots.capacity() + 8 * keys.keys.capacity(),
            Store::Ints { index, keys } => 8 * index.slots.capacity() + 8 * keys.keys.capacity(),
            Store::Cells { index, hashes, keys } => 8 * (index.slots.capacity() + hashes.capacity()) + keys.iter().map(Gathered::bytes).sum::<usize>(),
        };
        let states: usize = self.states.iter().map(GroupState::bytes).sum();
        self.held.set(store + states)
    }

    /// The group of an integer key. The caller adds the states of new groups.
    #[inline]
    fn locate_int(&mut self, key: Option<i64>) -> u32 {
        let (Store::Dense { keys, .. } | Store::Ints { keys, .. }) = &mut self.store else { unreachable!("integer keys") };
        let fresh = keys.keys.len() as u32;
        let Some(key) = key else {
            if keys.null.is_none() {
                keys.null = Some(fresh);
                keys.keys.push(0);
            }
            return keys.null.unwrap_or(fresh);
        };
        let id = match &mut self.store {
            Store::Dense { min, slots, .. } => {
                let slot = &mut slots[(key as u64).wrapping_sub(*min as u64) as usize];
                if *slot == 0 {
                    *slot = fresh + 1;
                }
                *slot - 1
            }
            Store::Ints { index, keys } => {
                let null = keys.null;
                index.locate(index.hash.hash_one(key), fresh, |id| keys.keys[id as usize] == key && null != Some(id))
            }
            Store::Cells { .. } => unreachable!("integer keys"),
        };
        if id == fresh {
            let (Store::Dense { keys, .. } | Store::Ints { keys, .. }) = &mut self.store else { unreachable!("integer keys") };
            keys.keys.push(key);
        }
        id
    }

    /// Set the group of each live row in `ids`, which has room for all rows. `known` are the hashes of cells, if there are any.
    fn locate(&mut self, kv: &[Vector<'a>], live: &[u64], known: Option<&[u64]>, ids: &mut [u32]) {
        let before = self.len();
        if let Store::Cells { index, hashes: kept, keys } = &mut self.store {
            // Comparing with the row before takes less than a hash.
            let heads = if self.in_runs && known.is_none() { Some(heads(kv, ids.len(), live)) } else { None };
            let hashes = match known {
                Some(h) => h,
                None => {
                    hash_cells(kv, ids.len(), heads.as_deref().unwrap_or(live), &CELLS, &mut self.hashes);
                    &self.hashes
                }
            };
            // Another one in each table, because keys of one partition have similar hashes.
            let own = index.hash.0;
            // Keys of new groups are stored at the end, all at once.
            let mut fresh: Vec<u32> = vec![];
            // Rows of one group often follow each other, as those of a document do.
            let (mut last, mut repeated) = (usize::MAX, 0);
            k::for_each_set(live, |i| {
                let same = match &heads {
                    Some(heads) => !get_bit(heads, i),
                    None => last != usize::MAX && hashes[last] == hashes[i] && same_key(kv, i, kv, last),
                };
                if same {
                    ids[i] = ids[last];
                    repeated += 1;
                    last = i;
                    return;
                }
                last = i;
                let next = (before + fresh.len()) as u32;
                ids[i] = index.locate(mixed(own, hashes[i]), next, |id| match (id as usize).checked_sub(before) {
                    None => keys.iter().zip(kv).all(|(k, v)| k.holds(id as usize, v, i)),
                    Some(new) => same_key(kv, i, kv, fresh[new] as usize),
                });
                if ids[i] == next {
                    fresh.push(i as u32);
                }
            });
            self.repeated += repeated;
            self.in_runs = known.is_none() && repeated * 4 > ids.len();
            if !fresh.is_empty() {
                kept.extend(fresh.iter().map(|i| hashes[*i as usize]));
                keys.iter_mut().zip(kv).for_each(|(k, v)| k.append(v, &fresh));
            }
        } else if let (Store::Dense { min, slots, keys }, Vector { data: Data::I64(d), valid: None }) = (&mut self.store, &kv[0]) {
            let d = &d[..ids.len()];
            k::for_each_set(live, |i| {
                let slot = &mut slots[(d[i] as u64).wrapping_sub(*min as u64) as usize];
                if *slot == 0 {
                    keys.keys.push(d[i]);
                    *slot = keys.keys.len() as u32;
                }
                ids[i] = *slot - 1;
            });
        } else {
            each_key(&kv[0], live, |i, key| ids[i] = self.locate_int(key));
        }
        self.add_states(before);
    }

    /// The group of a packed key.
    pub(super) fn few_id(&mut self, key: usize) -> usize {
        let before = self.len();
        let id = self.locate_int(Some(key as i64));
        self.add_states(before);
        id as usize
    }

    /// Add rows with packed `keys` to one aggregate. `place` says where in `v` each is, if it has a value.
    pub(super) fn add_few(&mut self, a: usize, v: &Vector<'a>, place: &dyn Fn(usize) -> Option<usize>, keys: &[u16]) {
        let places: Vec<_> = keys.iter().enumerate().filter_map(|(at, key)| Some((place(at)?, *key))).collect();
        let rows: Vec<u32> = places.iter().map(|(i, _)| *i as u32).collect();
        let ids: Vec<u32> = places.iter().map(|(_, key)| self.few_id(usize::from(*key)) as u32).collect();
        let ty = if matches!(self.states[a], GroupState::SumFloat(_)) { DataType::Float64 } else { DataType::Int64 };
        self.states[a].update(&[Some(gather(v, Some(ty), &rows))], &ones(ids.len()), &ids).expect("only sums of long decimals can fail");
    }

    fn add_states(&mut self, before: usize) {
        for _ in before..self.len() {
            self.states.iter_mut().for_each(GroupState::push);
        }
    }

    /// Take the keys out if they are columns, to look up many at once. Their memory
    /// stays counted.
    pub(super) fn take_cells(&mut self, types: &[Option<DataType>]) -> Vec<Vector<'a>> {
        let Store::Cells { keys, .. } = &mut self.store else { return vec![] };
        let one = |(k, t): (&mut Gathered<'a>, &Option<DataType>)| {
            // The length still tells the number of groups.
            let left = Gathered { len: k.len, ..Gathered::new(None) };
            std::mem::replace(k, left).finish(*t)
        };
        keys.iter_mut().zip(types).map(one).collect()
    }

    /// Group ids by partition. Equal keys land in equal partitions everywhere.
    pub(super) fn route(&self, router: Router) -> Result<Vec<Vec<u32>>> {
        let mut out = vec![Vec::new(); router.partitions()];
        for g in 0..self.len() {
            self.cancel.check_at(g)?;
            let part = match &self.store {
                Store::Dense { keys, .. } | Store::Ints { keys, .. } => router.int(keys.get(g)),
                Store::Cells { hashes, .. } => router.hashed(hashes[g]),
            };
            out[part].push(g as u32);
        }
        Ok(out)
    }

    /// Fold the listed groups of another worker into this table. `cells` are its keys if
    /// they were taken out.
    pub(super) fn merge(&mut self, other: &Self, cells: &[Vector<'a>], groups: &[u32]) -> Result<()> {
        let mut ids = vec![];
        for some in groups.chunks(BATCH) {
            self.cancel.check()?;
            self.count()?;
            self.reserve(some.len())?;
            ids.clear();
            match &other.store {
                Store::Dense { keys, .. } | Store::Ints { keys, .. } => {
                    let before = self.len();
                    ids.extend(some.iter().map(|g| self.locate_int(keys.get(*g as usize))));
                    self.add_states(before);
                }
                Store::Cells { hashes, .. } => {
                    ids.resize(some.len(), 0);
                    let hashes: Vec<_> = some.iter().map(|g| hashes[*g as usize]).collect();
                    let part: Vec<_> = cells.iter().map(|v| pick(v, some)).collect();
                    self.locate(&part, &ones(some.len()), Some(&hashes), &mut ids);
                }
            }
            for (s, o) in self.states.iter_mut().zip(&other.states) {
                ids.iter().zip(some).for_each(|(id, g)| s.merge(*id as usize, o, *g as usize));
            }
        }
        self.count()
    }

    pub(super) fn finish(mut self, types: &[DataType]) -> Result<Chunk<'a>> {
        let (len, width) = (self.len(), self.key_exprs.len());
        self.held.add(len * types.iter().map(|t| Gathered::width(Some(*t))).sum::<usize>())?;
        self.cancel.check()?;
        let key_types: Vec<_> = types[..width].iter().map(|t| Some(*t)).collect();
        let mut cols = self.take_cells(&key_types);
        if let Store::Dense { keys, .. } | Store::Ints { keys, .. } = self.store {
            cols = match (&self.packing, keys.null) {
                (Some(p), _) => p.unpack(keys.keys),
                (None, null) => {
                    let valid = null.map(|n| k::pack(len, |i| i != n as usize).into());
                    vec![Vector { data: Data::I64(keys.keys.into()), valid }]
                }
            };
        }
        for c in &mut cols {
            match &mut c.data {
                Data::F64(d) => d.to_mut().iter_mut().for_each(|x| *x = canonical_f64(*x)),
                Data::ConstF64(x) => *x = canonical_f64(*x),
                _ => {}
            }
        }
        for (s, t) in self.states.into_iter().zip(&types[width..]) {
            cols.push(s.finish(*t, &mut self.held, self.cancel)?);
        }
        self.held.set(cols.iter().map(Vector::bytes).sum())?;
        Ok(Chunk { len, cols, _held: self.held })
    }
}

pub(super) type Inputs<'a> = (Vec<Vector<'a>>, Vec<Option<Vector<'a>>>);

impl<'a> Groups<'a> {
    /// Evaluate the keys and aggregate arguments of a batch.
    pub(super) fn inputs(&mut self, b: &Batch<'a>) -> Result<Inputs<'a>> {
        let ev = Eval { batch: b, sel: &b.sel, simd: self.simd };
        let mut keys = self.key_exprs.iter().map(|(_, e)| ev.eval(e)).collect::<Result<Vec<_>>>()?;
        if let Some(p) = &self.packing {
            keys = vec![p.pack(&keys, &b.sel, b.len, &mut self.seen)];
        }
        let args = args(self.aggs).map(|e| e.map(|e| ev.eval(e)).transpose());
        Ok((keys, args.collect::<Result<_>>()?))
    }

    /// The same for `Few`, where columns may stay narrow and the packed keys go to `out`.
    fn few_inputs(&mut self, b: &Batch<'a>, out: &mut Vec<u16>) -> Result<Vec<Option<Vector<'a>>>> {
        let ev = Eval { batch: b, sel: &b.sel, simd: self.simd };
        let one = |e: &'a Expr| match e {
            Expr::Column(c) if b.cols[*c].is_narrow() => Ok(b.cols[*c].clone()),
            e => ev.eval(e),
        };
        let keys = self.key_exprs.iter().map(|(_, e)| one(e)).collect::<Result<Vec<_>>>()?;
        out.clear();
        self.packing.as_ref().expect("`Few` needs it").pack_into(&keys, &b.sel, b.len, &mut self.seen, out);
        self.aggs.iter().map(|a| a.arg.as_ref().map(one).transpose()).collect()
    }

    pub(super) fn update(&mut self, len: usize, sel: &[u64], (kv, args): &Inputs<'a>) -> Result<()> {
        let mut ids = std::mem::take(&mut self.ids);
        ids.clear();
        ids.resize(len, 0);
        let rows = k::count(sel) as usize;
        self.reserve(rows)?;
        self.states.iter_mut().try_for_each(|s| s.reserve_rows(rows, &mut self.held))?;
        self.locate(kv, sel, None, &mut ids);
        let mut left = &args[..];
        for (state, a) in self.states.iter_mut().zip(self.aggs) {
            let (own, rest) = left.split_at(places(a));
            left = rest;
            let mut live = Cow::Borrowed(sel);
            for v in own.iter().flatten().filter(|v| v.valid.is_some()) {
                live = active(&live, &v.valid).into_owned().into();
            }
            state.update(own, &live, &ids)?;
        }
        self.ids = ids;
        self.count()
    }

    /// Before about `rows` new groups are added.
    pub(super) fn expect(&mut self, rows: usize) {
        let size = Slots::size_for(rows);
        if let Store::Ints { index, .. } | Store::Cells { index, .. } = &mut self.store
            && index.slots.len() < size
            && self.held.add(8 * size).is_ok()
        {
            index.grow(size);
        }
    }

    /// `expect`, after `fresh` of the first `seen` rows were new groups and while `left` rows are to come. Too
    /// large a table would not fit into the caches.
    pub(super) fn expect_from(&mut self, seen: usize, fresh: usize, left: usize) {
        self.expect(self.len() + keys_from(seen, fresh).min(left));
    }

    /// Aggregate rows that a worker scattered into this partition.
    pub(super) fn absorb(
        &mut self,
        cols: Vec<Gathered<'a>>,
        keys: &[Option<DataType>],
        args: &[Option<DataType>],
        batch: usize,
    ) -> Result<()> {
        let len = cols[0].len;
        let types = keys.iter().chain(args);
        let cols: Vec<Vector> = cols.into_iter().zip(types).map(|(g, t)| g.finish(*t)).collect();
        for start in (0..len).step_by(batch) {
            self.cancel.check()?;
            let n = batch.min(len - start);
            let (k, a) = cols.split_at(keys.len());
            let k = k.iter().map(|v| v.slice(start, n)).collect();
            let a = a.iter().zip(args).map(|(v, t)| t.map(|_| v.slice(start, n))).collect();
            self.update(n, &ones(n), &(k, a))?;
        }
        Ok(())
    }
}

/// Assigns keys to partitions, identically on every worker.
#[derive(Clone, Copy)]
pub(super) enum Router {
    Hash { partitions: usize },
    /// Partition `(key - min) >> shift`, so each covers a small dense range.
    Range { min: i64, max: i64, shift: u32 },
}

impl Router {
    fn range((min, max): (i64, i64), at_most: usize) -> Self {
        let span = max.wrapping_sub(min) as u64;
        let shift = (0..64).find(|s| (span >> s) < at_most as u64).expect("span >> 63 < 2");
        Router::Range { min, max, shift }
    }
    fn partitions(self) -> usize {
        match self {
            Router::Hash { partitions } => partitions,
            Router::Range { min, max, shift } => (max.wrapping_sub(min) as u64 >> shift) as usize + 1,
        }
    }
    /// Key bounds of a partition, for direct indexing.
    fn bounds(self, part: usize) -> Option<(i64, i64)> {
        let Router::Range { min, max, shift } = self else { return None };
        let low = min as i128 + ((part as i128) << shift);
        let high = (low + (1i128 << shift) - 1).min(max as i128);
        Some((low as i64, high as i64))
    }
    #[inline]
    pub(super) fn int(self, key: Option<i64>) -> usize {
        match self {
            Router::Hash { .. } => {
                self.hashed(SHARED.hash_one(key.unwrap_or(0) ^ i64::from(key.is_none())))
            }
            Router::Range { min, shift, .. } => {
                key.map_or(0, |k| (k.wrapping_sub(min) as u64 >> shift) as usize)
            }
        }
    }
    /// For a hash that is the same on every worker.
    #[inline]
    pub(super) fn hashed(self, h: u64) -> usize {
        (((h >> 32) * self.partitions() as u64) >> 32) as usize
    }
}

/// Grouping state of one worker. It aggregates locally while that reduces the
/// data. With about as many groups as rows it does not; rows are then only
/// scattered by key partition, and each partition is aggregated once.
struct Spread<'a, 's> {
    groups: Groups<'a>,
    /// Tables that were put aside because rows of one group follow each other, see `consume`.
    full: Vec<Groups<'a>>,
    shape: &'s Shape<'a>,
    /// Adds up in front of `groups`.
    few: Option<Few>,
    seen: usize,
    adaptive: bool,
    scattering: bool,
    router: Router,
    /// Keys, then aggregate arguments; `None` for COUNT(*).
    types: Vec<Option<DataType>>,
    parts: Vec<Vec<Gathered<'a>>>,
    lists: Vec<Vec<u32>>,
    hashes: Vec<u64>,
    memory: &'a Memory,
    /// The memory of `parts`.
    held: Held<'a>,
    /// Rows to expect per partition and worker.
    expected: usize,
    /// Look then whether the groups will fit, if the rows do not.
    check_at: usize,
    /// Whether it is known if the groups will fit, when the rows do not.
    judged: bool,
    /// More groups than this do not fit if each worker finds all of them.
    most_groups: usize,
    /// There cannot be more different keys.
    range: u64,
    /// Of all workers, before filters.
    input_rows: usize,
    /// Rows before filters in which the groups of `groups` were found.
    passed: usize,
}

/// Rows after which a worker estimates how many groups there will be.
const JUDGED: usize = 1 << 16;

/// About how many keys there are, if `seen` rows had `found` different ones. Too few for keys that come in order.
fn keys_from(seen: usize, found: usize) -> usize {
    // Among n rows that are spread evenly over d keys, about n² / 2d have the key of an earlier one.
    match seen - found {
        0 => usize::MAX,
        again => seen.saturating_mul(seen) / (2 * again),
    }
}

/// Local groups must at least outgrow the cache before scattering is considered.
const MIN_SCATTER_GROUPS: usize = 32_768;

/// Rows per group below which a worker scatters them. Grouping them first costs a place in a large table for each row, and the groups
/// of all workers still have to be merged.
const SCATTER_BELOW: usize = 5;

impl Spread<'_, '_> {
    /// How many different keys there are per row that was scattered, by looking at one partition.
    fn share_of_new(&self) -> f64 {
        let part = &self.parts[0];
        let (keys, rows) = (&part[..part.len() - self.groups.aggs.iter().map(places).sum::<usize>()], part[0].len);
        let mut seen = std::collections::HashSet::with_capacity(rows);
        let mut hash = |i: usize| {
            use std::hash::Hasher;
            let mut h = SHARED.0;
            for k in keys {
                let mut one = IntHasher(h);
                match &k.data {
                    _ if k.valid.get(i) == Some(&false) => one.write_u64(1),
                    Data::I64(d) => one.write_i64(d[i]),
                    Data::F64(d) => one.write_u64(canonical_f64(d[i]).to_bits()),
                    d => one.write(d.text(i).as_bytes()),
                }
                h = one.finish();
            }
            seen.insert(h);
        };
        (0..rows).for_each(&mut hash);
        seen.len() as f64 / rows.max(1) as f64
    }
}

impl<'a> Partial<'a> for Spread<'a, '_> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        if let Some(few) = &mut self.few {
            let mut keys = std::mem::take(&mut few.keys);
            let args = self.groups.few_inputs(b, &mut keys)?;
            few.add(&mut self.groups, &b.sel, &keys, &args);
            few.keys = keys;
            if few.is_unsuited() {
                few.drain(&mut self.groups, 0);
                self.few = None;
            }
            return self.groups.count();
        }
        let inputs = self.groups.inputs(b)?;
        let n = k::count(&b.sel) as usize;
        self.seen += n;
        self.passed += b.len;
        // Leave half of the memory for the groups. Beyond that, group locally, which
        // needs less if there are few groups after all.
        let width: usize = self.types.iter().map(|t| Gathered::width(*t)).sum();
        let first = if self.scattering && self.parts.is_empty() { self.router.partitions() * self.expected * width } else { 0 };
        let room = self.memory.has_plenty(first) && (first == 0 || self.held.set(first).is_ok());
        if self.seen >= self.check_at && !self.parts.is_empty() {
            self.check_at = usize::MAX;
            // If hardly any key has come back so far, there is no room for all groups either. Do not find
            // that out by filling it.
            if self.share_of_new() > 0.875 {
                return Err(self.memory.give_up());
            }
        }
        if self.scattering && !room && !self.judged && self.parts.is_empty() && self.seen - n >= JUDGED {
            self.judged = true;
            // Filling the memory first would only take time, before all starts again with temporary files.
            let groups = keys_from(self.seen - n, self.groups.len()).min(usize::try_from(self.range).unwrap_or(usize::MAX));
            if groups > self.most_groups {
                return Err(self.memory.give_up());
            }
        }
        if !self.scattering || !room {
            self.groups.update(b.len, &b.sel, &inputs)?;
            let groups = self.groups.len();
            // Before the arrays double.
            if !self.adaptive || self.scattering || groups + b.len <= MIN_SCATTER_GROUPS {
                return Ok(());
            }
            if room && 2 * self.groups.repeated >= self.seen {
                // The rows of a group follow each other, as those of a document do, and hardly any group comes back. A table that
                // fits into the cache then holds them at less cost than rows that are scattered.
                let expected = (groups as f64 * self.input_rows as f64 / self.passed as f64) as usize;
                // Once in these tables and once in the result.
                if !std::mem::replace(&mut self.judged, true) && expected.saturating_mul(2 * self.shape.width()) > self.memory.limit() {
                    return Err(self.memory.give_up());
                }
                let mut full = std::mem::replace(&mut self.groups, self.shape.groups(None));
                if let Store::Cells { index, .. } = &mut full.store {
                    *index = Slots::new();
                }
                full.count()?;
                self.full.push(full);
                (self.seen, self.passed) = (0, 0);
            } else {
                self.scattering = groups > MIN_SCATTER_GROUPS && groups * SCATTER_BELOW > self.seen;
            }
            return Ok(());
        }
        if self.parts.is_empty() {
            let row = || self.types.iter().map(|t| Gathered::with_capacity(*t, self.expected)).collect();
            self.parts = (0..self.router.partitions()).map(|_| row()).collect();
            self.lists = vec![vec![]; self.parts.len()];
        }
        let (kv, args) = &inputs;
        let (router, lists) = (self.router, &mut self.lists);
        if matches!(self.groups.store, Store::Cells { .. }) {
            hash_cells(kv, b.len, &b.sel, &CELLS, &mut self.hashes);
            let hashes = &self.hashes;
            k::for_each_set(&b.sel, |i| lists[router.hashed(hashes[i])].push(i as u32));
        } else {
            each_key(&kv[0], &b.sel, |i, key| lists[router.int(key)].push(i as u32));
        }
        let mut parts = lists.iter().zip(&mut self.parts);
        let held = &mut self.held;
        if parts.any(|(rows, cols)| cols.iter_mut().any(|g| g.reserve(rows.len(), held).is_err())) {
            lists.iter_mut().for_each(Vec::clear);
            return self.groups.update(b.len, &b.sel, &inputs);
        }
        for (rows, cols) in lists.iter_mut().zip(&mut self.parts) {
            if rows.is_empty() {
                continue;
            }
            let vectors = kv.iter().map(Some).chain(args.iter().map(Option::as_ref));
            for (g, v) in cols.iter_mut().zip(vectors) {
                if let Some(v) = v {
                    g.pack_text(v);
                    g.append(v, rows);
                }
            }
            rows.clear();
        }
        self.held.set(self.parts.iter().flatten().map(Gathered::bytes).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that time whole queries cannot tell which loop noticed the token.
    #[test]
    fn a_fired_token_stops_every_step_of_a_grouping() {
        let (live, fired) = (Cancel::new(), Cancel::new());
        fired.cancel();
        let ints = || (0..10).map(Value::Int64);
        assert!(long_column(DataType::Int64, ints(), &live).is_ok());
        // Above all it must not return the values up to the check.
        assert_eq!(long_column(DataType::Int64, ints(), &fired).err(), Some(Error::Cancelled));

        let keys = [("k".to_string(), Expr::Column(0))];
        let aggs = [Aggregate { name: "s".into(), func: AggFunc::Sum, arg: Some(Expr::Column(0)), by: None }];
        let types = [DataType::Int64; 2];
        let (key, arg) = ([Some(types[0])], [Some(types[1])]);
        let column = || {
            let mut g = Gathered::new(key[0]);
            g.append(&from_values(types[0], ints()).unwrap(), &(0..10).collect::<Vec<_>>());
            g
        };
        let memory = Memory::new(crate::Limits::default());
        let groups = |cancel| {
            let simd = SimdLevel::Portable;
            let (store, states) = (Store::Ints { index: Slots::new(), keys: Ints::default() }, vec![GroupState::new(&aggs[0], &arg[..1], simd)]);
            Groups { key_exprs: &keys, aggs: &aggs, packing: None, simd, cancel, store, held: memory.nothing(), states, ids: vec![], seen: vec![], repeated: 0, in_runs: false, hashes: vec![] }
        };
        for (cancel, want) in [(&live, None), (&fired, Some(Error::Cancelled))] {
            let mut full = groups(&live);
            full.absorb(vec![column(), column()], &key, &arg, BATCH).unwrap();
            assert_eq!(full.len(), 10);
            let mut other = groups(cancel);
            assert_eq!(other.absorb(vec![column(), column()], &key, &arg, BATCH).err(), want);
            assert_eq!(other.merge(&full, &[], &[0, 1]).err(), want);
            full.cancel = cancel;
            assert_eq!(full.route(Router::Hash { partitions: 2 }).err(), want);
            assert_eq!(full.finish(&types).err(), want);
        }
    }

    #[test]
    fn the_number_of_keys_is_estimated_from_repeated_ones() {
        for keys in [1_000usize, 30_000, 2_000_000] {
            let (mut x, mut found) = (1u64, std::collections::HashSet::new());
            let seen = 4096.max(keys / 30);
            for _ in 0..seen {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                found.insert((x >> 32) as usize % keys);
            }
            let got = keys_from(seen, found.len());
            // Once most keys were seen, there is nothing left to estimate.
            assert!(if keys < seen { got < 2 * seen } else { (keys / 2..keys * 2).contains(&got) }, "{got} instead of {keys}");
        }
        assert_eq!((keys_from(0, 0), keys_from(10, 10), keys_from(10, 1)), (usize::MAX, usize::MAX, 5));
    }

    /// Runs are found in three ways: by hash, by the row before, and not at all behind a break in them.
    #[test]
    fn rows_that_follow_each_other_are_grouped_once() {
        let (cancel, memory) = (Cancel::new(), Memory::new(crate::Limits::default()));
        let keys = [("t".to_string(), Expr::Column(0))];
        let aggs = [Aggregate { name: "n".into(), func: AggFunc::Count, arg: None, by: None }];
        // Texts that differ in length, at the start, in the middle and at the end, some of them NULL.
        let text = |i: i64| match i / 4 % 50 {
            n if n % 9 == 8 => Value::Null,
            n if n % 9 == 7 => Value::Utf8("x".repeat(n as usize)),
            n if n % 2 == 0 => Value::Utf8(format!("{n:03}-document")),
            n => Value::Utf8(format!("document {n:09}")),
        };
        let mut g = Groups {
            key_exprs: &keys, aggs: &aggs, packing: None, simd: SimdLevel::Portable, cancel: &cancel,
            store: Store::Cells { index: Slots::new(), hashes: vec![], keys: vec![Gathered::new(Some(DataType::Utf8))] },
            held: memory.nothing(), states: vec![GroupState::new(&aggs[0], &[None], SimdLevel::Portable)], ids: vec![], seen: vec![], repeated: 0, in_runs: false, hashes: vec![],
        };
        let live: Vec<u64> = (0..8).map(|w| if w % 2 == 0 { u64::MAX } else { 0x0f0f_77ff_0001_8000 }).collect();
        let mut want = std::collections::BTreeMap::new();
        for from in [0, 512, 1024, 7] {
            let step = if from == 1024 { 5 } else { 1 };
            let column = from_values(DataType::Utf8, (0..512).map(|i| text(from + i * step))).unwrap();
            k::for_each_set(&live, |i| *want.entry(format!("{:?}", text(from + i as i64 * step))).or_insert(0) += 1);
            g.update(512, &live, &(vec![column], vec![None])).unwrap();
            assert_eq!(g.in_runs, step == 1);
        }
        let chunk = g.finish(&[DataType::Utf8, DataType::Int64]).unwrap();
        let count = |i: usize| if let Value::Int64(n) = chunk.cols[1].value(i) { n } else { 0 };
        let got: std::collections::BTreeMap<_, _> = (0..chunk.len).map(|i| (format!("{:?}", chunk.cols[0].value(i)), count(i))).collect();
        assert_eq!((chunk.len, got), (want.len(), want));
    }

    /// Most of a hash is dropped here, so nearly all keys look alike at first.
    #[test]
    fn keys_with_equal_half_hashes_are_told_apart() {
        let cancel = Cancel::new();
        let memory = Memory::new(crate::Limits::default());
        let text = |i: i64| if i % 100 == 7 { Value::Null } else { Value::Utf8(format!("k{}", i % 300)) };
        let float = |i: i64| Value::Float64([0.0, -0.0, f64::NAN][(i % 3) as usize]);
        let kv = vec![from_values(DataType::Utf8, (0..600).map(text)).unwrap(), from_values(DataType::Float64, (0..600).map(float)).unwrap()];
        let keys = [("t".to_string(), Expr::Column(0)), ("f".to_string(), Expr::Column(1))];
        let aggs = [Aggregate { name: "n".into(), func: AggFunc::Count, arg: None, by: None }];
        let new = || Groups {
            key_exprs: &keys, aggs: &aggs, packing: None, simd: SimdLevel::Portable, cancel: &cancel,
            store: Store::Cells { index: Slots::new(), hashes: vec![], keys: vec![Gathered::new(Some(DataType::Utf8)), Gathered::new(Some(DataType::Float64))] },
            held: memory.nothing(), states: vec![GroupState::new(&aggs[0], &[None], SimdLevel::Portable)], ids: vec![], seen: vec![], repeated: 0, in_runs: false, hashes: vec![],
        };
        // The floats repeat with the texts, except that 3 rows with NULL become 2 groups.
        let groups = 297 + 2;
        let mut one = new();
        one.update(600, &ones(600), &(kv, vec![None])).unwrap();
        assert_eq!(one.len(), groups);
        let cells = one.take_cells(&[Some(DataType::Utf8), Some(DataType::Float64)]);
        let mut other = new();
        for _ in 0..2 {
            other.merge(&one, &cells, &(0..groups as u32).collect::<Vec<_>>()).unwrap();
        }
        let chunk = other.finish(&[DataType::Utf8, DataType::Float64, DataType::Int64]).unwrap();
        let counts: Vec<_> = (0..chunk.len).map(|i| chunk.cols[2].value(i)).collect();
        assert_eq!(chunk.len, groups);
        let total: i64 = counts.iter().map(|c| if let Value::Int64(n) = c { *n } else { 0 }).sum();
        assert_eq!(total, 1200);
    }
}
