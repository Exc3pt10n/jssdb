//! What is different in a table that was computed as a whole. Often that is little: a share of the total changes, or a
//! table is a copy of its source, but most rows are as before.

use super::pieces;
use crate::steps::ranges;
use jssdb_storage::{Column, ColumnData, Room, Table, get_bit, parallel};
use jssdb_types::Result;
use std::collections::HashMap;
use std::ops::Range;

/// Two independent sums of 64 bits. Two rows that differ have the same ones by chance only, and that does not happen.
type Sum = [u64; 2];

const FACTORS: Sum = [0x9e37_79b9_7f4a_7c15, 0xd6e8_feb8_6659_fd93];
/// For what is no number.
const NULL: u64 = 0x6a09_e667_f3bc_c909;

fn mix(sum: Sum, v: u64) -> Sum {
    let one = |i: usize| {
        // The next value must not be able to take back what this one did, so the sum goes through the product, too.
        let wide = u128::from(sum[i] ^ v.wrapping_add(FACTORS[1 - i])) * u128::from(FACTORS[i]);
        (wide as u64 ^ (wide >> 64) as u64).rotate_left(23).wrapping_add(sum[i].wrapping_mul(FACTORS[1 - i]))
    };
    [one(0), one(1)]
}

fn of_bytes(bytes: &[u8]) -> Sum {
    let mut sum = [bytes.len() as u64, !(bytes.len() as u64)];
    for piece in bytes.chunks(8) {
        let mut word = [0; 8];
        word[..piece.len()].copy_from_slice(piece);
        sum = mix(sum, u64::from_le_bytes(word));
    }
    sum
}

/// Add a column to the sums of its rows.
fn add(c: &Column, sums: &mut [Sum]) {
    let valid = |r: usize| c.validity().is_none_or(|v| get_bit(v, r));
    let mut each = |of: &dyn Fn(usize) -> Sum| {
        for (r, sum) in sums.iter_mut().enumerate() {
            let [a, b] = if valid(r) { of(r) } else { [NULL, NULL] };
            *sum = mix(mix(*sum, a), b);
        }
    };
    match c.data() {
        ColumnData::Dictionary { codes, dictionary } => {
            // A piece of a column can have the dictionary of all of it, with more entries than the piece has rows.
            if dictionary.len() <= codes.len() {
                let all: Vec<Sum> = (0..dictionary.len()).map(|i| of_bytes(dictionary.get(i as u32).as_bytes())).collect();
                each(&|r| all[codes[r] as usize]);
            } else {
                each(&|r| of_bytes(dictionary.get(codes[r]).as_bytes()));
            }
        }
        ColumnData::Utf8 { offsets, bytes } => each(&|r| of_bytes(bytes[offsets[r]..offsets[r + 1]].as_bytes())),
        ColumnData::Bool(b) => each(&|r| [u64::from(get_bit(b, r)), 0]),
        data => {
            if let Some(v) = data.integers(0..c.len()) {
                each(&|r| [v[r] as u64, 1]);
            } else if let Some(v) = data.floats(0..c.len()) {
                each(&|r| [v[r].to_bits(), 2]);
            }
        }
    }
}

/// A sum for each row, without loading columns.
fn sums(t: &Table) -> Result<Vec<u128>> {
    let all: Vec<usize> = (0..t.columns().len()).collect();
    let parts = parallel::map(pieces(t.rows()), parallel::available(), |rows| {
        let mut sums = vec![[0; 2]; rows.len()];
        t.read_rows(&all, &[rows])?.iter().for_each(|c| add(c, &mut sums));
        Ok(sums.into_iter().map(|[a, b]| u128::from(a) << 64 | u128::from(b)).collect::<Vec<_>>())
    });
    Ok(parts.into_iter().collect::<Result<Vec<_>>>()?.concat())
}

/// Where the rows of `old` are that `new` does not have, and the rows of `new` that `old` does not have. Their order does
/// not count. `None` if that is more than `most` rows, or if finding out would take too much memory.
pub fn between(old: &Table, new: &Table, most: usize, room: Room) -> Result<Option<(Vec<Range<usize>>, Table)>> {
    let bytes = (old.rows() + new.rows()).saturating_mul(2 * size_of::<u128>());
    if old.rows().abs_diff(new.rows()) > most || bytes > room.bytes / 2 {
        return Ok(None);
    }
    let (before, after) = (sums(old)?, sums(new)?);
    // How many more rows `new` has of each kind, or fewer.
    let mut more: HashMap<u128, i64> = HashMap::new();
    let sorted = parallel::map([&before, &after].into_iter(), 2, |s| {
        let mut s = s.clone();
        s.sort_unstable();
        s
    });
    let (mut a, mut b) = (sorted[0].iter().peekable(), sorted[1].iter().peekable());
    let mut different = 0;
    loop {
        let (sum, n) = match (a.peek(), b.peek()) {
            (None, None) => break,
            (Some(x), Some(y)) if x == y => {
                a.next();
                b.next();
                continue;
            }
            (Some(x), y) if y.is_none_or(|y| x < y) => (**x, -1),
            (_, Some(y)) => (**y, 1),
            (Some(_), None) => unreachable!("the case before takes it"),
        };
        if n < 0 { a.next() } else { b.next() };
        *more.entry(sum).or_default() += n;
        different += 1;
        if different > most {
            return Ok(None);
        }
    }
    let mut take = |rows: &[u128], sign: i64| {
        let taken = rows.iter().enumerate().filter(|(_, s)| match more.get_mut(s) {
            Some(n) if *n * sign > 0 => {
                *n -= sign;
                true
            }
            _ => false,
        });
        ranges(taken.map(|(r, _)| r))
    };
    let (gone, come) = (take(&before, -1), take(&after, 1));
    Ok(Some((gone, new.select(&come)?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::{DataType, Field, Value};

    #[test]
    fn what_differs_makes_one_table_of_the_other() {
        let mut seed = 3u64;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (seed >> 33) % n
        };
        let fields = vec![
            Field::new("a", DataType::Int64, true), Field::new("b", DataType::Utf8, true),
            Field::new("c", DataType::Bool, true), Field::new("d", DataType::Float64, true),
        ];
        let mut row = || {
            let some = |v: Value, n: u64| if n == 0 { Value::Null } else { v };
            vec![
                some(Value::Int64(next(40) as i64 - 3), next(9)), some(Value::Utf8("langer Text"[..next(12) as usize].into()), next(9)),
                some(Value::Bool(next(2) == 0), next(9)), some(Value::Float64(next(3) as f64 - 1.0), next(9)),
            ]
        };
        let rows = |t: &Table| {
            let mut all: Vec<String> = (0..t.rows()).map(|r| format!("{:?}", t.columns().iter().map(|c| c.get(r)).collect::<Vec<_>>())).collect();
            all.sort();
            all
        };
        for case in 0..60 {
            // Many rows are there several times.
            let first: Vec<_> = (0..[0, 1, 300, 70_000][case % 4]).map(|_| row()).collect();
            let mut second: Vec<_> = first.iter().rev().skip(case % 7).cloned().collect();
            second.extend((0..case % 5).map(|_| row()));
            let (old, mut new) = (Table::from_rows(fields.clone(), &first).unwrap(), Table::from_rows(fields.clone(), &second).unwrap());
            if case % 3 == 0 {
                // Another representation of the same values changes nothing.
                let mut db = jssdb_storage::Database::default();
                db.insert("t", new);
                db.encode_text();
                db.narrow_numbers();
                new = db.remove("t").unwrap();
            }
            let room = Room { bytes: 1 << 30, dir: None };
            let (gone, come) = between(&old, &new, 100, room).unwrap().unwrap();
            assert!(gone.iter().map(Range::len).sum::<usize>() <= 6 && come.rows() <= 4, "no more than necessary");
            let mut made = old.clone();
            made.remove(&gone).unwrap();
            made.append(&come).unwrap();
            assert_eq!(rows(&made), rows(&new), "case {case}");
            assert!(between(&old, &new, 100, Room { bytes: 0, dir: None }).unwrap().is_none() || old.rows() + new.rows() == 0);
        }
        let of = |v: f64| Table::from_rows(vec![Field::new("d", DataType::Float64, true)], &[vec![Value::Float64(v)]]).unwrap();
        let room = Room { bytes: 1 << 30, dir: None };
        assert_eq!(between(&of(0.0), &of(-0.0), 9, room).unwrap().unwrap().1.rows(), 1);
        assert!(between(&of(0.0), &of(1.0), 1, room).unwrap().is_none(), "two rows differ");
    }
}
