//! Window functions. The input is sorted by partition and order, and then one pass over
//! the rows computes each function.

use super::sort::{Entry, compare_values, float, int, is_null, take};
use super::*;
use jssdb_jqir::{WindowFunc, Windowed};
use std::ops::Range;

/// Set on the first row of a partition or of a group of peers.
const PARTITION: u8 = 1;
const PEERS: u8 = 2;
const NONE: usize = usize::MAX;

/// The sorted input.
struct Sorted<'c, 'a> {
    chunks: &'c [Chunk<'a>],
    rows: Vec<Entry>,
    starts: Vec<u8>,
}

/// One value for each row.
enum Output {
    Int(Vec<i64>),
    /// Sums and which of them have a value.
    Ints(Vec<i64>, Vec<bool>),
    Floats(Vec<f64>, Vec<bool>),
    /// The values of the argument in other rows, or `NONE`.
    Pick(Vec<usize>),
}

impl<'a> Exec<'a> {
    pub(super) fn window(
        &self,
        partition: &[usize],
        order: &[SortKey],
        funcs: &[Windowed],
        input: &'a Node,
    ) -> Result<Vec<Chunk<'a>>> {
        self.windows(self.chunks(input)?, &self.types(input)?, partition, order, funcs)
    }

    /// The same over columns of these types.
    pub(super) fn windows(
        &self,
        chunks: Vec<Chunk<'a>>,
        types: &[DataType],
        partition: &[usize],
        order: &[SortKey],
        funcs: &[Windowed],
    ) -> Result<Vec<Chunk<'a>>> {
        let first = partition.iter().map(|c| SortKey { column: *c, descending: false, nulls_first: false });
        let keys: Vec<_> = first.chain(order.iter().copied()).collect();
        let mut chunks = if keys.is_empty() && !funcs.iter().any(|w| w.func.is_positional()) {
            chunks
        } else {
            self.sorted(chunks, &keys, 0..usize::MAX, types)?
        };
        let total: usize = chunks.iter().map(|c| c.len).sum();
        // Positions, flags, and one function at a time with its values.
        let _held = self.memory.hold(total * (size_of::<Entry>() + 1 + 9))?;
        let mut columns: Vec<Vec<Vector<'a>>> = chunks.iter().map(|_| vec![]).collect();
        let mut held: Vec<Held<'a>> = chunks.iter().map(|_| self.memory.nothing()).collect();
        let input = Sorted::new(&chunks, partition, order, self.cancel)?;
        for w in funcs {
            let values = input.compute(w, self.cancel)?;
            let ty = w.arg.map(|c| types[c]);
            let mut at = 0;
            for (i, c) in chunks.iter().enumerate() {
                self.cancel.check()?;
                let range = at..at + c.len;
                at = range.end;
                held[i].add(c.len * Gathered::width(Some(ty.unwrap_or(DataType::Int64))))?;
                let v = input.vector(&values, w, ty, range);
                held[i].add(if matches!(v.data, Data::Str(_) | Data::Flat(..)) { v.bytes() } else { 0 })?;
                columns[i].push(v);
            }
        }
        drop(input);
        for ((c, new), more) in chunks.iter_mut().zip(columns).zip(held) {
            c.cols.extend(new);
            c._held.join(more);
        }
        Ok(chunks)
    }
}

impl<'c, 'a> Sorted<'c, 'a> {
    fn new(chunks: &'c [Chunk<'a>], partition: &[usize], order: &[SortKey], cancel: &Cancel) -> Result<Self> {
        let mut rows = Vec::with_capacity(chunks.iter().map(|c| c.len).sum());
        for (i, c) in chunks.iter().enumerate() {
            let len = u32::try_from(c.len).map_err(|_| Error::ResourceLimit("window input exceeds 2^32 rows per thread".into()))?;
            rows.extend((0..len).map(|row| Entry { prefix: 0, chunk: i as u32, row }));
        }
        let same = |a: &Entry, b: &Entry, c: usize| {
            let (x, y) = (&chunks[a.chunk as usize].cols[c], &chunks[b.chunk as usize].cols[c]);
            let (i, j) = (a.row as usize, b.row as usize);
            match (is_null(x, i), is_null(y, j)) {
                (false, false) => compare_values(&x.data, i, &y.data, j).is_eq(),
                (x, y) => x == y,
            }
        };
        let mut starts = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            cancel.check_at(i)?;
            let before = i.checked_sub(1).map(|i| &rows[i]);
            starts.push(match before {
                Some(b) if partition.iter().all(|c| same(b, row, *c)) => {
                    if order.iter().all(|k| same(b, row, k.column)) { 0 } else { PEERS }
                }
                _ => PARTITION | PEERS,
            });
        }
        Ok(Sorted { chunks, rows, starts })
    }

    /// The end of the partition or the group of peers that contains row `i`.
    fn end(&self, i: usize, flag: u8) -> usize {
        let more = self.starts[i + 1..].iter().position(|s| s & flag != 0);
        more.map_or(self.rows.len(), |n| i + 1 + n)
    }

    fn compute(&self, w: &Windowed, cancel: &Cancel) -> Result<Output> {
        let n = self.rows.len();
        let distance = |d: u64| usize::try_from(d).unwrap_or(usize::MAX);
        match w.func {
            WindowFunc::RowNumber | WindowFunc::Rank | WindowFunc::DenseRank => {
                let (mut number, mut rank, mut dense) = (0, 0, 0);
                let next = |start: &u8| {
                    if start & PARTITION != 0 {
                        (number, dense) = (0, 0);
                    }
                    number += 1;
                    if start & PEERS != 0 {
                        (rank, dense) = (number, dense + 1);
                    }
                    match w.func {
                        WindowFunc::RowNumber => number,
                        WindowFunc::Rank => rank,
                        _ => dense,
                    }
                };
                Ok(Output::Int(self.starts.iter().map(next).collect()))
            }
            WindowFunc::Lag(d) | WindowFunc::Lead(d) => {
                let (d, back) = (distance(d), matches!(w.func, WindowFunc::Lag(_)));
                let mut out = Vec::with_capacity(n);
                while out.len() < n {
                    cancel.check()?;
                    let part = out.len()..self.end(out.len(), PARTITION);
                    out.extend(part.clone().map(|i| {
                        let at = if back { i.checked_sub(d) } else { i.checked_add(d) };
                        at.filter(|j| part.contains(j)).unwrap_or(NONE)
                    }));
                }
                Ok(Output::Pick(out))
            }
            WindowFunc::Aggregate(f) => self.aggregate(f, w.arg, true, cancel),
            WindowFunc::Running(f) => self.aggregate(f, w.arg, false, cancel),
        }
    }

    /// An aggregate from the start of the partition to each row, or to its last peer.
    fn aggregate(&self, f: AggFunc, arg: Option<usize>, peers: bool, cancel: &Cancel) -> Result<Output> {
        let n = self.rows.len();
        // A row's value of the argument, unless it is NULL.
        let value = |i: usize| {
            let (e, c) = (&self.rows[i], arg.expect("validated argument"));
            let v = &self.chunks[e.chunk as usize].cols[c];
            (!is_null(v, e.row as usize)).then_some((&v.data, e.row as usize))
        };
        // Call `add` for each row and `emit` with the rows that see all of those so far.
        let run = |add: &mut dyn FnMut(usize, bool), emit: &mut dyn FnMut(usize) -> Result<()>| {
            let mut at = 0;
            while at < n {
                let end = if peers { self.end(at, PEERS) } else { at + 1 };
                for (i, start) in (at..end).zip(&self.starts[at..end]) {
                    cancel.check_at(i)?;
                    add(i, start & PARTITION != 0);
                }
                emit(end - at)?;
                at = end;
            }
            Ok::<_, Error>(())
        };
        let count = std::cell::Cell::new(0i64);
        let mut some = Vec::new();
        if f == AggFunc::Count {
            let mut out = Vec::with_capacity(n);
            let add = &mut |i, new| {
                let one = arg.is_none() || value(i).is_some();
                count.set(if new { 0 } else { count.get() } + i64::from(one));
            };
            run(add, &mut |rows| {
                out.resize(out.len() + rows, count.get());
                Ok(())
            })?;
            return Ok(Output::Int(out));
        }
        if matches!(f, AggFunc::Min | AggFunc::Max) {
            let best = std::cell::Cell::new(NONE);
            let mut out = Vec::with_capacity(n);
            let add = &mut |i, new| {
                if new {
                    best.set(NONE);
                }
                let Some((x, xi)) = value(i) else { return };
                let better = value_or(best.get(), &value).is_none_or(|(y, yi)| {
                    let o = compare_values(x, xi, y, yi);
                    if f == AggFunc::Min { o.is_lt() } else { o.is_gt() }
                });
                if better {
                    best.set(i);
                }
            };
            run(add, &mut |rows| {
                out.resize(out.len() + rows, best.get());
                Ok(())
            })?;
            return Ok(Output::Pick(out));
        }
        some.reserve_exact(n);
        let float_sum = self.chunks.iter().any(|c| matches!(c.cols[arg.expect("validated argument")].data, Data::F64(_) | Data::ConstF64(_)));
        if float_sum {
            let sum = std::cell::RefCell::new(ExactSum::new());
            let mut out = Vec::with_capacity(n);
            let add = &mut |i, new| {
                if new {
                    count.set(0);
                    *sum.borrow_mut() = ExactSum::new();
                }
                if let Some((d, i)) = value(i) {
                    count.set(count.get() + 1);
                    sum.borrow_mut().add(float(d, i));
                }
            };
            run(add, &mut |rows| {
                out.resize(out.len() + rows, sum.borrow().finish());
                some.resize(out.len(), count.get() > 0);
                Ok(())
            })?;
            return Ok(Output::Floats(out, some));
        }
        let sum = std::cell::Cell::new(0i128);
        let mut out = Vec::with_capacity(n);
        let add = &mut |i, new| {
            if new {
                count.set(0);
                sum.set(0);
            }
            if let Some((d, i)) = value(i) {
                count.set(count.get() + 1);
                sum.set(sum.get() + i128::from(int(d, i)));
            }
        };
        run(add, &mut |rows| {
            out.resize(out.len() + rows, i64::try_from(sum.get()).map_err(|_| Error::Overflow)?);
            some.resize(out.len(), count.get() > 0);
            Ok(())
        })?;
        Ok(Output::Ints(out, some))
    }

    /// The part of a result that belongs to the rows of one chunk.
    fn vector(&self, all: &Output, w: &Windowed, ty: Option<DataType>, range: Range<usize>) -> Vector<'a> {
        let bits = |some: &[bool]| {
            let some = &some[range.clone()];
            some.contains(&false).then(|| k::pack(some.len(), |i| some[i]).into())
        };
        match all {
            Output::Int(v) => Vector { data: Data::I64(v[range].to_vec().into()), valid: None },
            Output::Ints(v, some) => Vector { data: Data::I64(v[range.clone()].to_vec().into()), valid: bits(some) },
            Output::Floats(v, some) => Vector { data: Data::F64(v[range.clone()].to_vec().into()), valid: bits(some) },
            Output::Pick(from) => {
                let from = &from[range.clone()];
                // Any row will do where there is no value.
                let rows: Vec<_> = from.iter().zip(range).map(|(f, i)| self.rows[if *f == NONE { i } else { *f }]).collect();
                let mut v = take(self.chunks, w.arg.expect("validated argument"), ty.expect("validated argument"), &rows);
                if from.contains(&NONE) {
                    v.valid = Some(k::pack(rows.len(), |i| from[i] != NONE && !is_null(&v, i)).into());
                }
                if let (Data::F64(d), WindowFunc::Aggregate(_) | WindowFunc::Running(_)) = (&mut v.data, w.func) {
                    d.to_mut().iter_mut().for_each(|x| *x = canonical_f64(*x));
                }
                v
            }
        }
    }
}

fn value_or<'v, T>(i: usize, value: &impl Fn(usize) -> Option<(&'v T, usize)>) -> Option<(&'v T, usize)> {
    if i == NONE { None } else { value(i) }
}
