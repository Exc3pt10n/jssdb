//! Aggregates that need all values of a group at once: quantiles.
//!
//! A worker writes down each value with its group, in the order in which they come. Once it has seen all rows, it sorts
//! them by group. Merging only remembers which lists belong together, so that each value is moved twice at most.

use super::*;
use jssdb_jqir::Share;

/// Values in one piece of a log. The first pieces are smaller.
const PIECE: usize = 1 << 16;
const FIRST: usize = 1 << 8;

pub(super) struct Values {
    share: Share,
    float: bool,
    /// Without keys there is one group, and the log does not name it.
    keyed: bool,
    groups: usize,
    /// Groups and values.
    log: Vec<(Vec<u32>, Vec<i64>)>,
    /// What was in the log, by group.
    own: Option<Arc<Lists>>,
    /// Lists of other workers.
    others: Vec<Arc<Lists>>,
    /// For a group: which of `others`, and the group there.
    links: Vec<(u32, u32, u32)>,
}

/// The values of each group, floats as `order_key`.
struct Lists {
    /// One more than groups.
    starts: Vec<usize>,
    values: Vec<i64>,
}

impl Lists {
    fn of(&self, g: usize) -> &[i64] {
        &self.values[self.starts[g]..self.starts[g + 1]]
    }
}

/// The value at the place of `share`, a float as its bits.
fn pick(share: Share, float: bool, values: &mut [i64]) -> i64 {
    let (at, rest) = share.place(values.len());
    let (_, found, above) = values.select_nth_unstable(at);
    if !float {
        return *found;
    }
    let of = |key: i64| canonical_f64(from_order_key(key));
    let low = of(*found);
    if rest == 0 {
        return low.to_bits() as i64;
    }
    let next = above.iter().min().map_or(low, |n| of(*n));
    canonical_f64(share.between(low, next, rest)).to_bits() as i64
}

impl Values {
    /// Bytes for each value while it is in the log and then in a list.
    pub(super) const WIDTH: usize = 20;

    /// Bytes for each value in the log.
    fn logged(&self) -> usize {
        if self.keyed { 12 } else { 8 }
    }

    pub(super) fn new(share: Share, float: bool, keyed: bool) -> Self {
        Values { share, float, keyed, groups: usize::from(!keyed), log: vec![], own: None, others: vec![], links: vec![] }
    }

    pub(super) fn push(&mut self) {
        self.groups += 1;
    }

    /// Before up to so many values are added.
    pub(super) fn reserve(&mut self, more: usize, held: &mut Held) -> Result<()> {
        let last = self.log.last().map(|(_, values)| values);
        if last.is_none_or(|v| v.capacity() - v.len() < more) {
            let size = last.map_or(FIRST, |v| (2 * v.capacity()).min(PIECE)).max(more);
            held.add(size * self.logged())?;
            self.log.push((Vec::with_capacity(if self.keyed { size } else { 0 }), Vec::with_capacity(size)));
        }
        Ok(())
    }

    pub(super) fn update(&mut self, d: &Data, live: &[u64], ids: &[u32]) {
        let Some((groups, values)) = self.log.last_mut() else { return };
        let n = k::count(live) as usize;
        if self.keyed {
            k::for_each_set(live, |i| groups.push(ids[i]));
        }
        match d {
            Data::I64(d) => k::for_each_set(live, |i| values.push(d[i])),
            Data::F64(d) => k::for_each_set(live, |i| values.push(order_key(d[i]))),
            Data::ConstI64(c) => values.extend(std::iter::repeat_n(*c, n)),
            Data::ConstF64(c) => values.extend(std::iter::repeat_n(order_key(*c), n)),
            _ => unreachable!("validated aggregate"),
        }
    }

    /// Sort the log by group; needed before this is merged into another one.
    pub(super) fn settle(&mut self, held: &mut Held, cancel: &Cancel) -> Result<()> {
        let total: usize = self.log.iter().map(|(_, values)| values.len()).sum();
        if self.own.is_some() || total == 0 && !self.links.is_empty() {
            return Ok(());
        }
        held.add(8 * (total + self.groups + 1))?;
        let logged = self.logged();
        if !self.keyed {
            let mut values = Vec::with_capacity(total);
            for (_, some) in std::mem::take(&mut self.log) {
                cancel.check()?;
                values.extend_from_slice(&some);
                held.sub(some.capacity() * logged);
            }
            self.own = Some(Arc::new(Lists { starts: vec![0, total], values }));
            return Ok(());
        }
        let mut starts = vec![0usize; self.groups + 1];
        for (ids, _) in &self.log {
            ids.iter().for_each(|g| starts[*g as usize + 1] += 1);
        }
        for g in 0..self.groups {
            starts[g + 1] += starts[g];
        }
        // While values are placed, a start is where the next one goes, so that in the end it is that of the next group.
        let mut values = vec![0; total];
        for (ids, some) in std::mem::take(&mut self.log) {
            cancel.check()?;
            for (g, v) in ids.iter().zip(&some) {
                let at = &mut starts[*g as usize];
                values[*at] = *v;
                *at += 1;
            }
            held.sub(some.capacity() * logged);
        }
        starts.copy_within(0..self.groups, 1);
        starts[0] = 0;
        self.own = Some(Arc::new(Lists { starts, values }));
        Ok(())
    }

    /// Take all values of another one without keys.
    pub(super) fn join(&mut self, other: Values) {
        self.log.extend(other.log);
    }

    pub(super) fn merge(&mut self, id: usize, other: &Values, g: usize) {
        debug_assert!(other.links.is_empty(), "merged only once");
        let lists = other.own.as_ref().expect("settled first");
        if lists.of(g).is_empty() {
            return;
        }
        if self.others.last().is_none_or(|l| !Arc::ptr_eq(l, lists)) {
            self.others.push(lists.clone());
        }
        self.links.push((id as u32, self.others.len() as u32 - 1, g as u32));
    }

    /// Lists of others are counted there.
    pub(super) fn bytes(&self) -> usize {
        let own = self.own.as_ref().map_or(0, |l| 8 * (l.starts.capacity() + l.values.capacity()));
        let log: usize = self.log.iter().map(|(_, values)| values.capacity() * self.logged()).sum();
        own + log + self.links.capacity() * size_of::<(u32, u32, u32)>()
    }

    pub(super) fn finish(mut self, held: &mut Held, cancel: &Cancel) -> Result<Vector<'static>> {
        self.settle(held, cancel)?;
        let Values { share, float, groups, own, others, mut links, .. } = self;
        let mut own = own.map(|l| Arc::into_inner(l).expect("not merged into another one"));
        links.sort_unstable();
        let (mut out, mut some) = (Vec::with_capacity(groups), Vec::with_capacity(groups));
        let (mut scratch, mut at) = (vec![], 0);
        let mut seen = 0;
        for g in 0..groups {
            let first = at;
            while links.get(at).is_some_and(|l| l.0 as usize == g) {
                at += 1;
            }
            let mine = own.as_mut().map_or(&mut [][..], |l| &mut l.values[l.starts[g]..l.starts[g + 1]]);
            let values = if first == at {
                mine
            } else {
                let theirs = || links[first..at].iter().map(|(_, l, g)| others[*l as usize].of(*g as usize));
                let n = mine.len() + theirs().map(<[i64]>::len).sum::<usize>();
                if scratch.capacity() < n {
                    held.add(8 * n)?;
                    scratch = Vec::with_capacity(n);
                }
                scratch.clear();
                scratch.extend_from_slice(mine);
                theirs().for_each(|l| scratch.extend_from_slice(l));
                &mut scratch[..]
            };
            seen += values.len() + 1;
            if seen > PIECE {
                cancel.check()?;
                seen = 0;
            }
            some.push(!values.is_empty());
            out.push(if values.is_empty() {
                0
            } else {
                pick(share, float, values)
            });
        }
        let valid = some.contains(&false).then(|| k::pack(groups, |i| some[i]).into());
        let data = if float { Data::F64(out.into_iter().map(|x| f64::from_bits(x as u64)).collect()) } else { Data::I64(out.into()) };
        Ok(Vector { data, valid })
    }
}
