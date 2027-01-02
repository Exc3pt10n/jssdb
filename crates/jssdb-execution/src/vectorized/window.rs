//! Window functions. The input is sorted by partition and order, and then one pass over
//! the rows computes each function.

use super::sort::{Entry, compare_values, float, int, is_null, take};
use super::*;
use jssdb_jqir::{Edge, Frame, FrameFunc, FrameUnit, WindowFunc, Windowed};
use std::collections::VecDeque;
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
    /// Not computed yet, since it can need much memory.
    Texts,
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
        // A frame can need a number for the peers of each row and a queue of all rows.
        let framed = if funcs.iter().any(|w| matches!(w.func, WindowFunc::Framed(..))) { 16 } else { 0 };
        let _held = self.memory.hold(total * (size_of::<Entry>() + 1 + 9 + framed))?;
        let mut columns: Vec<Vec<Vector<'a>>> = chunks.iter().map(|_| vec![]).collect();
        let mut held: Vec<Held<'a>> = chunks.iter().map(|_| self.memory.nothing()).collect();
        let input = Sorted::new(&chunks, partition, order, self.cancel)?;
        for w in funcs {
            let values = input.compute(w, order, self.cancel)?;
            let ty = w.arg.map(|c| types[c]);
            let mut at = 0;
            for (i, c) in chunks.iter().enumerate() {
                self.cancel.check()?;
                let range = at..at + c.len;
                at = range.end;
                held[i].add(c.len * Gathered::width(Some(ty.unwrap_or(DataType::Int64))))?;
                let v = if matches!(values, Output::Texts) {
                    input.collected(w.arg.expect("validated argument"), range, &mut held[i], self.cancel)?
                } else {
                    input.vector(&values, w, ty, range)
                };
                held[i].add(if !matches!(values, Output::Texts) && matches!(v.data, Data::Str(_) | Data::Flat(..)) { v.bytes() } else { 0 })?;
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

    fn compute(&self, w: &Windowed, order: &[SortKey], cancel: &Cancel) -> Result<Output> {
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
            WindowFunc::Framed(f, frame) => self.framed(f, w.arg, frame, order, cancel),
            WindowFunc::Collect => Ok(Output::Texts),
        }
    }

    /// A row's value in a column, unless it is NULL.
    fn value(&self, i: usize, column: usize) -> Option<(&Data<'a>, usize)> {
        let e = &self.rows[i];
        let v = &self.chunks[e.chunk as usize].cols[column];
        (!is_null(v, e.row as usize)).then_some((&v.data, e.row as usize))
    }

    /// Call `next` for each row with the rows of its frame and whether a partition begins. Within a partition
    /// neither end of the frames ever moves back.
    fn frames(
        &self,
        f: Frame,
        order: &[SortKey],
        cancel: &Cancel,
        mut next: impl FnMut(usize, Range<usize>, bool) -> Result<()>,
    ) -> Result<()> {
        let far = [f.from, f.to].iter().any(|e| matches!(e, Edge::Near(n) if *n != 0));
        // Without a distance a range ends with peers, whatever their types.
        let by_value = f.unit == FrameUnit::Range && far;
        let mut groups = Vec::new();
        if f.unit != FrameUnit::Rows && !by_value {
            groups.reserve_exact(self.rows.len());
            let mut n = 0i64;
            groups.extend(self.starts.iter().map(|s| {
                n += i64::from(s & PEERS != 0);
                n
            }));
        }
        // Where a row is, in the units of the distances.
        let place = |i: usize| match f.unit {
            FrameUnit::Rows => i as i128,
            _ if !by_value => i128::from(groups[i]),
            _ => match self.value(i, order[0].column) {
                Some((d, i)) => i128::from(int(d, i)) * if order[0].descending { -1 } else { 1 },
                None => if order[0].nulls_first { i128::MIN } else { i128::MAX },
            },
        };
        // NULLs are only near each other.
        let target = |at: i128, n: i64| if at == i128::MIN || at == i128::MAX { at } else { at + i128::from(n) };
        let mut start = 0;
        while start < self.rows.len() {
            let end = self.end(start, PARTITION);
            let (mut from, mut to) = (start, start);
            for i in start..end {
                cancel.check_at(i)?;
                let at = place(i);
                match f.from {
                    Edge::First => {}
                    Edge::Near(n) => {
                        let first = target(at, n);
                        while from < end && place(from) < first {
                            from += 1;
                        }
                    }
                    Edge::Last => from = end,
                }
                match f.to {
                    Edge::First => {}
                    Edge::Near(n) => {
                        let last = target(at, n);
                        while to < end && place(to) <= last {
                            to += 1;
                        }
                    }
                    Edge::Last => to = end,
                }
                next(i, from..to.max(from), i == start)?;
            }
            start = end;
        }
        Ok(())
    }

    /// A function over the rows of a frame.
    fn framed(&self, f: FrameFunc, arg: Option<usize>, frame: Frame, order: &[SortKey], cancel: &Cancel) -> Result<Output> {
        let n = self.rows.len();
        let value = |i: usize| self.value(i, arg.expect("validated argument"));
        let mut picked = Vec::new();
        match f {
            FrameFunc::First(false) | FrameFunc::Last(false) | FrameFunc::Nth(_) => {
                picked.reserve_exact(n);
                self.frames(frame, order, cancel, |_, rows, _| {
                    let at = match f {
                        FrameFunc::Nth(n) => usize::try_from(n - 1).ok().and_then(|n| rows.start.checked_add(n)),
                        FrameFunc::Last(_) => rows.end.checked_sub(1),
                        _ => Some(rows.start),
                    };
                    picked.push(at.filter(|i| rows.contains(i)).unwrap_or(NONE));
                    Ok(())
                })?;
                return Ok(Output::Pick(picked));
            }
            // Rows that can still be the answer for this frame or a later one, the best first.
            FrameFunc::First(true) | FrameFunc::Last(true) | FrameFunc::Aggregate(AggFunc::Min | AggFunc::Max) => {
                picked.reserve_exact(n);
                let mut queue: VecDeque<usize> = VecDeque::new();
                let mut seen = 0;
                self.frames(frame, order, cancel, |_, rows, new| {
                    if new {
                        queue.clear();
                        seen = rows.start;
                    }
                    while queue.front().is_some_and(|i| *i < rows.start) {
                        queue.pop_front();
                    }
                    for i in seen.max(rows.start)..rows.end {
                        let Some((x, xi)) = value(i) else { continue };
                        let replaces = |j: usize| {
                            let (y, yi) = value(j).expect("not NULL");
                            match f {
                                FrameFunc::First(_) => false,
                                FrameFunc::Last(_) => true,
                                FrameFunc::Aggregate(AggFunc::Min) => compare_values(x, xi, y, yi).is_lt(),
                                _ => compare_values(x, xi, y, yi).is_gt(),
                            }
                        };
                        while queue.back().is_some_and(|j| replaces(*j)) {
                            queue.pop_back();
                        }
                        queue.push_back(i);
                    }
                    seen = seen.max(rows.end);
                    picked.push(queue.front().copied().unwrap_or(NONE));
                    Ok(())
                })?;
                return Ok(Output::Pick(picked));
            }
            FrameFunc::Aggregate(AggFunc::Count | AggFunc::Sum) => {}
            FrameFunc::Aggregate(AggFunc::Squares | AggFunc::Quantile(_) | AggFunc::LongSum | AggFunc::ArgMin | AggFunc::ArgMax) => unreachable!("no window function"),
        }
        // What is in the frame is added and what leaves it is taken away again, which is exact for floats, too.
        let sums = f == FrameFunc::Aggregate(AggFunc::Sum);
        let float_sum = sums && self.chunks.iter().any(|c| matches!(c.cols[arg.expect("validated argument")].data, Data::F64(_) | Data::ConstF64(_)));
        let (mut ints, mut floats, mut some) = (Vec::new(), Vec::new(), Vec::new());
        if float_sum { floats.reserve_exact(n) } else { ints.reserve_exact(n) }
        some.reserve_exact(if sums { n } else { 0 });
        let (mut count, mut sum, mut exact) = (0i64, 0i128, ExactSum::new());
        // NaN, infinity and its negative.
        let mut special = [0usize; 3];
        let mut held = 0..0;
        self.frames(frame, order, cancel, |_, rows, new| {
            if new {
                (count, sum, special, held) = (0, 0, [0; 3], rows.start..rows.start);
                if float_sum {
                    exact = ExactSum::new();
                }
            }
            let mut change = |i: usize, add: bool| {
                if arg.is_none() {
                    count += if add { 1 } else { -1 };
                    return;
                }
                let Some((d, i)) = value(i) else { return };
                count += if add { 1 } else { -1 };
                if !sums {
                    return;
                }
                if !float_sum {
                    let x = i128::from(int(d, i));
                    sum += if add { x } else { -x };
                    return;
                }
                let x = float(d, i);
                if x.is_finite() {
                    exact.add(if add { x } else { -x });
                    return;
                }
                let n = &mut special[if x.is_nan() { 0 } else if x > 0.0 { 1 } else { 2 }];
                if add { *n += 1 } else { *n -= 1 }
            };
            (held.start..rows.start.min(held.end)).for_each(|i| change(i, false));
            (held.end.max(rows.start)..rows.end).for_each(|i| change(i, true));
            // An empty frame can lie behind all that was seen.
            held = rows.start..rows.end.max(rows.start);
            if sums {
                some.push(count > 0);
            }
            if float_sum {
                floats.push(match special {
                    [0, 0, 0] => exact.finish(),
                    [0, _, 0] => f64::INFINITY,
                    [0, 0, _] => f64::NEG_INFINITY,
                    _ => canonical_f64(f64::NAN),
                });
            } else if sums {
                ints.push(i64::try_from(sum).map_err(|_| Error::Overflow)?);
            } else {
                ints.push(count);
            }
            Ok(())
        })?;
        Ok(if float_sum { Output::Floats(floats, some) } else if sums { Output::Ints(ints, some) } else { Output::Int(ints) })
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

    /// The texts of each partition in its first row, for the rows of one chunk.
    fn collected(&self, column: usize, range: Range<usize>, held: &mut Held, cancel: &Cancel) -> Result<Vector<'static>> {
        // Rows without a new partition get an empty text and are NULL.
        let (mut offsets, mut bytes) = (Vec::with_capacity(range.len() + 1), String::new());
        let mut some = Vec::with_capacity(range.len());
        offsets.push(0);
        for first in range {
            cancel.check_at(first)?;
            let part = if self.starts[first] & PARTITION != 0 { first..self.end(first, PARTITION) } else { first..first };
            let texts = || part.clone().filter_map(|i| self.value(i, column)).map(|(d, i)| d.text(i));
            // Accounted for before it is copied.
            let (mut len, mut any) = (0, false);
            for (i, s) in texts().enumerate() {
                cancel.check_at(i)?;
                (len, any) = (len + s.len(), true);
            }
            if len > bytes.capacity() - bytes.len() {
                let more = len.max(bytes.len());
                held.add(more)?;
                bytes.reserve_exact(more);
            }
            for (i, s) in texts().enumerate() {
                cancel.check_at(i)?;
                bytes.push_str(s);
            }
            offsets.push(bytes.len());
            some.push(any);
        }
        let valid = some.contains(&false).then(|| k::pack(some.len(), |i| some[i]).into());
        Ok(Vector { data: Flat { offsets, bytes }.into(), valid })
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
            Output::Texts => unreachable!("collected apart"),
            Output::Pick(from) => {
                let from = &from[range.clone()];
                // Any row will do where there is no value.
                let rows: Vec<_> = from.iter().zip(range).map(|(f, i)| self.rows[if *f == NONE { i } else { *f }]).collect();
                let mut v = take(self.chunks, w.arg.expect("validated argument"), ty.expect("validated argument"), &rows);
                if from.contains(&NONE) {
                    v.valid = Some(k::pack(rows.len(), |i| from[i] != NONE && !is_null(&v, i)).into());
                }
                if let (Data::F64(d), WindowFunc::Aggregate(_) | WindowFunc::Running(_) | WindowFunc::Framed(FrameFunc::Aggregate(_), _)) = (&mut v.data, w.func) {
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
