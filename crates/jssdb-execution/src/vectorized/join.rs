//! Hash join: building the index over the build side and probing it.

use super::*;

enum JoinIndex {
    /// First row for key `min + i`; used when build keys are dense integers.
    Dense { min: i64, first: Vec<u32> },
    Int(HashMap<i64, u32, IntHash>),
    Bytes(HashMap<Vec<u8>, u32, IntHash>),
}

/// Build side of a hash join: columns plus key -> first row, chained by `next`.
pub(super) struct JoinTable<'a> {
    probe_keys: Vec<usize>,
    /// Types of the output columns; `None` for those no later operator reads.
    probe_types: Vec<Option<DataType>>,
    build_types: Vec<Option<DataType>>,
    cols: Vec<Vector<'a>>,
    index: JoinIndex,
    next: Vec<u32>,
    /// No key occurs twice, so `next` need not be followed.
    unique: bool,
}

const END: u32 = u32::MAX;

/// Encode a join key, or return false if any part is NULL.
fn join_key(cols: &[Vector], keys: &[usize], i: usize, buf: &mut Vec<u8>) -> bool {
    buf.clear();
    keys.iter().all(|c| {
        encode_key(&cols[*c], i, buf);
        cols[*c].valid.as_ref().is_none_or(|v| get_bit(v, i))
    })
}

impl<'a> JoinTable<'a> {
    fn first(&self, cols: &[Vector], i: usize, buf: &mut Vec<u8>) -> u32 {
        let hit = match &self.index {
            JoinIndex::Dense { min, first } => int_at(&cols[self.probe_keys[0]], i)
                .and_then(|k| first.get((k as u64).wrapping_sub(*min as u64) as usize)),
            JoinIndex::Int(m) => int_at(&cols[self.probe_keys[0]], i).and_then(|k| m.get(&k)),
            JoinIndex::Bytes(m) => {
                join_key(cols, &self.probe_keys, i, buf).then(|| m.get(buf)).flatten()
            }
        };
        hit.copied().unwrap_or(END)
    }

    /// Join one probe batch, emitting output batches of bounded size.
    pub(super) fn probe(&self, b: &Batch<'a>, max: usize, emit: Sink<'_, 'a>) -> Result<()> {
        let (mut left, mut right, mut buf) = (Vec::new(), Vec::new(), Vec::new());
        let mut flush = |left: &mut Vec<u32>, right: &mut Vec<u32>| -> Result<()> {
            if left.is_empty() {
                return Ok(());
            }
            let l = b.cols.iter().zip(&self.probe_types).map(|(c, t)| gather(c, *t, left));
            let r = self.cols.iter().zip(&self.build_types).map(|(c, t)| gather(c, *t, right));
            let cols = l.chain(r).collect();
            let len = left.len();
            left.clear();
            right.clear();
            emit(Batch { len, cols, sel: ones(len).into() })
        };
        if self.unique {
            // At most one match per row: write every candidate and advance only on
            // a hit, because hits are often unpredictable branches.
            let live = k::count(&b.sel) as usize;
            left.resize(live + 1, 0);
            right.resize(live + 1, 0);
            let mut n = 0;
            let mut put = |i: usize, row: u32| {
                left[n] = i as u32;
                right[n] = row;
                n += usize::from(row != END);
            };
            match (&self.index, &b.cols[self.probe_keys[0]]) {
                (JoinIndex::Dense { min, first }, Vector { data: Data::I64(d), valid: None }) => {
                    k::for_each_set(&b.sel, |i| {
                        let at = (d[i] as u64).wrapping_sub(*min as u64) as usize;
                        put(i, first.get(at).copied().unwrap_or(END));
                    });
                }
                _ => k::for_each_set(&b.sel, |i| put(i, self.first(&b.cols, i, &mut buf))),
            }
            left.truncate(n);
            right.truncate(n);
            return flush(&mut left, &mut right);
        }
        for w in 0..b.sel.len() {
            let mut m = b.sel[w];
            while m != 0 {
                let i = w * 64 + m.trailing_zeros() as usize;
                m &= m - 1;
                let mut row = self.first(&b.cols, i, &mut buf);
                while row != END {
                    left.push(i as u32);
                    right.push(row);
                    if left.len() == max {
                        flush(&mut left, &mut right)?;
                    }
                    row = self.next[row as usize];
                }
            }
        }
        flush(&mut left, &mut right)
    }
}

impl<'a> Exec<'a> {
    #[allow(clippy::needless_range_loop)] // Rows index several arrays at once.
    pub(super) fn build(
        &self,
        on: &[(usize, usize)],
        right: &'a Node,
        types: &[DataType],
        read: &[bool],
        probe_types: Vec<Option<DataType>>,
        build_types: Vec<Option<DataType>>,
    ) -> Result<JoinTable<'a>> {
        let gathered: Vec<_> = types.iter().zip(read).map(|(t, r)| r.then_some(*t)).collect();
        let held = AtomicUsize::new(0);
        let p = self.pipeline(right, read)?;
        let mut parts = self.fold(&p, || self.collector(&gathered, &held))?.into_iter();
        let mut cols = parts.next().expect("at least one worker").cols;
        parts.for_each(|p| cols.iter_mut().zip(p.cols).for_each(|(a, b)| a.concat(b)));
        let count = held.into_inner();
        if count >= END as usize {
            return Err(Error::ResourceLimit("join build side exceeds 2^32 rows".into()));
        }
        let cols: Vec<Vector> = cols.into_iter().zip(&gathered).map(|(g, t)| g.finish(*t)).collect();
        let build_keys: Vec<usize> = on.iter().map(|(_, r)| *r).collect();
        let mut next = vec![END; count];
        let index = if on.len() == 1 && types[build_keys[0]] == DataType::Int64 {
            let key = |i: usize| int_at(&cols[build_keys[0]], i);
            let keys = || (0..count).filter_map(key);
            let (min, max) = (keys().min().unwrap_or(0), keys().max().unwrap_or(0));
            let range = max as i128 - min as i128 + 1;
            if range <= 4 * count as i128 + 1024 {
                let mut first = vec![END; range as usize];
                for i in 0..count {
                    if let Some(key) = key(i) {
                        let slot = &mut first[(key as i128 - min as i128) as usize];
                        next[i] = std::mem::replace(slot, i as u32);
                    }
                }
                JoinIndex::Dense { min, first }
            } else {
                let mut m = HashMap::with_capacity_and_hasher(count, IntHash::new());
                for i in 0..count {
                    if let Some(key) = key(i) {
                        next[i] = m.insert(key, i as u32).unwrap_or(END);
                    }
                }
                JoinIndex::Int(m)
            }
        } else {
            let (mut m, mut buf) = (HashMap::with_hasher(IntHash::new()), Vec::new());
            for i in 0..count {
                if join_key(&cols, &build_keys, i, &mut buf) {
                    next[i] = m.insert(buf.clone(), i as u32).unwrap_or(END);
                }
            }
            JoinIndex::Bytes(m)
        };
        let probe_keys = on.iter().map(|(l, _)| *l).collect();
        let unique = next.iter().all(|n| *n == END);
        Ok(JoinTable { probe_keys, probe_types, build_types, cols, index, next, unique })
    }
}
