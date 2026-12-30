//! Sorting and top-N, and materialising rows for them and for the final result.

use super::*;

const MAX_TOP_ROWS: usize = 10_000;
const MIN_PARALLEL_SORT: usize = 20_000;

impl<'a> Exec<'a> {
    /// Materialise a sub-plan as rows, for sorting and for the final result.
    pub(super) fn rows(&self, node: &'a Node) -> Result<Vec<Vec<Value>>> {
        match node {
            Node::Sort { keys, input } => {
                let mut rows = self.rows(input)?;
                self.sort(&mut rows, keys);
                Ok(rows)
            }
            Node::Limit { count, input } => {
                let Node::Sort { keys, input } = &**input else { unreachable!("validated limit") };
                let keep = usize::try_from(*count).unwrap_or(usize::MAX);
                if keep > MAX_TOP_ROWS {
                    let mut rows = self.rows(input)?;
                    self.sort(&mut rows, keys);
                    rows.truncate(keep);
                    return Ok(rows);
                }
                let p = self.pipeline(input, &vec![true; self.types(input)?.len()])?;
                let parts = self.fold(&p, || TopRows { keys, keep, rows: vec![], full: false })?;
                let mut rows: Vec<_> = parts.into_iter().flat_map(|p| p.rows).collect();
                sort_rows(&mut rows, keys);
                rows.truncate(keep);
                Ok(rows)
            }
            _ => {
                let chunks = self.chunks(node)?;
                let row = |c: &Chunk, i| c.cols.iter().map(|v| v.value(i)).collect();
                Ok(chunks.iter().flat_map(|c| (0..c.len).map(move |i| row(c, i))).collect())
            }
        }
    }

    /// Sort pieces in parallel. The standard sort then merges the sorted runs.
    fn sort(&self, rows: &mut [Vec<Value>], keys: &[SortKey]) {
        if self.opts.threads > 1 && rows.len() >= MIN_PARALLEL_SORT {
            let piece = rows.len().div_ceil(self.opts.threads);
            std::thread::scope(|s| {
                rows.chunks_mut(piece).for_each(|c| {
                    s.spawn(|| sort_rows(c, keys));
                });
            });
        }
        sort_rows(rows, keys);
    }

}

/// Keeps the first `keep` rows in sort order, in bounded memory.
struct TopRows<'a> {
    keys: &'a [SortKey],
    keep: usize,
    rows: Vec<Vec<Value>>,
    /// Once set, the last of the first `keep` rows is a bound for new ones.
    full: bool,
}

impl TopRows<'_> {
    fn trim(&mut self) {
        sort_rows(&mut self.rows, self.keys);
        self.rows.truncate(self.keep);
        self.full = self.rows.len() == self.keep;
    }

    /// Cheap pre-check on the first key: is row `i` certainly not in the top?
    fn loses(&self, b: &Batch, i: usize) -> bool {
        let (true, Some(k)) = (self.full, self.keys.first()) else { return false };
        let Some(bound) = self.keep.checked_sub(1).map(|n| &self.rows[n][k.column]) else {
            return true;
        };
        let v = &b.cols[k.column];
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
        k::for_each_set(&b.sel, |i| {
            if !self.loses(b, i) {
                self.rows.push(b.cols.iter().map(|c| c.value(i)).collect());
                if self.rows.len() >= 2 * self.keep + 256 {
                    self.trim();
                }
            }
        });
        Ok(())
    }
}

