//! Memory of pieces that are no longer needed, for the next ones.
//!
//! Who reads a column in pieces needs an array of the same size for each. Getting it from the system each time means
//! that the system clears it first, which took a quarter of the time of a simple sum.
//!
//! Each thread keeps its own, and only while a `Reuse` lives on it. Not every piece is made from a spare array, so
//! what nobody took is given back before others are kept. There are never more than one call of `leave` brought.

use crate::{Codes, Column, ColumnData, Narrow, stored::Held};
use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

#[derive(Default)]
struct Spare {
    users: usize,
    integers: Vec<Vec<i64>>,
    floats: Vec<Vec<f64>>,
    codes: Vec<Vec<u32>>,
    shorts: Vec<Vec<u16>>,
    bytes: Vec<Vec<u8>>,
}

impl Spare {
    fn narrow(&mut self, n: Narrow) {
        match n.codes {
            Codes::U8(d) => self.bytes.extend(d.into_spare()),
            Codes::U16(d) => self.shorts.extend(d.into_spare()),
            Codes::U32(d) => self.codes.extend(d.into_spare()),
        }
    }
}

thread_local! {
    static SPARE: RefCell<Spare> = RefCell::default();
}

/// While it lives, this thread keeps the arrays of the pieces last given to `leave`.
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
    /// Keep the memory of some pieces, unless somebody else has it, too, instead of what is still spare.
    pub fn leave(&self, pieces: impl Iterator<Item = Column>) {
        SPARE.with_borrow_mut(|s| {
            *s = Spare { users: s.users, ..Spare::default() };
            for piece in pieces {
                let Held::Own(values) = piece.held else { continue };
                let Ok(values) = Arc::try_unwrap(values) else { continue };
                match values.data {
                    ColumnData::Int64(d) => s.integers.extend(d.into_spare()),
                    ColumnData::Float64(d) => s.floats.extend(d.into_spare()),
                    ColumnData::Dictionary { codes, .. } => s.codes.extend(codes.into_spare()),
                    ColumnData::NarrowInt64(n) => s.narrow(n),
                    ColumnData::NarrowFloat64(d) => s.narrow(d.numbers),
                    _ => {}
                }
            }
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

pub fn spare_shorts() -> Vec<u16> {
    SPARE.with_borrow_mut(|s| s.shorts.pop()).unwrap_or_default()
}

pub fn spare_bytes() -> Vec<u8> {
    SPARE.with_borrow_mut(|s| s.bytes.pop()).unwrap_or_default()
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
        reuse.leave([one, other].into_iter());
        assert!(spare_integers().capacity() >= 1000);
        assert_eq!(spare_integers().capacity(), 0);
        assert_eq!(shared.get(999), Value::Int64(999));
        // A query can run another one on its thread.
        reuse.leave([piece()].into_iter());
        drop(Reuse::default());
        assert!(spare_integers().capacity() >= 1000);
        // Pieces need not be made from spare arrays. Then these must not pile up.
        (0..10).for_each(|_| reuse.leave([piece(), piece()].into_iter()));
        assert_eq!([(); 3].map(|_| spare_integers().capacity() > 0), [true, true, false]);
        reuse.leave([piece()].into_iter());
        drop(reuse);
        assert_eq!(spare_integers().capacity(), 0);
    }
}
