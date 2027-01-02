//! Numbers in fewer bytes: an alternative physical representation of number columns.
//! Like dictionaries, it changes neither the schema nor any plan or result.
//!
//! An integer is kept as its distance from a base, in 1, 2 or 4 bytes that are the same for
//! the whole column. A float that is a decimal number such as 12.34 is kept as the integer
//! 1234, if dividing by 100 gives back exactly the same bits.

use crate::stored::Values;
use crate::{Buffer, Column, ColumnData, Database, Table, ZONE_ROWS, parallel};
use jssdb_types::Value;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Distances from a base.
#[derive(Clone, Debug)]
pub enum Codes {
    U8(Buffer<u8>),
    U16(Buffer<u16>),
    U32(Buffer<u32>),
}

/// Run an expression with the buffer in `$codes`, whatever its width.
#[macro_export]
#[doc(hidden)]
macro_rules! each_width {
    ($codes:expr, $d:ident => $body:expr) => {
        match $codes {
            $crate::Codes::U8($d) => $body,
            $crate::Codes::U16($d) => $body,
            $crate::Codes::U32($d) => $body,
        }
    };
}
/// The same, but the result is again codes of this width.
macro_rules! same_width {
    ($codes:expr, $d:ident => $body:expr) => {
        match $codes {
            Codes::U8($d) => Codes::U8($body),
            Codes::U16($d) => Codes::U16($body),
            Codes::U32($d) => Codes::U32($body),
        }
    };
}
pub(crate) use same_width;

impl Codes {
    pub fn len(&self) -> usize {
        each_width!(self, d => d.len())
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Bytes per code.
    pub fn width(&self) -> usize {
        match self {
            Codes::U8(_) => 1,
            Codes::U16(_) => 2,
            Codes::U32(_) => 4,
        }
    }
    /// The largest code that fits.
    pub fn max(&self) -> u32 {
        max_code(self.width())
    }
    pub(crate) fn has_room(&self, more: usize) -> bool {
        each_width!(self, d => d.has_room(more))
    }
}

fn max_code(width: usize) -> u32 {
    u32::MAX >> (32 - 8 * width)
}

/// Integers as `base + code`, which never leaves the range of i64.
#[derive(Clone, Debug)]
pub struct Narrow {
    base: i64,
    pub(crate) codes: Codes,
}

/// Where integers between two bounds have their base, and in how many bytes they fit.
fn frame(lo: i64, hi: i64) -> Option<(i64, usize)> {
    let range = u32::try_from(i128::from(hi) - i128::from(lo)).ok()?;
    let width = [1, 2, 4].into_iter().find(|w| range <= max_code(*w))?;
    let max = i64::from(max_code(width));
    if lo >= 0 && hi <= max {
        return Some((0, width));
    }
    // Room on both sides, so that later values rarely need another base: each time that
    // happens, at least half of the room was used up.
    let base = lo.saturating_sub((max - i64::from(range)) / 2);
    Some((base.min(i64::MAX - max), width))
}

impl Narrow {
    /// Room for `len` values between the bounds.
    fn empty(lo: i64, hi: i64, len: usize) -> Option<Narrow> {
        let (base, width) = frame(lo, hi)?;
        let codes = match width {
            1 => Codes::U8(Vec::with_capacity(len).into()),
            2 => Codes::U16(Vec::with_capacity(len).into()),
            _ => Codes::U32(Vec::with_capacity(len).into()),
        };
        Some(Narrow { base, codes })
    }

    /// `None` if a code of this width could lead out of the range of i64.
    pub fn from_parts(base: i64, codes: Codes) -> Option<Narrow> {
        (base <= i64::MAX - i64::from(codes.max())).then_some(Narrow { base, codes })
    }

    pub fn base(&self) -> i64 {
        self.base
    }
    pub fn codes(&self) -> &Codes {
        &self.codes
    }
    pub fn len(&self) -> usize {
        self.codes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }
    #[inline]
    /// What a code of this column stands for.
    pub fn value(&self, code: u32) -> i64 {
        self.base + i64::from(code)
    }

    pub fn get(&self, row: usize) -> i64 {
        self.base + each_width!(&self.codes, d => i64::from(d[row]))
    }

    fn holds(&self, lo: i64, hi: i64) -> bool {
        lo >= self.base && i128::from(hi) - i128::from(self.base) <= i128::from(self.codes.max())
    }

    /// All values must be in the frame.
    fn extend(&mut self, values: &[i64]) {
        let base = self.base;
        // In pieces, because the buffer takes slices. A piece fits the cache.
        for piece in values.chunks(4096) {
            debug_assert!(piece.iter().all(|v| self.holds(*v, *v)));
            macro_rules! push {
                ($d:ident, $t:ty) => {{
                    let mut new = [0 as $t; 4096];
                    new.iter_mut().zip(piece).for_each(|(n, v)| *n = v.wrapping_sub(base) as $t);
                    $d.extend_from_slice(&new[..piece.len()]);
                }};
            }
            match &mut self.codes {
                Codes::U8(d) => push!(d, u8),
                Codes::U16(d) => push!(d, u16),
                Codes::U32(d) => push!(d, u32),
            }
        }
    }

    // Inlined, so that callers can compile it for wider registers.
    #[inline(always)]
    pub fn integers(&self, rows: Range<usize>) -> Vec<i64> {
        let base = self.base;
        each_width!(&self.codes, d => d[rows].iter().map(|c| base.wrapping_add(i64::from(*c))).collect())
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.len() * self.codes.width()
    }

    pub(crate) fn slice(&self, rows: Range<usize>) -> Narrow {
        Narrow { base: self.base, codes: same_width!(&self.codes, d => d.slice(rows)) }
    }
    pub(crate) fn with(&self, codes: Codes) -> Narrow {
        Narrow { base: self.base, codes }
    }
}

/// More decimal places are rare, and a wide range of values then needs more than 4 bytes.
const MAX_PLACES: u8 = 6;
const POWERS: [f64; MAX_PLACES as usize + 1] = [1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6];
/// Integers up to here are exact as floats, also with a base and in `scale`.
const LARGEST: f64 = (1u64 << 50) as f64;

/// Floats as `integer / 10^places`, with exactly the bits they had. This excludes NaN, infinity and -0.0.
#[derive(Clone, Debug)]
pub struct Decimals {
    pub(crate) numbers: Narrow,
    places: u8,
}

/// The integer that stands for a float, if any does.
#[inline(always)]
fn scale(v: f64, power: f64) -> f64 {
    // Adding a number of this size rounds to an integer, without the call that `round` can be.
    const ROUND: f64 = (3u64 << 51) as f64;
    (v * power + ROUND) - ROUND
}

#[inline(always)]
fn suits(v: f64, power: f64) -> bool {
    let n = scale(v, power);
    (n.abs() <= LARGEST) & ((n / power).to_bits() == v.to_bits())
}

/// The fewest places, but at least `places`, that suit all values. What suits a value also does with more places.
fn find_places(values: &[f64], mut places: u8) -> Option<u8> {
    for piece in values.chunks(1024) {
        // Without a branch per value, so that the compiler can use vector instructions.
        let all = |p: u8| piece.iter().fold(true, |ok, v| ok & suits(*v, POWERS[p as usize]));
        places = (places..=MAX_PLACES).find(|p| all(*p))?;
    }
    Some(places)
}

impl Decimals {
    /// Floats as integers that `power_of` some places divides, without a base. `None` if one is no such number.
    pub fn split(values: &[f64]) -> Option<(u8, Vec<i64>)> {
        let places = find_places(values, 0)?;
        let power = POWERS[places as usize];
        Some((places, values.iter().map(|v| scale(*v, power) as i64).collect()))
    }
    /// By what the integers of `split` are divided. `None` for more places than it finds.
    pub fn power_of(places: u8) -> Option<f64> {
        POWERS.get(usize::from(places)).copied()
    }

    /// `None` for more places than `split` finds, or if the integers could be too large to be exact as floats.
    pub fn from_parts(numbers: Narrow, places: u8) -> Option<Decimals> {
        (places <= MAX_PLACES && numbers.base.unsigned_abs() <= LARGEST as u64).then_some(Decimals { numbers, places })
    }

    pub fn numbers(&self) -> &Narrow {
        &self.numbers
    }
    /// The value of an integer is the integer divided by this.
    pub fn power(&self) -> f64 {
        POWERS[self.places as usize]
    }
    #[inline]
    /// What a code of this column stands for.
    pub fn value(&self, code: u32) -> f64 {
        self.numbers.value(code) as f64 / self.power()
    }

    pub fn get(&self, row: usize) -> f64 {
        self.numbers.get(row) as f64 / self.power()
    }

    fn extend(&mut self, values: &[f64]) {
        let power = self.power();
        for piece in values.chunks(4096) {
            let integers: Vec<i64> = piece.iter().map(|v| scale(*v, power) as i64).collect();
            self.numbers.extend(&integers);
        }
    }

    #[inline(always)]
    pub fn floats(&self, rows: Range<usize>) -> Vec<f64> {
        // Both parts and their sum are integers below 2^53, so this is exact.
        let (base, power) = (self.numbers.base as f64, self.power());
        each_width!(&self.numbers.codes, d => d[rows].iter().map(|c| (base + f64::from(*c)) / power).collect())
    }

    /// The same as `floats`, but without a division, which takes several times as long as all of this. Only fast if the
    /// CPU multiplies and adds at once and the caller is compiled for that.
    ///
    /// Let `a` be the integer, `b` the power and `y` 1/b, rounded. `q = a * y` is off by less than two of its last
    /// places, so `r = a - q * b` is exact. `q + r * y` differs from a/b by less than 2^-51 last places before it is
    /// rounded once. That could only give another result if a/b lay that close to the middle between two floats. But
    /// the middle is a number of 54 bits, and b times that is no integer below 2^53. So a/b differs from it, and then
    /// by at least half a last place divided by b, which is more.
    #[inline(always)]
    pub fn floats_fused(&self, rows: Range<usize>) -> Vec<f64> {
        let (base, power) = (self.numbers.base as f64, self.power());
        let inverse = 1.0 / power;
        let one = |c: f64| {
            let a = base + c;
            let q = a * inverse;
            (-q).mul_add(power, a).mul_add(inverse, q)
        };
        each_width!(&self.numbers.codes, d => d[rows].iter().map(|c| one(f64::from(*c))).collect())
    }

    pub(crate) fn with(&self, numbers: Narrow) -> Decimals {
        Decimals { numbers, places: self.places }
    }
}

/// Rows that are decoded at once where all of a column is.
const PIECE: usize = 1 << 13;

fn pieces(rows: usize) -> impl Iterator<Item = Range<usize>> {
    (0..rows).step_by(PIECE).map(move |r| r..rows.min(r + PIECE))
}

impl ColumnData {
    /// Some values of an i64 column in any representation; `None` for other types.
    #[inline]
    pub fn integers(&self, rows: Range<usize>) -> Option<Cow<'_, [i64]>> {
        match self {
            ColumnData::Int64(d) => Some(d[rows].into()),
            ColumnData::NarrowInt64(n) => Some(n.integers(rows).into()),
            _ => None,
        }
    }
    /// Some values of an f64 column in any representation; `None` for other types.
    #[inline]
    pub fn floats(&self, rows: Range<usize>) -> Option<Cow<'_, [f64]>> {
        match self {
            ColumnData::Float64(d) => Some(d[rows].into()),
            ColumnData::NarrowFloat64(d) => Some(d.floats(rows).into()),
            _ => None,
        }
    }
}

/// Bounds that cover the values of all columns, and 0 if there are NULLs, whose slots hold it.
fn span<T: Copy>(columns: &[&Values], bounds: impl Fn(&Values) -> Option<(T, T)>, whole: impl Fn(T) -> i64) -> (i64, i64) {
    let nulls = columns.iter().any(|c| c.stats.null_count > 0).then_some((0, 0));
    let values = columns.iter().filter_map(|c| bounds(c)).map(|(a, b)| (whole(a), whole(b)));
    nulls.into_iter().chain(values).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).unwrap_or((0, 0))
}

fn integer_span(columns: &[&Values]) -> (i64, i64) {
    let bounds = |c: &Values| match (&c.stats.min, &c.stats.max) {
        (Some(Value::Int64(a)), Some(Value::Int64(b))) => Some((*a, *b)),
        _ => None,
    };
    span(columns, bounds, |v| v)
}

/// The same for the integers that stand for floats, all of which must suit this number of places.
fn float_span(columns: &[&Values], places: u8) -> (i64, i64) {
    let bounds = |c: &Values| match (&c.stats.min, &c.stats.max) {
        (Some(Value::Float64(a)), Some(Value::Float64(b))) => Some((*a, *b)),
        _ => None,
    };
    span(columns, bounds, |v| scale(v, POWERS[places as usize]) as i64)
}

impl Values {
    /// The fewest decimal places, but at least `places`, that suit all values of a float column.
    fn places(&self, places: u8) -> Option<u8> {
        match &self.data {
            ColumnData::NarrowFloat64(d) => Some(places.max(d.places)),
            data => pieces(self.len).try_fold(places, |places, p| find_places(&data.floats(p)?, places)),
        }
    }

    /// The numbers of this column in a form that also suits those of `more`. `None` if there is
    /// none, or if it takes as much memory as the plain form.
    fn narrow_data(&self, more: Option<&Values>) -> Option<ColumnData> {
        let both: Vec<&Values> = std::iter::once(self).chain(more).collect();
        // Room to grow, as in `Buffer::reserve`.
        let room = more.map_or(self.len, |m| (self.len + m.len).saturating_mul(5) / 4);
        match &self.data {
            ColumnData::Int64(_) | ColumnData::NarrowInt64(_) => {
                let (lo, hi) = integer_span(&both);
                let mut out = Narrow::empty(lo, hi, room)?;
                pieces(self.len).for_each(|p| out.extend(&self.data.integers(p).expect("an integer column")));
                Some(ColumnData::NarrowInt64(out))
            }
            ColumnData::Float64(_) | ColumnData::NarrowFloat64(_) => {
                let places = both.iter().try_fold(0, |places, c| c.places(places))?;
                let (lo, hi) = float_span(&both, places);
                let mut out = Decimals { numbers: Narrow::empty(lo, hi, room)?, places };
                pieces(self.len).for_each(|p| out.extend(&self.data.floats(p).expect("a float column")));
                Some(ColumnData::NarrowFloat64(out))
            }
            _ => None,
        }
    }

    /// The plain form of narrow numbers, with room for `more` further ones.
    fn wide_data(&self, more: usize) -> Option<ColumnData> {
        let room = if more == 0 { self.len } else { (self.len + more).saturating_mul(5) / 4 };
        match &self.data {
            ColumnData::NarrowInt64(n) => {
                let mut out = Vec::with_capacity(room);
                pieces(self.len).for_each(|p| out.extend(n.integers(p)));
                Some(ColumnData::Int64(out.into()))
            }
            ColumnData::NarrowFloat64(d) => {
                let mut out = Vec::with_capacity(room);
                pieces(self.len).for_each(|p| out.extend(d.floats(p)));
                Some(ColumnData::Float64(out.into()))
            }
            _ => None,
        }
    }

    /// Before the numbers of `more` are appended: another form of those that are here, if the present one
    /// does not suit the new ones. Also if a large plain column is about to be copied to a larger place anyway.
    pub(crate) fn refit_numbers(&self, more: &Values) -> Option<ColumnData> {
        if more.len == 0 {
            return None;
        }
        let fits = match &self.data {
            ColumnData::Int64(_) | ColumnData::Float64(_) => {
                self.has_room(more.len) || self.len + more.len < ZONE_ROWS
            }
            ColumnData::NarrowInt64(n) => {
                let (lo, hi) = integer_span(&[more]);
                n.holds(lo, hi)
            }
            ColumnData::NarrowFloat64(d) => more.places(d.places) == Some(d.places) && {
                let (lo, hi) = float_span(&[more], d.places);
                d.numbers.holds(lo, hi)
            },
            _ => true,
        };
        if fits { None } else { self.narrow_data(Some(more)).or_else(|| self.wide_data(more.len)) }
    }

    /// Append the numbers of `more`, which must fit after `refit_numbers`. False if this is no narrow column.
    pub(crate) fn extend_narrow(&mut self, more: &Values) -> bool {
        match &mut self.data {
            ColumnData::NarrowInt64(n) => pieces(more.len).for_each(|p| n.extend(&more.data.integers(p).expect("types were checked"))),
            ColumnData::NarrowFloat64(d) => pieces(more.len).for_each(|p| d.extend(&more.data.floats(p).expect("types were checked"))),
            _ => return false,
        }
        true
    }
}

impl Column {
    /// Store a plain i64 or f64 column in fewer bytes per value. `None` if it is not one or if that is impossible.
    pub fn narrow(&self) -> Option<Column> {
        if !matches!(self.data, ColumnData::Int64(_) | ColumnData::Float64(_)) {
            return None;
        }
        Some(self.with(self.narrow_data(None)?))
    }

    /// The plain form of a narrow column; `None` for any other.
    pub fn widen(&self) -> Option<Column> {
        Some(self.with(self.wide_data(0)?))
    }
}

/// What narrowing one column saved.
#[derive(Clone, Debug)]
pub struct NarrowReport {
    pub table: String,
    pub column: String,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub build_time: Duration,
}

impl Table {
    /// Store the numbers of all columns in as few bytes as they need, see `Column::narrow`.
    pub fn narrow_numbers(&mut self, name: &str) -> Vec<NarrowReport> {
        let threads = self.copy_threads();
        // Each column replaces its old form at once, so that few exist twice.
        let changed = parallel::map(self.columns.iter_mut(), threads, |c| {
            let (start, bytes_before) = (Instant::now(), c.heap_bytes());
            // A column becomes narrow when it is loaded.
            if !c.is_loaded() {
                return None;
            }
            *c = c.narrow()?;
            Some((bytes_before, c.heap_bytes(), start.elapsed()))
        });
        let named = self.schema.fields.iter().zip(changed);
        let report = |(f, c): (&jssdb_types::Field, Option<_>)| {
            let (bytes_before, bytes_after, build_time) = c?;
            Some(NarrowReport { table: name.into(), column: f.name.clone(), bytes_before, bytes_after, build_time })
        };
        named.filter_map(report).collect()
    }
}

impl Database {
    /// Apply `Table::narrow_numbers` to every table.
    pub fn narrow_numbers(&mut self) -> Vec<NarrowReport> {
        self.tables.iter_mut().flat_map(|(n, t)| Arc::make_mut(t).narrow_numbers(n)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::{DataType, Field};

    fn next(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        *seed >> 24
    }

    fn width(c: &Column) -> usize {
        match &c.data {
            ColumnData::NarrowInt64(n) => n.codes.width(),
            ColumnData::NarrowFloat64(d) => d.numbers.codes.width(),
            _ => 8,
        }
    }

    /// Bit for bit what a plain column has, also after going back.
    fn check(c: &Column, want: &[Value]) {
        let ty = c.data_type();
        let plain = Column::from_values(ty, want.iter().cloned()).unwrap();
        let derived = |c: &Column| format!("{:?} {:?} {:?} {}", c.stats, c.zones, c.validity, c.len);
        assert_eq!(derived(c), derived(&plain));
        let bits = |c: &Column| -> Vec<u64> {
            match c.data.integers(0..c.len) {
                Some(d) => d.iter().map(|v| *v as u64).collect(),
                None => c.data.floats(0..c.len).unwrap().iter().map(|v| v.to_bits()).collect(),
            }
        };
        assert_eq!(bits(c), bits(&plain));
        for r in 0..c.len.min(200) {
            assert_eq!(format!("{:?}", c.get(r)), format!("{:?}", plain.get(r)));
        }
        Column::from_parts(c.data.clone(), c.validity.clone(), c.len).unwrap();
        if let Some(w) = c.widen() {
            assert_eq!(format!("{:?}", w.data), format!("{:?}", plain.data));
        }
    }

    #[test]
    fn integers_take_the_bytes_that_their_range_needs() {
        let cases: [(&[Option<i64>], usize); 14] = [
            (&[], 1),
            (&[None, None], 1),
            (&[Some(0), Some(255)], 1),
            (&[Some(0), Some(256)], 2),
            (&[Some(-1), Some(254)], 1),
            (&[Some(1_000_000), Some(1_000_255)], 1),
            // The slot of a NULL holds 0.
            (&[Some(1_000_000), Some(1_000_255), None], 4),
            (&[Some(20_000), Some(21_000), None], 2),
            (&[Some(0), Some(65_536)], 4),
            (&[Some(-1), Some(u32::MAX as i64 - 1)], 4),
            (&[Some(-1), Some(u32::MAX as i64)], 8),
            (&[Some(i64::MIN), Some(i64::MIN + 3)], 1),
            (&[Some(i64::MAX), Some(i64::MAX - 300)], 2),
            (&[Some(i64::MIN), Some(i64::MAX)], 8),
        ];
        for (values, bytes) in cases {
            let values: Vec<_> = values.iter().map(|v| v.map_or(Value::Null, Value::Int64)).collect();
            let plain = Column::from_values(DataType::Int64, values.clone()).unwrap();
            let c = plain.narrow().unwrap_or(plain);
            assert_eq!(width(&c), bytes, "{values:?}");
            check(&c, &values);
            assert!(width(&c) == 8 || c.narrow().is_none(), "already narrow");
        }
    }

    #[test]
    fn floats_are_narrow_only_if_no_bit_changes() {
        let cases: [(&[f64], usize); 14] = [
            (&[1.0, 2.0, 200.0], 1),
            (&[12.34, 0.01, 0.0], 2),
            (&[-12.34, 655.0], 4),
            (&[0.25, 99.75], 2),
            (&[0.1, 1.123456], 4),
            (&[1.1234567], 8),
            (&[1.0 / 3.0], 8),
            (&[0.1 + 0.2], 8),
            (&[1.0, -0.0], 8),
            (&[f64::NAN, 1.0], 8),
            (&[f64::INFINITY], 8),
            (&[1e15, 1e15 + 1.0], 1),
            (&[1e17, 1e17], 8),
            (&[5e-324], 8),
        ];
        for (values, bytes) in cases {
            let values: Vec<_> = values.iter().map(|v| Value::Float64(*v)).collect();
            let plain = Column::from_values(DataType::Float64, values.clone()).unwrap();
            let c = plain.narrow().unwrap_or(plain);
            assert_eq!(width(&c), bytes, "{values:?}");
            check(&c, &values);
        }
    }

    #[test]
    fn every_price_survives() {
        let values: Vec<_> = (-1_000_000..1_000_000).map(|n| Value::Float64(f64::from(n) / 100.0)).collect();
        // 0 / 100 is 0.0, and no other of these is a zero.
        let c = Column::from_values(DataType::Float64, values.clone()).unwrap().narrow().unwrap();
        assert_eq!(width(&c), 4);
        check(&c, &values);
    }

    #[test]
    fn floats_without_a_division_have_the_same_bits() {
        let mut seed = 5;
        for places in 0..=MAX_PLACES {
            for case in 0..60 {
                let base = match case % 4 {
                    0 => 0,
                    1 => -(next(&mut seed) as i64 % 1_000_000),
                    2 => (next(&mut seed) as i64) << 10,
                    _ => -((next(&mut seed) as i64) << 10),
                };
                let codes: Vec<u32> = (0..20_000).map(|i| if case < 4 { i } else { next(&mut seed) as u32 }).collect();
                let numbers = Narrow::from_parts(base, Codes::U32(codes.into())).unwrap();
                let d = Decimals::from_parts(numbers, places).unwrap();
                let bits = |v: Vec<f64>| v.into_iter().map(f64::to_bits).collect::<Vec<_>>();
                assert!(bits(d.floats(0..20_000)) == bits(d.floats_fused(0..20_000)), "{places} places from {base}");
            }
        }
        let zero = Decimals::from_parts(Narrow::from_parts(-5, Codes::U8(vec![5].into())).unwrap(), 2).unwrap();
        assert_eq!(zero.floats_fused(0..1)[0].to_bits(), 0);
    }

    /// Any numbers in turn: all representations and bases come up, and going back to plain.
    #[test]
    fn changing_narrow_columns_equals_building_at_once() {
        let mut seen = [0; 9];
        let (mut refits, mut steps) = (0, 0);
        for seed in 0..400u64 {
            let s = &mut (seed * 7919 + 1);
            let float = seed % 2 == 0;
            let nullable = seed % 3 == 0;
            let value = |s: &mut u64, spread: u32, places: u64, shift: i64| {
                if nullable && next(s) % 9 == 0 {
                    return Value::Null;
                }
                let n = (next(s) % (1 << spread)) as i64 + shift;
                match (float, next(s) % 100_000) {
                    (true, 0) => Value::Float64([f64::NAN, -0.0, 0.1 + 0.2][next(s) as usize % 3]),
                    (true, _) => Value::Float64(n as f64 / 10f64.powi(places as i32)),
                    _ => Value::Int64(n),
                }
            };
            let mut rows: Vec<Value> = vec![];
            let ty = if float { DataType::Float64 } else { DataType::Int64 };
            let table = |v: &[Value]| {
                let column = Column::from_values(ty, v.iter().cloned()).unwrap();
                Table::new(jssdb_types::Schema::new(vec![Field::new("a", ty, true)]), vec![column]).unwrap()
            };
            let mut t = table(&[]);
            t.narrow_numbers("t");
            for _ in 0..8 {
                let (spread, places) = (1 + (next(s) % 12) as u32 * if next(s) % 4 == 0 { 3 } else { 1 }, next(s) % 3);
                let shift = [0, 0, -100, 5_000, 1 << 20][next(s) as usize % 5];
                let batch: Vec<_> = (0..next(s) % 200).map(|_| value(s, spread, places, shift)).collect();
                let mut more = table(&batch);
                if next(s) % 2 == 0 {
                    more.narrow_numbers("t");
                }
                let (old, before) = (t.clone(), rows.clone());
                let form = |t: &Table| match &t.columns[0].data {
                    ColumnData::NarrowInt64(n) => (n.codes.width(), n.base, 0),
                    ColumnData::NarrowFloat64(d) => (d.numbers.codes.width(), d.numbers.base, d.places),
                    _ => (8, 0, 0),
                };
                t.append(&more).unwrap();
                rows.extend(batch);
                (refits, steps) = (refits + usize::from(form(&t) != form(&old)), steps + 1);
                check(&t.columns[0], &rows);
                check(&old.columns[0], &before);
                seen[width(&t.columns[0])] += 1;
                if rows.len() > 10 {
                    let (a, b) = (next(s) as usize % 5, 5 + next(s) as usize % 5);
                    check(&t.columns[0].slice(a..b).unwrap(), &rows[a..b]);
                    let old = t.clone();
                    t.remove(std::slice::from_ref(&(a..b))).unwrap();
                    check(&old.columns[0], &rows);
                    rows.drain(a..b);
                    check(&t.columns[0], &rows);
                }
            }
        }
        assert!([1, 2, 4, 8].iter().all(|w| seen[*w] > 100), "{seen:?}");
        assert!(refits > steps / 10 && refits < steps * 9 / 10, "{refits} of {steps}");
    }

    #[test]
    fn slowly_growing_ranges_rarely_need_another_base() {
        for sign in [1, -1] {
            let table = |v: i64| Table::from_rows(vec![Field::new("a", DataType::Int64, false)], &[vec![Value::Int64(v)]]).unwrap();
            let (mut t, mut bases) = (table(1 << 40), vec![]);
            t.narrow_numbers("t");
            for i in 1..70_000 {
                t.append(&table((1 << 40) + sign * i)).unwrap();
                let ColumnData::NarrowInt64(n) = &t.columns[0].data else { panic!("no longer narrow") };
                bases.push((n.base, n.codes.width()));
            }
            bases.dedup();
            assert!(bases.len() < 30, "{}", bases.len());
        }
    }

    #[test]
    fn large_plain_columns_become_narrow_when_they_move() {
        let fields = || vec![Field::new("a", DataType::Int64, false)];
        let rows = |n: usize| (0..n).map(|i| vec![Value::Int64(i as i64 % 100)]).collect::<Vec<_>>();
        let mut t = Table::from_rows(fields(), &[]).unwrap();
        while t.rows() < 2 * ZONE_ROWS {
            t.append_rows(&rows(5000)).unwrap();
        }
        assert_eq!(width(&t.columns[0]), 1);
        let want: Vec<_> = (0..t.rows()).map(|r| Value::Int64((r % 5000 % 100) as i64)).collect();
        check(&t.columns[0], &want);
    }
}
