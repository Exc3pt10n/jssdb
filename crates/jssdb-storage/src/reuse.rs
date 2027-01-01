//! Memory of pieces that are no longer needed, for the next ones.
//!
//! Who reads a column in pieces needs an array of the same size for each. Getting it from the system each time means
//! that the system clears it first, which took a quarter of the time of a simple sum.
//!
//! Each thread keeps its own, and only while a `Reuse` lives on it. Since the arrays come from pieces that it held
//! at the same time, there are never more than that.

use crate::{Column, ColumnData, stored::Held};
use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

#[derive(Default)]
struct Spare {
    users: usize,
    integers: Vec<Vec<i64>>,
    floats: Vec<Vec<f64>>,
    codes: Vec<Vec<u32>>,
}

thread_local! {
    static SPARE: RefCell<Spare> = RefCell::default();
}

/// While it lives, this thread keeps the arrays of pieces given to `leave`.
pub struct Reuse {
    /// It must be dropped on the same thread.
    here: PhantomData<*const ()>,
}

impl Default for Reuse {
    fn default() -> Self {
        SPARE.with_borrow_mut(|s| s.users += 1);
        Reuse { here: PhantomData }
    }
}

impl Drop for Reuse {
    fn drop(&mut self) {
        SPARE.with_borrow_mut(|s| {
            s.users -= 1;
            if s.users == 0 {
                *s = Spare::default();
            }
        });
    }
}

impl Reuse {
    /// Keep the memory of a piece, unless somebody else has it, too.
    pub fn leave(&self, piece: Column) {
        let Held::Own(values) = piece.held else { return };
        let Ok(values) = Arc::try_unwrap(values) else { return };
        SPARE.with_borrow_mut(|s| match values.data {
            ColumnData::Int64(d) => s.integers.extend(d.into_spare()),
            ColumnData::Float64(d) => s.floats.extend(d.into_spare()),
            ColumnData::Dictionary { codes, .. } => s.codes.extend(codes.into_spare()),
            _ => {}
        });
    }
}

/// An empty array, with room if there is a spare one.
pub fn spare_integers() -> Vec<i64> {
    SPARE.with_borrow_mut(|s| s.integers.pop()).unwrap_or_default()
}

pub fn spare_floats() -> Vec<f64> {
    SPARE.with_borrow_mut(|s| s.floats.pop()).unwrap_or_default()
}

pub fn spare_codes() -> Vec<u32> {
    SPARE.with_borrow_mut(|s| s.codes.pop()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::{DataType, Value};

    #[test]
    fn memory_is_reused_only_if_nobody_else_has_it_and_only_for_a_while() {
        let piece = || Column::from_values(DataType::Int64, (0..1000).map(Value::Int64)).unwrap();
        let reuse = Reuse::default();
        let (one, other) = (piece(), piece());
        let shared = other.clone();
        reuse.leave(one);
        reuse.leave(other);
        assert!(spare_integers().capacity() >= 1000);
        assert_eq!(spare_integers().capacity(), 0);
        assert_eq!(shared.get(999), Value::Int64(999));
        // A query can run another one on its thread.
        drop(Reuse::default());
        reuse.leave(piece());
        drop(Reuse::default());
        assert!(spare_integers().capacity() >= 1000);
        reuse.leave(piece());
        drop(reuse);
        assert_eq!(spare_integers().capacity(), 0);
    }
}
