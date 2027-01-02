//! Batches of which few rows are left are made smaller, so that what follows does not go through the others again.

use super::join::gather;
use super::*;

/// How many rows a batch must have for each live one before copying these pays.
const SPARSE: usize = 16;

impl<'a> Batch<'a> {
    /// Leave only the live rows, in their order, if they are few.
    pub(super) fn compact(&mut self) {
        let live = k::count(&self.sel) as usize;
        if live * SPARSE > self.len {
            return;
        }
        let mut rows = Vec::with_capacity(live);
        k::for_each_set(&self.sel, |i| rows.push(i as u32));
        for v in &mut self.cols {
            let ty = match &v.data {
                Data::Unused => continue,
                Data::ConstI64(_) | Data::ConstF64(_) | Data::ConstStr(_) if v.valid.is_none() => continue,
                Data::I64(_) | Data::NarrowI64(..) | Data::ConstI64(_) => DataType::Int64,
                Data::F64(_) | Data::NarrowF64(..) | Data::ConstF64(_) => DataType::Float64,
                Data::Bool(_) => DataType::Bool,
                Data::Str(_) | Data::Texts(..) | Data::Flat(..) | Data::Dict(..) | Data::ConstStr(_) => DataType::Utf8,
            };
            *v = gather(v, Some(ty), &rows);
        }
        (self.len, self.sel) = (live, ones(live).into());
    }
}
