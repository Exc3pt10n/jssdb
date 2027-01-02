//! Pieces of number columns that become narrow numbers at once, instead of 8 bytes for each value first.
//!
//! What is packed in a file is mostly the distance from a base, which is what narrow numbers are, too. See `pack.rs`
//! for the forms.

use crate::Result;
use crate::format::{Bytes, corrupt};
use crate::pack::{self, PACKED, RUNS, STEPS};
use jssdb_storage::{Codes, ColumnData, Decimals, Narrow, spare_bytes, spare_codes, spare_shorts};
use jssdb_types::DataType;

/// A whole piece of `n` rows, and which of them are not NULL if some are. `None` if the piece has to be read the long
/// way, because it holds no numbers or they may need more than 4 bytes each.
pub(crate) fn piece(ty: DataType, bytes: &[u8], n: usize) -> Result<Option<(ColumnData, Option<Vec<u64>>)>> {
    if !matches!(ty, DataType::Int64 | DataType::Float64) || n == 0 {
        return Ok(None);
    }
    let mut b = Bytes(bytes);
    let valid = pack::bits(&mut b, n)?;
    let valid = Some(valid).filter(|v| v.iter().map(|w| w.count_ones() as usize).sum::<usize>() < n);
    let places = match ty {
        DataType::Float64 => match b.u8()? {
            0 => return Ok(None),
            p => Some(p - 1),
        },
        _ => None,
    };
    let Some(numbers) = integers(&mut b, n, valid.as_deref())? else { return Ok(None) };
    if !b.0.is_empty() {
        return corrupt("a piece of a column has a wrong size");
    }
    let data = match places {
        None => Some(ColumnData::NarrowInt64(numbers)),
        Some(p) => Decimals::from_parts(numbers, p).map(ColumnData::NarrowFloat64),
    };
    Ok(data.map(|d| (d, valid)))
}

/// Codes under construction.
enum Out {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
}

/// Run an expression with the array in `$v`, and the type of its elements as `$t`.
macro_rules! each {
    ($out:expr, $v:ident, $t:ident => $body:expr) => {
        match $out {
            Out::U8($v) => { type $t = u8; $body }
            Out::U16($v) => { type $t = u16; $body }
            Out::U32($v) => { type $t = u32; $body }
        }
    };
}

/// Where the codes of a piece begin.
struct Frame {
    out: Out,
    base: i64,
}

impl Frame {
    /// For `n` integers between two bounds. NULLs, for which 0 stands, need not lie between them.
    fn new(lo: i128, hi: i128, n: usize, nulls: bool) -> Option<Frame> {
        let (lo, hi) = if nulls { (lo.min(0), hi.max(0)) } else { (lo, hi) };
        let mut out = match u32::try_from(hi - lo).ok()? {
            0..=0xff => Out::U8(spare_bytes()),
            0x100..=0xffff => Out::U16(spare_shorts()),
            _ => Out::U32(spare_codes()),
        };
        each!(&mut out, v, T => { let v: &mut Vec<T> = v; v.reserve(n) });
        Some(Frame { out, base: i64::try_from(lo).ok()? })
    }

    /// The code of an integer between the bounds.
    fn code(&self, x: i64) -> u32 {
        x.wrapping_sub(self.base) as u32
    }

    /// Each of `from` as its sum with `first`, a code.
    #[inline]
    fn add(&mut self, first: u32, from: &[u32]) {
        each!(&mut self.out, v, T => v.extend(from.iter().map(|x| first.wrapping_add(*x) as T)));
    }

    fn repeat(&mut self, code: u32, n: usize) {
        each!(&mut self.out, v, T => v.extend(std::iter::repeat_n(code as T, n)));
    }

    /// `None` if the codes are so far up that a wrong one would lead out of the range of i64.
    fn finish(mut self, valid: Option<&[u64]>) -> Option<Narrow> {
        if let Some(valid) = valid {
            let zero = self.code(0);
            each!(&mut self.out, v, T => {
                v.iter_mut().enumerate().filter(|(i, _)| valid[i / 64] >> (i % 64) & 1 == 0).for_each(|(_, x)| *x = zero as T);
            });
        }
        let codes = match self.out {
            Out::U8(v) => Codes::U8(v.into()),
            Out::U16(v) => Codes::U16(v.into()),
            Out::U32(v) => Codes::U32(v.into()),
        };
        Narrow::from_parts(self.base, codes)
    }
}

/// What `pack::integers` gives, with 0 for each NULL.
fn integers(b: &mut Bytes, n: usize, valid: Option<&[u64]>) -> Result<Option<Narrow>> {
    let nulls = valid.is_some();
    let form = b.u8()?;
    let frame = match form {
        PACKED => {
            let (base, bits) = (b.u64()? as i64, u32::from(b.u8()?));
            if bits > jssdb_unpack::MAX_BITS {
                return Ok(None);
            }
            let lo = i128::from(base);
            let Some(mut f) = Frame::new(lo, lo + ((1i128 << bits) - 1), n, nulls) else { return Ok(None) };
            let first = f.code(base);
            if bits == 0 {
                f.repeat(first, n);
            } else {
                pack::some_unpacked(b, n, bits, |v| f.add(first, v))?;
            }
            f
        }
        STEPS => {
            let (first, least, bits) = (b.u64()? as i64, b.u64()? as i64, u32::from(b.u8()?));
            if bits > jssdb_unpack::MAX_BITS {
                return Ok(None);
            }
            // Where the last value can be at most.
            let (least, most) = (i128::from(least), i128::from(least) + ((1i128 << bits) - 1));
            let steps = (n - 1) as i128;
            let bounds = (i128::from(first) + steps * least.min(0), i128::from(first) + steps * most.max(0));
            let Some(mut f) = Frame::new(bounds.0, bounds.1, n, nulls) else { return Ok(None) };
            let (mut last, least) = (f.code(first), least as u32);
            f.repeat(last, 1);
            if bits == 0 {
                each!(&mut f.out, v, T => v.extend((1..n as u32).map(|i| last.wrapping_add(i.wrapping_mul(least)) as T)));
            } else {
                pack::some_unpacked(b, n - 1, bits, |v| {
                    each!(&mut f.out, out, T => out.extend(v.iter().map(|d| {
                        last = last.wrapping_add(least).wrapping_add(*d);
                        last as T
                    })));
                })?;
            }
            f
        }
        RUNS => {
            let (values, lengths) = pack::runs(b, n)?;
            let (Some(lo), Some(hi)) = (values.iter().min(), values.iter().max()) else { return corrupt("runs are too short") };
            let Some(mut f) = Frame::new(i128::from(*lo), i128::from(*hi), n, nulls) else { return Ok(None) };
            values.iter().zip(lengths).for_each(|(v, len)| f.repeat(f.code(*v), len));
            f
        }
        _ => return Ok(None),
    };
    Ok(frame.finish(valid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_storage::Column;

    /// The long way, or an error.
    fn plain(ty: DataType, bytes: &[u8], n: usize) -> Result<Column> {
        let mut b = Bytes(bytes);
        let mut p = crate::piece::Pieces::new(ty, false, n as u64, 0)?;
        p.add(&mut b, n)?;
        if !b.0.is_empty() {
            return corrupt("too long");
        }
        let (data, validity, _) = p.finish(None)?;
        Column::piece_from_parts(data, validity, n, 0..n).map_err(crate::format::damaged)
    }

    fn same(a: &Column, b: &Column) -> bool {
        let all = |c: &Column| -> Vec<u64> {
            match c.data().integers(0..c.len()) {
                Some(d) => d.iter().map(|v| *v as u64).collect(),
                None => c.data().floats(0..c.len()).unwrap().iter().map(|v| v.to_bits()).collect(),
            }
        };
        all(a) == all(b) && a.validity() == b.validity()
    }

    fn next(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        *seed ^ *seed >> 31
    }

    #[test]
    fn both_ways_give_the_same_values() {
        let (mut narrow, mut long) = ([[0; 2]; 4], 0);
        for case in 0..20_000u64 {
            let s = &mut (case + 1);
            let n = [1, 2, 63, 64, 65, 600, 1500][next(s) as usize % 7];
            let base = [0, 1, -1, 1000, -1000, 1 << 40, i64::MIN, i64::MAX - 70_000, i64::MAX - 200][next(s) as usize % 9];
            let bits = next(s) % 36;
            let (shape, mut last) = (next(s) % 5, base);
            let values: Vec<i64> = (0..n).map(|i| {
                let x = (next(s) % (1 << bits)) as i64;
                last = match shape {
                    0 => base.saturating_add(x),
                    1 => last.saturating_add(x),
                    2 => last.saturating_sub(x),
                    3 => if x % 40 == 0 { base.saturating_add(x) } else { last },
                    _ => base.saturating_add(i as i64 * 3),
                };
                last
            }).collect();
            let float = case % 2 == 1;
            let mut body = vec![];
            if float {
                let power = [1.0, 10.0, 100.0][next(s) as usize % 3];
                pack::put_floats(&mut body, &values.iter().map(|v| *v as f64 / power).collect::<Vec<_>>());
            } else {
                pack::put_integers(&mut body, &values);
            }
            let share = [0, 0, 3, 64][next(s) as usize % 4];
            let words: Vec<u64> = (0..n).collect::<Vec<_>>().chunks(64).map(|c| c.iter().fold(0, |w, i| w | u64::from(next(s) % 64 >= share) << (i % 64))).collect();
            let mut bytes = vec![];
            pack::put_bits(&mut bytes, &words, n);
            bytes.extend(body);
            let ty = if float { DataType::Float64 } else { DataType::Int64 };
            let want = plain(ty, &bytes, n).unwrap();
            match piece(ty, &bytes, n).unwrap() {
                Some((data, validity)) => {
                    let form = bytes[bytes.len().min(1 + if bytes[0] == 2 { 8 * words.len() } else { 0 } + usize::from(float))];
                    narrow[usize::from(form)][usize::from(float)] += 1;
                    assert!(same(&Column::piece_from_parts(data, validity, n, 0..n).unwrap(), &want), "case {case}");
                }
                None => long += 1,
            }
        }
        assert!(narrow[1..].iter().flatten().all(|n| *n > 300) && long > 1000, "{narrow:?}, {long}");
    }

    /// Whatever a file holds, both ways agree, and if one of them finds a mistake, so does the other.
    #[test]
    fn damage_is_found_as_on_the_long_way() {
        let (mut fine, mut wrong) = (0, 0);
        for case in 0..300_000u64 {
            let s = &mut (case + 1);
            let n = 1 + case as usize % 100;
            let mut bytes = vec![[0, 1, 1, 2][next(s) as usize % 4]];
            bytes.extend((0..if bytes[0] == 2 { 8 * n.div_ceil(64) } else { 0 }).map(|_| next(s) as u8));
            let ty = if case % 2 == 0 { DataType::Int64 } else { DataType::Float64 };
            if case % 2 == 1 {
                bytes.push(next(s) as u8 % 9);
            }
            let form = next(s) as u8 % 5;
            bytes.push(form);
            let small = next(s) % 20;
            match form {
                1 => bytes.extend([&(next(s) as i64 >> (next(s) % 64)).to_le_bytes()[..], &[small as u8]].concat()),
                2 => bytes.extend([&(next(s) as i64 >> (next(s) % 64)).to_le_bytes()[..], &(next(s) as i64 >> (next(s) % 64)).to_le_bytes(), &[small as u8]].concat()),
                3 => {
                    bytes.extend((small as u32 % 5).to_le_bytes());
                    bytes.extend([1, small as u8, 0, 0, 0, 0, 0, 0, 0, 0, 1, n as u8 / 2, 0, 0, 0, 0, 0, 0, 0, 0]);
                }
                _ => {}
            }
            let size = match form { 0 => 8 * n, 1 => (n * small as usize).div_ceil(8), 2 => ((n - 1) * small as usize).div_ceil(8), _ => 0 };
            let size = size + [0, 0, 0, 0, 1][next(s) as usize % 5];
            bytes.extend((0..size).map(|_| next(s) as u8));
            let want = plain(ty, &bytes, n);
            let got = piece(ty, &bytes, n).and_then(|p| match p {
                Some((data, validity)) => Column::piece_from_parts(data, validity, n, 0..n).map(Some).map_err(crate::format::damaged),
                None => Ok(None),
            });
            match (got, want) {
                (Ok(None), _) => {}
                (Ok(Some(a)), Ok(b)) => {
                    assert!(same(&a, &b), "case {case}");
                    fine += 1;
                }
                (Err(_), Err(_)) => wrong += 1,
                (a, b) => panic!("case {case}: {a:?}, {b:?}"),
            }
        }
        assert!(fine > 10_000 && wrong > 10_000, "{fine}, {wrong}");
    }
}
