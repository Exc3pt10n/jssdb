//! Sorting and top-N, and turning results into rows.
//!
//! A full sort leaves the columns where they are and orders small entries: the
//! first key as an integer and the position of the row. Entries are scattered into
//! buckets by sampled pivots, so that each bucket can be sorted and written out by
//! one thread alone, and nothing has to be merged.

use super::join::Nothing;
use super::*;
use std::cmp::Ordering::{Equal, Greater, Less};
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

/// The positions in sort order that a limit keeps.
fn kept(count: u64, skip: u64) -> Range<usize> {
    let at = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    at(skip)..at(skip.saturating_add(count))
}

/// LIMIT up to this many rows keeps only the best rows while scanning.
const MAX_TOP_ROWS: usize = 10_000;
const MIN_PARALLEL_SORT: usize = 20_000;
/// Rows aimed at per bucket: they sort in cache, and `cancel` is checked in between.
const BUCKET_ROWS: usize = 1 << 16;
/// Sampled rows per bucket. More make the buckets more even.
const SAMPLES: usize = 16;

impl<'a> Exec<'a> {
    /// The rows of a sort or limit, in order, and their memory.
    pub(super) fn rows(&self, node: &'a Node) -> Result<(Vec<Vec<Value>>, Held<'a>)> {
        let row = |c: &Chunk, i| c.cols.iter().map(|v| v.value(i)).collect();
        let (keys, keep, input) = match node {
            Node::Sort { keys, input } => (keys, 0..usize::MAX, input),
            Node::Limit { count, skip, input } => {
                let Node::Sort { keys, input } = &**input else { unreachable!("validated limit") };
                let keep = kept(*count, *skip);
                if keep.end <= MAX_TOP_ROWS {
                    return self.top(input, keys, keep);
                }
                (keys, keep, input)
            }
            _ => unreachable!("only sorts and limits have an order"),
        };
        let piece = |chunks: &[Chunk<'a>], sorted: &[Entry]| {
            let mut out = Vec::with_capacity(sorted.len());
            let mut held = self.memory.nothing();
            for some in sorted.chunks(BOXED) {
                let rows = some.iter().map(|e| row(&chunks[e.chunk as usize], e.row as usize));
                held.join(boxed(self.memory, chunks[0].cols.len(), rows, &mut out)?);
            }
            Ok((out, held))
        };
        let mut parts = self.sort(self.chunks(input)?, keys, keep, piece)?;
        if parts.len() == 1 {
            return Ok(parts.remove(0));
        }
        let mut rows = Vec::with_capacity(parts.iter().map(|p| p.0.len()).sum());
        let mut held = self.memory.nothing();
        for (part, its) in parts {
            rows.extend(part);
            held.join(its);
        }
        Ok((rows, held))
    }

    /// The output of a sort or limit as columns, for a consumer other than the client.
    pub(super) fn sorted_chunks(&self, node: &'a Node) -> Result<Vec<Chunk<'a>>> {
        let types = self.types(node)?;
        let (keys, keep, input) = match node {
            Node::Sort { keys, input } => (keys, 0..usize::MAX, input),
            Node::Limit { count, skip, input } if kept(*count, *skip).end > MAX_TOP_ROWS => {
                let Node::Sort { keys, input } = &**input else { unreachable!("validated limit") };
                (keys, kept(*count, *skip), input)
            }
            _ => {
                let (rows, held) = self.rows(node)?;
                let col = |(c, t): (usize, &DataType)| from_values(*t, rows.iter().map(|r| r[c].clone()));
                let cols = types.iter().enumerate().map(col).collect::<Result<_>>()?;
                // The columns need less than the rows did.
                return Ok(vec![Chunk { len: rows.len(), cols, _held: held }]);
            }
        };
        self.sorted(self.chunks(input)?, keys, keep, &types)
    }

    pub(super) fn sorted(
        &self,
        input: Vec<Chunk<'a>>,
        keys: &[SortKey],
        keep: Range<usize>,
        types: &[DataType],
    ) -> Result<Vec<Chunk<'a>>> {
        self.sort(input, keys, keep, |chunks, sorted| {
            let width: usize = types.iter().map(|t| Gathered::width(Some(*t))).sum();
            let mut held = self.memory.hold(sorted.len() * width)?;
            let cols: Vec<_> = types.iter().enumerate().map(|(c, t)| take(chunks, c, *t, sorted)).collect();
            held.set(cols.iter().map(Vector::bytes).sum())?;
            Ok(Chunk { len: sorted.len(), cols, _held: held })
        })
    }

    fn top(&self, input: &'a Node, keys: &'a [SortKey], keep: Range<usize>) -> Result<(Vec<Vec<Value>>, Held<'a>)> {
        if keep.end == 0 {
            // What can fail must be computed nevertheless.
            self.fold(&self.pipelines(input, &vec![false; self.types(input)?.len()])?, || Nothing)?;
            return Ok((vec![], self.memory.nothing()));
        }
        let mut p = self.pipelines(input, &vec![true; self.types(input)?.len()])?;
        let bound = Arc::new(Bound { place: AtomicU64::new(u64::MAX), last: Mutex::new(None) });
        p.iter_mut().for_each(|p| p.top = Top::new(p, keys, bound.clone(), self.opts.batch));
        let new = || TopRows { keys, keep: keep.end, simd: self.opts.simd, rows: vec![], bound: &bound, last: None, bytes: 0, held: self.memory.nothing() };
        let (mut rows, mut held) = (vec![], self.memory.nothing());
        for part in self.fold(&p, new)? {
            rows.extend(part.rows);
            held.join(part.held);
        }
        sort_rows(&mut rows, keys);
        rows.truncate(keep.end);
        rows.drain(..keep.start.min(rows.len()));
        Ok((rows, held))
    }

    /// Sort some rows and pass the rows at `keep` to `finish`, cut into
    /// consecutive pieces. Returns the results in sort order.
    fn sort<T: Send>(
        &self,
        chunks: Vec<Chunk<'a>>,
        keys: &[SortKey],
        keep: Range<usize>,
        finish: impl Fn(&[Chunk<'a>], &[Entry]) -> Result<T> + Sync,
    ) -> Result<Vec<T>> {
        // Up to twice their size, because the lists of the buckets grow.
        let entries = 2 * size_of::<Entry>() * chunks.iter().map(|c| c.len).sum::<usize>();
        let _entries = self.memory.hold(entries)?;
        sort_chunks(&chunks, keys, keep, self.opts.threads, self.cancel, |e| finish(&chunks, e))
    }
}

/// One row while sorting.
#[derive(Clone, Copy)]
pub(super) struct Entry {
    /// Orders rows by the first key; equal prefixes say nothing.
    pub(super) prefix: u64,
    pub(super) chunk: u32,
    pub(super) row: u32,
}

/// Sort the rows of `chunks` with a number of threads and buckets that suits their size.
fn sort_chunks<T: Send>(
    chunks: &[Chunk],
    keys: &[SortKey],
    keep: Range<usize>,
    threads: usize,
    cancel: &Cancel,
    finish: impl Fn(&[Entry]) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let total: usize = chunks.iter().map(|c| c.len).sum();
    let threads = if total < MIN_PARALLEL_SORT { 1 } else { threads };
    let shared = if threads > 1 { (4 * threads).min(total / 1024) } else { 1 };
    let buckets = total.div_ceil(BUCKET_ROWS).max(shared);
    sort_into(chunks, keys, keep, (threads, buckets), cancel, finish)
}

fn sort_into<T: Send>(
    chunks: &[Chunk],
    keys: &[SortKey],
    keep: Range<usize>,
    (threads, buckets): (usize, usize),
    cancel: &Cancel,
    finish: impl Fn(&[Entry]) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    if chunks.iter().any(|c| u32::try_from(c.len).is_err()) {
        return Err(Error::ResourceLimit("sort input exceeds 2^32 rows per thread".into()));
    }
    let total: usize = chunks.iter().map(|c| c.len).sum();
    let order = RowOrder::new(chunks, keys);
    let pivots = order.pivots(total, buckets);

    let piece = total.div_ceil(4 * threads).clamp(1024, BUCKET_ROWS);
    let pieces = |c: usize| (0..chunks[c].len).step_by(piece).map(move |start| (c, start));
    let pieces: Vec<_> = (0..chunks.len()).flat_map(pieces).collect();
    let next = AtomicUsize::new(0);
    let scattered = spread(threads.min(pieces.len()), &|| next.load(Ordering::Relaxed) < pieces.len(), &|| {
        let mut out = vec![vec![]; buckets];
        while let Some(&(c, start)) = pieces.get(next.fetch_add(1, Ordering::Relaxed)) {
            cancel.check()?;
            for row in start..(start + piece).min(chunks[c].len) {
                let e = order.entry(c, row);
                out[pivots.partition_point(|p| order.compare(p, &e).is_le())].push(e);
            }
        }
        Ok::<_, Error>(out)
    });
    // The lists of each bucket, one from every worker, and the rows sorted before it.
    let mut lists: Vec<Vec<Vec<Entry>>> = (0..buckets).map(|_| vec![]).collect();
    for part in scattered {
        lists.iter_mut().zip(part?).for_each(|(l, p)| l.push(p));
    }
    let mut before = 0;
    let place = |l: Vec<Vec<Entry>>| {
        let start = before;
        before += l.iter().map(Vec::len).sum::<usize>();
        (start, Mutex::new(l))
    };
    let mut lists: Vec<_> = lists.into_iter().map(place).collect();
    lists.truncate(lists.partition_point(|(start, _)| *start < keep.end).max(1));

    let next = AtomicUsize::new(0);
    let done = spread(threads.min(lists.len()), &|| next.load(Ordering::Relaxed) < lists.len(), &|| {
        let mut out = vec![];
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some((start, list)) = lists.get(i) else { return Ok(out) };
            cancel.check()?;
            let mut list = std::mem::take(&mut *list.lock().expect("no worker panicked"));
            let mut sorted = if list.len() == 1 { list.remove(0) } else { list.concat() };
            sorted.sort_unstable_by(|a, b| order.compare(a, b));
            sorted.truncate(keep.end - start);
            sorted.drain(..keep.start.saturating_sub(*start).min(sorted.len()));
            out.push((i, finish(&sorted)?));
        }
    });
    let mut done: Vec<_> = done.into_iter().collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
    done.sort_unstable_by_key(|(i, _)| *i);
    Ok(done.into_iter().map(|(_, t)| t).collect())
}

/// The order that `sort_rows` defines, on columns: by the keys, then by all columns
/// ascending. Equal rows are ordered by position, so that even they can be
/// split evenly.
struct RowOrder<'c, 'a> {
    chunks: &'c [Chunk<'a>],
    first: SortKey,
    /// Keys to compare when prefixes are equal.
    keys: Vec<SortKey>,
    /// Columns to compare when the keys are equal.
    rest: Vec<usize>,
}

impl<'c, 'a> RowOrder<'c, 'a> {
    fn new(chunks: &'c [Chunk<'a>], keys: &[SortKey]) -> Self {
        let first = SortKey { column: 0, descending: false, nulls_first: false };
        let first = keys.first().cloned().unwrap_or(first);
        let all = |f: &dyn Fn(&Vector) -> bool, c: usize| chunks.iter().all(|k| f(&k.cols[c]));
        // Equal prefixes of numbers mean equal keys, unless one stands for NULL.
        let number = |v: &Vector| v.valid.is_none() && matches!(v.data, Data::I64(_) | Data::F64(_) | Data::Bool(_));
        let exact = !keys.is_empty() && all(&number, first.column);
        // Among rows with equal keys, a key column differs at most in the sign of zero.
        let float = |v: &Vector| matches!(v.data, Data::F64(_) | Data::ConstF64(_));
        let settled = |c: usize| keys.iter().any(|k| k.column == c) && !all(&float, c);
        let columns = chunks.first().map_or(0, |c| c.cols.len());
        RowOrder {
            chunks,
            first,
            keys: keys[usize::from(exact)..].to_vec(),
            rest: (0..columns).filter(|c| !settled(*c)).collect(),
        }
    }

    fn entry(&self, chunk: usize, row: usize) -> Entry {
        let prefix = place(&self.first, &self.chunks[chunk].cols[self.first.column], row);
        Entry { prefix, chunk: chunk as u32, row: row as u32 }
    }

    #[inline]
    fn compare(&self, a: &Entry, b: &Entry) -> std::cmp::Ordering {
        a.prefix.cmp(&b.prefix).then_with(|| self.compare_rows(a, b))
    }

    fn compare_rows(&self, a: &Entry, b: &Entry) -> std::cmp::Ordering {
        let (x, y) = (&self.chunks[a.chunk as usize].cols, &self.chunks[b.chunk as usize].cols);
        let (i, j) = (a.row as usize, b.row as usize);
        for k in &self.keys {
            let (x, y) = (&x[k.column], &y[k.column]);
            let o = match (is_null(x, i), is_null(y, j)) {
                (true, true) => Equal,
                (true, false) => if k.nulls_first { Less } else { Greater },
                (false, true) => if k.nulls_first { Greater } else { Less },
                _ if k.descending => compare_values(&y.data, j, &x.data, i),
                _ => compare_values(&x.data, i, &y.data, j),
            };
            if o.is_ne() {
                return o;
            }
        }
        for c in &self.rest {
            let (x, y) = (&x[*c], &y[*c]);
            let o = match (is_null(x, i), is_null(y, j)) {
                (false, false) => compare_values(&x.data, i, &y.data, j).then_with(|| match &x.data {
                    Data::F64(_) | Data::ConstF64(_) if float(&x.data, i) == 0.0 => {
                        float(&x.data, i).total_cmp(&float(&y.data, j))
                    }
                    _ => Equal,
                }),
                (x, y) => x.cmp(&y),
            };
            if o.is_ne() {
                return o;
            }
        }
        (a.chunk, a.row).cmp(&(b.chunk, b.row))
    }

    /// Rows that split the input into about equal `buckets`, in order.
    fn pivots(&self, total: usize, buckets: usize) -> Vec<Entry> {
        if buckets == 1 || total == 0 {
            return vec![];
        }
        let mut ends = Vec::with_capacity(self.chunks.len());
        for c in self.chunks {
            ends.push(ends.last().unwrap_or(&0) + c.len);
        }
        let count = buckets * SAMPLES;
        let sample = |i: usize| {
            // One row from each stretch, scrambled so as not to follow a pattern in the data.
            let (from, to) = (i * total / count, (i + 1) * total / count);
            let at = from + ((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize % (to - from).max(1);
            let chunk = ends.partition_point(|end| *end <= at);
            self.entry(chunk, at + self.chunks[chunk].len - ends[chunk])
        };
        let mut sample: Vec<_> = (0..count).map(sample).collect();
        sample.sort_unstable_by(|a, b| self.compare(a, b));
        sample.into_iter().skip(SAMPLES).step_by(SAMPLES).collect()
    }
}

pub(super) fn is_null(v: &Vector, i: usize) -> bool {
    v.valid.as_ref().is_some_and(|b| !get_bit(b, i))
}

pub(super) fn int(d: &Data, i: usize) -> i64 {
    match d {
        Data::I64(d) => d[i],
        Data::ConstI64(c) => *c,
        _ => unreachable!("validated column types"),
    }
}

pub(super) fn float(d: &Data, i: usize) -> f64 {
    match d {
        Data::F64(d) => d[i],
        Data::ConstF64(c) => *c,
        _ => unreachable!("validated column types"),
    }
}

/// A number that is not larger than that of any row which comes later by this key.
#[inline]
fn place(k: &SortKey, v: &Vector, i: usize) -> u64 {
    if is_null(v, i) {
        return if k.nulls_first { 0 } else { u64::MAX };
    }
    let p = prefix(&v.data, i);
    if k.descending { !p } else { p }
}

/// A number that is not larger than that of any larger value of the column.
fn prefix(d: &Data, i: usize) -> u64 {
    let unsigned = |k: i64| k as u64 ^ 1 << 63;
    match d {
        Data::I64(_) | Data::ConstI64(_) => unsigned(int(d, i)),
        // Adding zero turns -0.0 into 0.0; they are equal as keys.
        Data::F64(_) | Data::ConstF64(_) => unsigned(order_key(float(d, i) + 0.0)),
        Data::Bool(b) => u64::from(get_bit(b, i)),
        _ => {
            let (text, mut start) = (d.text(i).as_bytes(), [0; 8]);
            let n = text.len().min(8);
            start[..n].copy_from_slice(&text[..n]);
            u64::from_be_bytes(start)
        }
    }
}

/// `semantic_cmp` of two values that are not NULL.
pub(super) fn compare_values(x: &Data, i: usize, y: &Data, j: usize) -> std::cmp::Ordering {
    match x {
        Data::I64(_) | Data::ConstI64(_) => int(x, i).cmp(&int(y, j)),
        Data::F64(_) | Data::ConstF64(_) => cmp_f64(float(x, i), float(y, j)),
        Data::Bool(b) => {
            let Data::Bool(c) = y else { unreachable!("validated column types") };
            get_bit(b, i).cmp(&get_bit(c, j))
        }
        _ => x.text(i).as_bytes().cmp(y.text(j).as_bytes()),
    }
}

/// Column `c` of the given rows.
pub(super) fn take<'a>(chunks: &[Chunk<'a>], c: usize, ty: DataType, rows: &[Entry]) -> Vector<'a> {
    let at = |e: &Entry| (&chunks[e.chunk as usize].cols[c], e.row as usize);
    let data = rows.iter().map(|e| (&at(e).0.data, e.row as usize));
    let data = match ty {
        DataType::Int64 => Data::I64(data.map(|(d, i)| int(d, i)).collect()),
        DataType::Float64 => Data::F64(data.map(|(d, i)| float(d, i)).collect()),
        DataType::Bool => {
            let bit = |i: usize| match at(&rows[i]) {
                (Vector { data: Data::Bool(b), .. }, row) => get_bit(b, row),
                _ => unreachable!("validated column types"),
            };
            Data::Bool(k::pack(rows.len(), bit).into())
        }
        DataType::Utf8 if chunks.iter().any(|k| matches!(k.cols[c].data, Data::Flat(..))) => {
            let mut texts = Flat::default();
            data.for_each(|(d, i)| texts.push(d.text(i)));
            texts.into()
        }
        DataType::Utf8 => Data::Str(data.map(|(d, i)| d.shared(i)).collect()),
    };
    let nulls = chunks.iter().any(|k| k.cols[c].valid.is_some());
    let valid = |i: usize| {
        let (v, row) = at(&rows[i]);
        !is_null(v, row)
    };
    Vector { data, valid: nulls.then(|| k::pack(rows.len(), valid).into()) }
}

/// What all workers know about the last of the first rows.
struct Bound {
    /// Rows with a larger `place` are none of the first, as some worker has enough others.
    place: AtomicU64,
    /// The keys of a row behind which none of the first can come.
    last: Mutex<Option<Vec<Value>>>,
}

/// What is known about the first rows while a table is still being read for them.
pub(super) struct Top {
    /// The column of the table that is the first key.
    pub(super) column: usize,
    key: SortKey,
    /// The columns that are the next keys, as far as they are columns.
    pub(super) then: Vec<(usize, SortKey)>,
    bound: Arc<Bound>,
    /// Morsels with the smallest `place` that a row in them can have. The most promising come first.
    order: Vec<(u64, u32)>,
}

impl Top {
    /// For the rows that `p` yields. `None` if dropping rows of the table early could hide an error or does not help.
    fn new(p: &Pipeline, keys: &[SortKey], bound: Arc<Bound>, batch: usize) -> Option<Top> {
        let Source::Table { cols, rows, .. } = &p.source else { return None };
        let from = |k: &SortKey| {
            let mut column = k.column;
            for op in p.ops.iter().rev() {
                match op {
                    Op::Filter(e) if infallible(e) => {}
                    Op::Project(exprs) if exprs.iter().flatten().all(|e| infallible(e)) => {
                        let Some(Expr::Column(c)) = exprs[column] else { return None };
                        column = *c;
                    }
                    _ => return None,
                }
            }
            cols[column].map(|_| column)
        };
        let key = keys.first()?;
        let column = from(key)?;
        let then = keys[1..].iter().map_while(|k| Some((from(k)?, *k))).collect();
        let c = cols[column]?;
        let size = batch * MORSEL_BATCHES;
        let best = |start: usize| {
            if key.nulls_first && c.column.may_have_nulls() {
                return 0;
            }
            let (mut best, mut parts, mut unknown) = (u64::MAX, 0, false);
            c.zones(start, size.min(rows - start), |zones, covered| {
                let mut add = |lo: Data, hi: Data| best = best.min(if key.descending { !prefix(&hi, 0) } else { prefix(&lo, 0) });
                parts += 1;
                match zones {
                    Zones::Int64(z) => z[covered].iter().flatten().for_each(|(a, b)| add(Data::ConstI64(*a), Data::ConstI64(*b))),
                    Zones::Float64(z) => z[covered].iter().flatten().for_each(|(a, b)| add(Data::ConstF64(*a), Data::ConstF64(*b))),
                    Zones::None => unknown = true,
                }
            });
            if parts == 0 || unknown { 0 } else { best }
        };
        let mut order: Vec<_> = (0..*rows).step_by(size).enumerate().map(|(i, start)| (best(start), i as u32)).collect();
        order.sort_unstable();
        Some(Top { column, key: *key, then, bound, order })
    }

    /// The morsel to read as the `at`th one, if it can have any of the rows.
    pub(super) fn morsel(&self, at: usize) -> Option<usize> {
        let (best, i) = self.order[at];
        (best <= self.bound.place.load(Ordering::Relaxed)).then_some(i as usize)
    }

    /// Keep only live rows that can be among the first. Says whether there are any.
    pub(super) fn keep(&self, b: &mut Batch, simd: SimdLevel) -> bool {
        let bound = self.bound.place.load(Ordering::Relaxed);
        if bound == u64::MAX {
            return true;
        }
        let v = &b.cols[self.column];
        let key = SortKey { column: 0, ..self.key };
        let near = |x: Data| place(&key, &Vector { data: x, valid: None }, 0) <= bound;
        let sel = match narrow::reach(v, b.len, !key.descending, near, simd) {
            Some(bits) => {
                let some = zip(&active(&b.sel, &v.valid), &bits, |x, y| x & y);
                match &v.valid {
                    // Here NULL comes first, and otherwise last.
                    Some(valid) if key.nulls_first => {
                        let nulls = zip(&b.sel, valid, |x, y| x & !y);
                        zip(&some, &nulls, |x, y| x | y)
                    }
                    _ => some,
                }
            }
            None => {
                let v = v.settle(b.len, Some(&b.sel), simd);
                k::pack(b.len, |i| get_bit(&b.sel, i) && place(&key, &v, i) <= bound)
            }
        };
        b.sel = sel.into();
        b.sel.iter().any(|w| *w != 0)
    }

    /// Whether `keep_exactly` may find more, for which the columns in `then` are needed.
    pub(super) fn can_keep_exactly(&self) -> bool {
        !self.then.is_empty() && self.bound.place.load(Ordering::Relaxed) < u64::MAX
    }

    /// Like `keep`, but by all keys that are columns.
    pub(super) fn keep_exactly(&self, b: &mut Batch) -> bool {
        let last = self.bound.last.lock().expect("no worker panicked").clone();
        let Some(last) = last else { return true };
        let first = (self.column, self.key);
        let sel = {
            let keys: Vec<_> = std::iter::once(&first).chain(&self.then).map(|(c, k)| (k, &b.cols[*c])).collect();
            k::pack(b.len, |i| get_bit(&b.sel, i) && keys.iter().zip(&last).map(|((k, v), x)| compare_key(k, v, i, x)).find(|o| o.is_ne()) != Some(Greater))
        };
        b.sel = sel.into();
        b.sel.iter().any(|w| *w != 0)
    }
}

/// Keeps the first `keep` rows in sort order, in bounded memory.
struct TopRows<'a, 's> {
    keys: &'a [SortKey],
    /// At least one.
    keep: usize,
    simd: SimdLevel,
    rows: Vec<Vec<Value>>,
    bound: &'s Bound,
    /// The `place` of the last of the first `keep` rows, once there are so many.
    last: Option<u64>,
    /// The memory of `rows`, and how much of it is counted already.
    bytes: usize,
    held: Held<'a>,
}

fn bytes_of(row: &[Value]) -> usize {
    row_bytes(row.len()) + row.iter().map(heap).sum::<usize>()
}

/// Compare a cell that is not NULL with a value that is not NULL, like `semantic_cmp`.
fn compare_cell(v: &Vector, i: usize, x: &Value) -> std::cmp::Ordering {
    match (&v.data, x) {
        (Data::I64(d), Value::Int64(x)) => d[i].cmp(x),
        (Data::NarrowI64(n, start), Value::Int64(x)) => n.get(start + i).cmp(x),
        (Data::F64(d), Value::Float64(x)) => cmp_f64(d[i], *x),
        (Data::NarrowF64(d, start), Value::Float64(x)) => cmp_f64(d.get(start + i), *x),
        (Data::Str(_) | Data::Texts(..) | Data::Flat(..) | Data::Dict(..), Value::Utf8(x)) => v.data.text(i).as_bytes().cmp(x.as_bytes()),
        _ => v.value(i).semantic_cmp(x),
    }
}

/// The order of a cell and a value by a key.
fn compare_key(k: &SortKey, v: &Vector, i: usize, x: &Value) -> std::cmp::Ordering {
    match (is_null(v, i), x.is_null()) {
        (true, true) => Equal,
        (true, false) => if k.nulls_first { Less } else { Greater },
        (false, true) => if k.nulls_first { Greater } else { Less },
        _ if k.descending => compare_cell(v, i, x).reverse(),
        _ => compare_cell(v, i, x),
    }
}

impl TopRows<'_, '_> {
    fn trim(&mut self) {
        sort_rows(&mut self.rows, self.keys);
        self.rows.truncate(self.keep);
        self.bytes = self.rows.iter().map(|r| bytes_of(r)).sum();
        if let (Some(k), Some(row)) = (self.keys.first(), self.rows.get(self.keep - 1)) {
            let place = match &row[k.column] {
                Value::Null => if k.nulls_first { 0 } else { u64::MAX },
                x => {
                    let p = match x {
                        Value::Int64(x) => prefix(&Data::ConstI64(*x), 0),
                        Value::Float64(x) => prefix(&Data::ConstF64(*x), 0),
                        Value::Utf8(x) => prefix(&Data::ConstStr(x), 0),
                        Value::Bool(x) => u64::from(*x),
                        Value::Null => unreachable!("handled above"),
                    };
                    if k.descending { !p } else { p }
                }
            };
            self.last = Some(place);
            self.bound.place.fetch_min(place, Ordering::Relaxed);
            let mine: Vec<Value> = self.keys.iter().map(|k| row[k.column].clone()).collect();
            let mut last = self.bound.last.lock().expect("no worker panicked");
            let orders = |old: &[Value]| self.keys.iter().zip(mine.iter().zip(old)).map(|(k, (x, y))| compare_by(k, x, y)).find(|o| o.is_ne());
            if last.as_deref().is_none_or(|old| orders(old) == Some(Less)) {
                *last = Some(mine);
            }
        }
    }

    /// Whether a row whose first key looks like that of the last row kept comes later by the keys.
    fn loses(&self, b: &Batch, i: usize) -> bool {
        let last = &self.rows[self.keep - 1];
        for k in self.keys {
            let o = compare_key(k, &b.cols[k.column], i, &last[k.column]);
            if o.is_ne() {
                return o.is_gt();
            }
        }
        // The other columns decide.
        false
    }
}

impl<'a> Partial<'a> for TopRows<'a, '_> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let first = self.keys.first().map(|k| {
            let v = &b.cols[k.column];
            (k, if v.is_narrow() { Cow::Owned(v.settle(b.len, Some(&b.sel), self.simd)) } else { Cow::Borrowed(v) })
        });
        let mut bound = self.bound.place.load(Ordering::Relaxed);
        k::for_each_set(&b.sel, |i| {
            if let Some((k, v)) = &first {
                let p = place(k, v, i);
                if p > bound || self.last == Some(p) && self.loses(b, i) {
                    return;
                }
            }
            let row: Vec<_> = b.cols.iter().map(|c| c.value(i)).collect();
            self.bytes += bytes_of(&row);
            self.rows.push(row);
            if self.rows.len() >= 2 * self.keep + 256 {
                self.trim();
                bound = self.bound.place.load(Ordering::Relaxed);
            }
        });
        self.held.set(self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DataType::{Bool, Float64, Int64, Utf8};

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(0xd128_4b8c_3f1e_9d4d).wrapping_add(0x9e37_79b9_7f4a_7c15);
            (self.0 >> 32) as usize % n
        }
        fn chance(&mut self, percent: usize) -> bool {
            self.below(100) < percent
        }
    }

    const FLOATS: [f64; 10] =
        [-0.0, 0.0, f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 5e-324, -5e-324, f64::MAX, f64::MIN];
    // Equal in the first eight bytes, or with zero bytes where a shorter text ends.
    const TEXTS: [&str; 9] = ["", "\0", "a", "a\0", "same head", "same head, b", "same head, a", "same hea", "\u{e9}t\u{e9}"];

    /// `spread` is the number of different ordinary values, so a small one makes ties.
    fn value(r: &mut Rng, ty: DataType, spread: usize) -> Value {
        let extreme = r.chance(30);
        match ty {
            Bool => Value::Bool(r.chance(50)),
            Int64 if extreme => Value::Int64([i64::MIN, i64::MAX, 0, -1][r.below(4)]),
            Int64 => Value::Int64(r.below(spread) as i64 - 2),
            Float64 if extreme => Value::Float64(FLOATS[r.below(FLOATS.len())]),
            Float64 => Value::Float64(r.below(spread) as f64 / 4.0 - 1.0),
            Utf8 if extreme => Value::Utf8(TEXTS[r.below(TEXTS.len())].into()),
            Utf8 => Value::Utf8(format!("s{}", r.below(spread))),
        }
    }

    /// Values with every bit that matters, since `==` takes both zeros for equal.
    fn exact(rows: &[Vec<Value>]) -> Vec<String> {
        rows.iter().map(|r| format!("{r:?}")).collect()
    }

    fn boxed(chunks: &[Chunk]) -> Vec<Vec<Value>> {
        let mut rows = vec![];
        for c in chunks {
            rows.extend((0..c.len).map(|i| c.cols.iter().map(|v| v.value(i)).collect()));
        }
        rows
    }

    #[test]
    fn columns_sort_like_rows() {
        let dictionary = Column::from_values(Utf8, TEXTS.map(|t| Value::Utf8(t.into()))).unwrap();
        let dictionary = dictionary.dictionary_encode(usize::MAX).unwrap();
        let ColumnData::Dictionary { dictionary, .. } = dictionary.data() else { unreachable!() };
        let mut r = Rng(1);
        for case in 0..600 {
            let large = case % 60 == 0;
            let types: Vec<_> = (0..1 + r.below(4)).map(|_| [Bool, Int64, Float64, Utf8][r.below(4)]).collect();
            let nulls: Vec<_> = types.iter().map(|_| [0, 0, 20, 100][r.below(4)]).collect();
            let coded = r.chance(30);
            let spread = if large { 50_000 } else { [1, 5, 1000][r.below(3)] };
            let mut chunks = vec![];
            for _ in 0..r.below(5) + usize::from(large) {
                let len = r.below(if large { 20_000 } else { 150 });
                let mut column = |(ty, nulls): (&DataType, &usize)| {
                    if coded && *ty == Utf8 {
                        let codes: Vec<_> = (0..len).map(|_| r.below(dictionary.len()) as u32).collect();
                        let valid = (*nulls > 0).then(|| k::pack(len, |_| !r.chance(*nulls)).into());
                        return Vector { data: Data::Dict(codes.into(), dictionary), valid };
                    }
                    let mut v = from_values(*ty, (0..len).map(|_| value(&mut r, *ty, spread))).unwrap();
                    // NULLs keep a random value underneath, so that a wrong read of it shows.
                    v.valid = (*nulls > 0).then(|| k::pack(len, |_| !r.chance(*nulls)).into());
                    v
                };
                let cols = types.iter().zip(&nulls).map(&mut column).collect();
                chunks.push(Chunk { len, cols, _held: Held::default() });
            }
            let keys: Vec<_> = (0..r.below(4))
                .map(|_| SortKey { column: r.below(types.len()), descending: r.chance(50), nulls_first: r.chance(50) })
                .collect();
            let mut want = boxed(&chunks);
            sort_rows(&mut want, &keys);
            let want = exact(&want);
            for (threads, buckets) in [(1, 1), (1, 7), (2, 3), (5, 40), (16, 64)] {
                let skip = if r.chance(50) { 0 } else { r.below(want.len() + 2) };
                let keep = skip..if r.chance(50) { usize::MAX } else { skip + 1 + r.below(want.len() + 2) };
                let columns = |rows: &[Entry]| {
                    let cols = types.iter().enumerate().map(|(c, t)| take(&chunks, c, *t, rows)).collect();
                    Ok(Chunk { len: rows.len(), cols, _held: Held::default() })
                };
                let got = sort_into(&chunks, &keys, keep.clone(), (threads, buckets), &Cancel::new(), columns).unwrap();
                let setup = format!("case {case}, {types:?}, {keys:?}, keep {keep:?}, {threads} threads, {buckets} buckets");
                assert!(exact(&boxed(&got)) == want[keep.start.min(want.len())..keep.end.min(want.len())], "{setup}");
            }
        }
    }

    #[test]
    fn equal_rows_are_split_evenly_and_a_fired_token_stops() {
        let cols = || vec![Vector { data: Data::I64(vec![7; 50_000].into()), valid: None }];
        let chunks = [(); 2].map(|()| Chunk { len: 50_000, cols: cols(), _held: Held::default() });
        let cancel = Cancel::new();
        let size = |rows: &[Entry]| Ok(rows.len());
        let sizes = sort_into(&chunks, &[], 0..usize::MAX, (4, 16), &cancel, size).unwrap();
        assert_eq!((sizes.len(), sizes.iter().sum::<usize>()), (16, 100_000));
        assert!(sizes.iter().all(|n| *n < 20_000), "{sizes:?}");
        cancel.cancel();
        assert!(matches!(sort_into(&chunks, &[], 0..usize::MAX, (4, 16), &cancel, size), Err(Error::Cancelled)));
    }
}
