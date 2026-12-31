//! Sorting and top-N, and turning results into rows.
//!
//! A full sort leaves the columns where they are and orders small entries: the
//! first key as an integer and the position of the row. Entries are scattered into
//! buckets by sampled pivots, so that each bucket can be sorted and written out by
//! one thread alone, and nothing has to be merged.

use super::*;
use std::cmp::Ordering::{Equal, Greater, Less};
use std::ops::Range;
use std::sync::Mutex;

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
        let mut parts = self.sort(input, keys, keep, piece)?;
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
        self.sorted(input, keys, keep, &types)
    }

    pub(super) fn sorted(
        &self,
        input: &'a Node,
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
        let p = self.pipelines(input, &vec![true; self.types(input)?.len()])?;
        let new = || TopRows { keys, keep: keep.end, simd: self.opts.simd, rows: vec![], full: false, bytes: 0, held: self.memory.nothing() };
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

    /// Sort the output of `input` and pass the rows at `keep` to `finish`, cut into
    /// consecutive pieces. Returns the results in sort order.
    fn sort<T: Send>(
        &self,
        input: &'a Node,
        keys: &[SortKey],
        keep: Range<usize>,
        finish: impl Fn(&[Chunk<'a>], &[Entry]) -> Result<T> + Sync,
    ) -> Result<Vec<T>> {
        let chunks = self.chunks(input)?;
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
        let v = &self.chunks[chunk].cols[self.first.column];
        let prefix = if is_null(v, row) {
            if self.first.nulls_first { 0 } else { u64::MAX }
        } else {
            let p = prefix(&v.data, row);
            if self.first.descending { !p } else { p }
        };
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
        DataType::Utf8 => Data::Str(
            data.map(|(d, i)| match d {
                Data::Str(s) => s[i].clone(),
                Data::Dict(c, d) => Cow::Borrowed(d.get(c[i])),
                Data::ConstStr(s) => Cow::Borrowed(*s),
                _ => unreachable!("validated column types"),
            })
            .collect(),
        ),
    };
    let nulls = chunks.iter().any(|k| k.cols[c].valid.is_some());
    let valid = |i: usize| {
        let (v, row) = at(&rows[i]);
        !is_null(v, row)
    };
    Vector { data, valid: nulls.then(|| k::pack(rows.len(), valid).into()) }
}

/// Keeps the first `keep` rows in sort order, in bounded memory.
struct TopRows<'a> {
    keys: &'a [SortKey],
    keep: usize,
    simd: SimdLevel,
    rows: Vec<Vec<Value>>,
    /// Once set, the last of the first `keep` rows is a bound for new ones.
    full: bool,
    /// The memory of `rows`, and how much of it is counted already.
    bytes: usize,
    held: Held<'a>,
}

fn bytes_of(row: &[Value]) -> usize {
    row_bytes(row.len()) + row.iter().map(heap).sum::<usize>()
}

impl TopRows<'_> {
    fn trim(&mut self) {
        sort_rows(&mut self.rows, self.keys);
        self.rows.truncate(self.keep);
        self.full = self.rows.len() == self.keep;
        self.bytes = self.rows.iter().map(|r| bytes_of(r)).sum();
    }

    /// Cheap pre-check on the first key: is row `i` certainly not in the top?
    fn loses(&self, first: Option<&Vector>, i: usize) -> bool {
        let (true, Some(k), Some(v)) = (self.full, self.keys.first(), first) else { return false };
        let Some(bound) = self.keep.checked_sub(1).map(|n| &self.rows[n][k.column]) else {
            return true;
        };
        if v.valid.as_ref().is_some_and(|v| !get_bit(v, i)) {
            return false;
        }
        let o = match (&v.data, bound) {
            (Data::I64(d), Value::Int64(x)) => d[i].cmp(x),
            (Data::F64(d), Value::Float64(x)) => cmp_f64(d[i], *x),
            _ => return false,
        };
        if k.descending { o.is_lt() } else { o.is_gt() }
    }
}

impl<'a> Partial<'a> for TopRows<'a> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let first = self.keys.first().map(|k| {
            let v = &b.cols[k.column];
            if v.is_narrow() { Cow::Owned(v.settle(b.len, Some(&b.sel), self.simd)) } else { Cow::Borrowed(v) }
        });
        k::for_each_set(&b.sel, |i| {
            if !self.loses(first.as_deref(), i) {
                let row: Vec<_> = b.cols.iter().map(|c| c.value(i)).collect();
                self.bytes += bytes_of(&row);
                self.rows.push(row);
                if self.rows.len() >= 2 * self.keep + 256 {
                    self.trim();
                }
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
