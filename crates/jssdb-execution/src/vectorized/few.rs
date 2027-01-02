//! Sums of few groups.
//!
//! If the packed keys take few values, they are the places of arrays that lie in the caches. There a worker adds up all
//! aggregates at once: each group has lanes of 64 bits, and four of them are added with one instruction. Now
//! and then the sums are passed on to `Groups`.
//!
//! All lanes are integers, so nothing is rounded:
//!
//! - one counts rows,
//! - an integer is a lane, as long as it is small enough to be added `FULL` times,
//! - a float is split into two or three multiples of fixed numbers, see `k::split`.
//!
//! What does not fit these rules, such as NaN or floats of very different sizes, takes the usual way, batch by batch.

use super::group::Groups;
use super::states::GroupState;
use super::*;

/// More keys would not fit the caches.
const MOST: usize = k::PLACES;
/// Rows that are added at once, so few that their lanes fit the smallest cache. A multiple of 64.
const ROWS: usize = 512;
/// Rows of a group that the lanes can take.
const FULL: usize = k::SPLIT_TIMES;
/// Integers must be below this, and above its negative.
const LARGE: u64 = (1 << 63) / FULL as u64;

/// What a lane adds up. The numbers are those of aggregates.
#[derive(Clone, Copy, PartialEq)]
enum Lane {
    Rows,
    /// Rows with a value that was added here. Without this lane, these are all.
    With(usize),
    Int(usize),
    /// One of the parts of a float.
    Part(usize, usize),
}

struct Sum {
    func: AggFunc,
    float: bool,
    /// Whether there is a lane `With`.
    with: bool,
    /// How many of the three parts of a float have a lane.
    parts: usize,
    /// For which floats are split.
    exponent: i64,
}

pub(super) struct Few {
    /// All keys are below.
    size: usize,
    aggs: Vec<Sum>,
    lanes: Vec<Lane>,
    /// Four lanes each.
    sums: Vec<Box<[[u64; 4]; MOST]>>,
    /// How often that was done.
    arranged: usize,
    /// A group has at most so many rows in the lanes.
    most_rows: usize,
    /// The live rows that are being added, counted from the first of these `ROWS` on, and their keys.
    picks: Vec<u16>,
    ids: Vec<u16>,
    /// The packed keys of a batch. Only kept here to use the memory again.
    pub(super) keys: Vec<u16>,
    /// How many times `ROWS` rows were added, and how many of these had numbers that did not fit.
    added: usize,
    unfit: usize,
    /// What is to be added, `ROWS` values for each lane.
    values: Vec<[u64; ROWS]>,
    floats: Vec<f64>,
}

/// Some of up to `ROWS` rows: those in the list, or as many as there are ids if there is no list.
#[derive(Clone, Copy)]
struct Rows<'r> {
    /// The first of them.
    start: usize,
    picks: Option<&'r [u16]>,
    ids: &'r [u16],
}

impl Rows<'_> {
    /// Put these values of a batch in a row.
    #[inline(always)]
    fn take<T: Copy, O>(self, d: &[T], out: &mut [O], f: impl Fn(T) -> O) {
        let d = &d[self.start..];
        match self.picks {
            None => out.iter_mut().zip(&d[..self.ids.len()]).for_each(|(o, x)| *o = f(*x)),
            Some(picks) => out.iter_mut().zip(picks).for_each(|(o, i)| *o = f(d[usize::from(*i)])),
        }
    }

    fn place(self, at: usize) -> usize {
        self.picks.map_or(at, |p| usize::from(p[at]))
    }
}

impl Few {
    /// For packed keys below `size`. `None` if there are too many, or if an aggregate is none of those known here.
    pub(super) fn new(size: u64, aggs: &[Aggregate], args: &[Option<DataType>]) -> Option<Few> {
        let known = |(a, t): (&Aggregate, &Option<DataType>)| match (a.func, t) {
            (AggFunc::Count, _) | (AggFunc::Sum, Some(DataType::Int64 | DataType::Float64)) => {
                Some(Sum { func: a.func, float: *t == Some(DataType::Float64), with: false, parts: 1, exponent: i64::MIN })
            }
            _ => None,
        };
        if size > MOST as u64 {
            return None;
        }
        let aggs = aggs.iter().zip(args).map(known).collect::<Option<_>>()?;
        let mut few = Few {
            size: size as usize, aggs, lanes: vec![], sums: vec![], arranged: 0, most_rows: 0,
            picks: vec![], ids: vec![], keys: vec![], added: 0, unfit: 0, values: vec![], floats: vec![],
        };
        few.arrange();
        Some(few)
    }

    /// Set up empty lanes.
    fn arrange(&mut self) {
        self.lanes = vec![Lane::Rows];
        for (i, a) in self.aggs.iter().enumerate() {
            self.lanes.extend(a.with.then_some(Lane::With(i)));
            match a.func {
                AggFunc::Sum if a.float => self.lanes.extend((0..a.parts).map(|p| Lane::Part(i, p))),
                AggFunc::Sum => self.lanes.push(Lane::Int(i)),
                _ => {}
            }
        }
        let fours = self.lanes.len().div_ceil(4);
        let empty = || vec![[0; 4]; MOST].into_boxed_slice().try_into().unwrap_or_else(|_| unreachable!("so many were made"));
        self.sums.resize_with(fours, empty);
        self.values.resize(4 * fours, [0; ROWS]);
        self.values[0].fill(1);
        self.arranged += 1;
    }

    /// Change the lanes of an aggregate.
    fn change(&mut self, groups: &mut Groups, change: impl FnOnce(&mut Self)) {
        self.drain(groups, 0);
        change(self);
        self.arrange();
    }

    /// Whether the usual way is faster, because this would take it again and again.
    pub(super) fn is_unsuited(&self) -> bool {
        self.unfit >= 64 && self.unfit > self.added / 4
    }

    /// Add the live rows of a batch.
    pub(super) fn add<'a>(&mut self, groups: &mut Groups<'a>, sel: &[u64], keys: &[u16], args: &[Option<Vector<'a>>]) {
        let (mut picks, mut ids) = (std::mem::take(&mut self.picks), std::mem::take(&mut self.ids));
        // Aggregates whose values do not fit here.
        let mut apart: Vec<(usize, &Vector)> = vec![];
        for start in (0..keys.len()).step_by(ROWS) {
            let end = keys.len().min(start + ROWS);
            let live = &sel[start / 64..end.div_ceil(64)];
            let keys = &keys[start..end];
            picks.clear();
            ids.clear();
            let live_rows = k::count(live) as usize;
            if live_rows == 0 {
                continue;
            }
            let all = live_rows == keys.len();
            if !all {
                k::for_each_set(live, |i| picks.push(i as u16));
                ids.extend(picks.iter().map(|i| keys[usize::from(*i)]));
            }
            let ids = if all { keys } else { &ids[..] };
            assert!(ids.iter().fold(0, |most, id| most.max(*id)) < self.size as u16, "a key outside its bounds");
            if self.most_rows + ids.len() > FULL {
                // Most groups have fewer. Those that have many must go, or else this would come again soon.
                self.drain(groups, FULL / 2);
                self.most_rows = self.sums[0][..self.size].iter().map(|s| s[0] as usize).max().unwrap_or(0);
            }
            let rows = Rows { start, picks: (!all).then_some(&picks[..]), ids };
            loop {
                let arranged = self.arranged;
                apart.clear();
                for (a, v) in args.iter().enumerate().filter_map(|(a, v)| Some((a, v.as_ref()?))) {
                    if !self.fill(groups, a, v, rows) {
                        apart.push((a, v));
                    }
                }
                // If lanes were added, those filled before are elsewhere now.
                if self.arranged == arranged {
                    break;
                }
            }
            for (a, v) in &apart {
                let place = |at| Some(start + rows.place(at)).filter(|i| v.valid.as_ref().is_none_or(|b| get_bit(b, *i)));
                groups.add_few(*a, v, &place, ids);
            }
            self.added += 1;
            self.unfit += usize::from(!apart.is_empty());
            self.most_rows += ids.len();
            for (four, sums) in self.values.as_chunks().0.iter().zip(&mut self.sums) {
                k::add_lanes(ids, four, sums, groups.simd);
            }
        }
        (self.picks, self.ids) = (picks, ids);
    }

    fn lane(&self, lane: Lane) -> usize {
        self.lanes.iter().position(|l| *l == lane).expect("it was arranged")
    }

    /// Put the values of an aggregate into its lanes. If that is not possible, nothing will be added for it, and the result
    /// is false.
    fn fill<'a>(&mut self, groups: &mut Groups<'a>, a: usize, v: &Vector<'a>, rows: Rows) -> bool {
        let n = rows.ids.len();
        let fits = self.aggs[a].func == AggFunc::Count || self.numbers(groups, a, v, rows);
        if (v.valid.is_some() || !fits) && !self.aggs[a].with {
            self.change(groups, |few| few.aggs[a].with = true);
        }
        if !self.aggs[a].with {
            return fits;
        }
        for (lane, values) in self.lanes.iter().zip(&mut self.values) {
            let values = &mut values[..n];
            match lane {
                Lane::With(i) if *i == a => values.fill(1),
                Lane::Int(i) | Lane::Part(i, _) if *i == a => {}
                _ => continue,
            }
            match &v.valid {
                _ if !fits => values.fill(0),
                Some(valid) => {
                    let null = |at: usize| !get_bit(valid, rows.start + rows.place(at));
                    values.iter_mut().enumerate().filter(|(at, _)| null(*at)).for_each(|(_, x)| *x = 0);
                }
                None => {}
            }
        }
        fits
    }

    /// Put numbers into their lanes, or say that this is not possible. A NULL can be any number.
    fn numbers<'a>(&mut self, groups: &mut Groups<'a>, a: usize, v: &Vector<'a>, rows: Rows) -> bool {
        let n = rows.ids.len();
        if !self.aggs[a].float {
            let lane = self.lane(Lane::Int(a));
            let out = &mut self.values[lane][..n];
            match &v.data {
                Data::I64(d) => rows.take(d, out, |x| x as u64),
                Data::NarrowI64(d, from) if rows.picks.is_none() => k::lane(d, from + rows.start, out, groups.simd),
                Data::NarrowI64(d, from) => {
                    let base = d.base() as u64;
                    each_width!(d.codes(), c => rows.take(&c[*from..], out, |x| base.wrapping_add(u64::from(x))));
                }
                Data::ConstI64(c) => out.fill(*c as u64),
                _ => unreachable!("validated aggregate"),
            }
            return out.iter().fold(0, |all, x| all | (*x ^ (*x as i64 >> 63) as u64)) < LARGE;
        }
        let mut floats = std::mem::take(&mut self.floats);
        floats.resize(ROWS, 0.0);
        match &v.data {
            Data::F64(d) => rows.take(d, &mut floats, |x| x),
            Data::NarrowF64(d, from) => match rows.picks {
                None => floats[..n].copy_from_slice(&k::floats(d, from + rows.start..from + rows.start + n, groups.simd)),
                Some(picks) => floats.iter_mut().zip(picks).for_each(|(o, i)| *o = d.get(from + rows.start + usize::from(*i))),
            },
            Data::ConstF64(c) => floats[..n].fill(*c),
            _ => unreachable!("validated aggregate"),
        }
        let fits = self.split(groups, a, &floats[..n]);
        self.floats = floats;
        fits
    }

    fn split(&mut self, groups: &mut Groups, a: usize, floats: &[f64]) -> bool {
        let Some(exponent) = k::exponent(floats, self.aggs[a].exponent, groups.simd) else { return false };
        if exponent != self.aggs[a].exponent {
            // What is there was split in another way.
            self.change(groups, |few| few.aggs[a].exponent = exponent);
        }
        loop {
            let (first, parts) = (self.lane(Lane::Part(a, 0)), self.aggs[a].parts);
            if k::split(floats, exponent, &mut self.values[first..first + parts], groups.simd) {
                return true;
            }
            if parts == k::MOST_PARTS {
                return false;
            }
            self.change(groups, |few| few.aggs[a].parts += 1);
        }
    }

    /// Pass on all groups with more than `above` rows. They begin anew.
    pub(super) fn drain(&mut self, groups: &mut Groups, above: usize) {
        for key in 0..self.size {
            if self.sums[0][key][0] <= above as u64 {
                continue;
            }
            let sums: Vec<u64> = self.sums.iter_mut().flat_map(|four| std::mem::take(&mut four[key])).collect();
            let id = groups.few_id(key);
            let mut with = vec![sums[0]; self.aggs.len()];
            for (lane, sum) in self.lanes.iter().zip(&sums) {
                if let Lane::With(a) = lane {
                    with[*a] = *sum;
                }
            }
            for ((a, state), with) in self.aggs.iter().zip(&mut groups.states).zip(&with) {
                match state {
                    GroupState::Count(c) if a.func == AggFunc::Count => c[id] += *with as i64,
                    GroupState::SumFloat(s) => s.some[id] |= *with > 0,
                    _ => {}
                }
            }
            for (lane, sum) in self.lanes.iter().zip(&sums) {
                match lane {
                    Lane::Int(a) if with[*a] > 0 => {
                        let GroupState::SumInt(s) = &mut groups.states[*a] else { unreachable!("made for the same aggregates") };
                        s.add(id, *sum as i64);
                    }
                    Lane::Part(a, part) if with[*a] > 0 => {
                        let GroupState::SumFloat(s) = &mut groups.states[*a] else { unreachable!("made for the same aggregates") };
                        s.put(id, k::joined(*sum as i64, self.aggs[*a].exponent, *part));
                    }
                    _ => {}
                }
            }
        }
        if above == 0 {
            self.most_rows = 0;
        }
    }
}
