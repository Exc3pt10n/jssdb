//! Decimals with up to 38 digits. Their integers, which need 128 bits, are kept as texts
//! that sort as the numbers do, one text for each number. So everything that only compares,
//! groups, joins, sorts, stores or packs values treats them as it treats texts.

use crate::{Error, Result, decimal};

/// The most digits, and the most decimal places.
pub const MAX_DIGITS: u8 = 38;

const LIMIT: i128 = 10i128.pow(MAX_DIGITS as u32);

/// Sorted as their bytes are. Each stands for 6 bits.
const SIGNS: &[u8; 64] = b"-0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz";

/// The first sign of a number that needs no further ones: 0. That of a larger one counts its further signs.
const ZERO: usize = 32;

/// At most 10^38 - 1 on either side of 0, otherwise `Overflow`.
pub fn checked(v: i128) -> Result<i128> {
    if v > -LIMIT && v < LIMIT { Ok(v) } else { Err(Error::Overflow) }
}

/// The text for `v`, which `checked` has passed.
pub fn encode(v: i128) -> String {
    let mut out = String::new();
    write(v, &mut out);
    out
}

/// Append the text for `v`.
pub fn write(v: i128, out: &mut String) {
    // -1 becomes 0, -2 becomes 1: so a negative number has exactly one text, too.
    let (flip, mut rest) = if v < 0 { (63, !v as u128) } else { (0, v as u128) };
    let mut text = [0u8; 23];
    let mut at = text.len();
    while rest > 0 {
        at -= 1;
        // More signs or larger ones mean a smaller negative number.
        text[at] = SIGNS[(rest & 63) as usize ^ flip];
        rest >>= 6;
    }
    let further = text.len() - at;
    at -= 1;
    text[at] = SIGNS[if v < 0 { ZERO - 1 - further } else { ZERO + further }];
    out.push_str(std::str::from_utf8(&text[at..]).expect("plain signs"));
}

/// What each byte stands for, 64 if nothing.
const DIGITS: [u8; 256] = {
    let mut out = [64; 256];
    let mut i = 0;
    while i < SIGNS.len() {
        out[SIGNS[i] as usize] = i as u8;
        i += 1;
    }
    out
};

/// The inverse of `encode`. `None` for any other text.
pub fn decode(s: &str) -> Option<i128> {
    decode_bytes(s.as_bytes())
}

/// The same for the bytes of a text.
#[inline]
pub fn decode_bytes(s: &[u8]) -> Option<i128> {
    let (first, signs) = s.split_first()?;
    let first = usize::from(DIGITS[usize::from(*first)]);
    let (negative, further) = if first < ZERO { (true, ZERO - 1 - first) } else { (false, first - ZERO) };
    if signs.len() != further || further > 22 {
        return None;
    }
    let flip = if negative { 63 } else { 0 };
    // A number has one text only, and no sign may fall out on the left.
    let top = signs.first().map_or(0, |b| DIGITS[usize::from(*b)] ^ flip);
    if further > 0 && top == 0 || further == 22 && top > 3 {
        return None;
    }
    // Ten signs fit 64 bits, which are faster to compute with.
    let mut bad = 0;
    let mut part = |signs: &[u8]| {
        signs.iter().fold(0u64, |v, b| {
            let digit = DIGITS[usize::from(*b)];
            bad |= digit;
            v << 6 | u64::from((digit ^ flip) & 63)
        })
    };
    let v = if further <= 10 {
        i128::from(part(signs))
    } else {
        let (high, low) = signs.split_at(further - 10);
        let (top, high) = high.split_at(high.len().saturating_sub(10));
        ((u128::from(part(top)) << 60 | u128::from(part(high))) << 60 | u128::from(part(low))) as i128
    };
    if bad & 64 != 0 || v < 0 {
        return None;
    }
    checked(if negative { !v } else { v }).ok()
}

const ONES: u64 = 0x0101_0101_0101_0101;

/// What eight signs stand for, each in its byte. The second number is 0 if all of them are signs.
#[inline(always)]
fn eight(x: u64) -> (u64, u64) {
    // 1 in each byte that is at least `t`. None is above 127.
    let from = |x: u64, t: u64| ((x + ONES * (0x80 - t)) >> 7) & ONES;
    let plain = x & (ONES * 0x7f);
    let d = plain
        .wrapping_sub(ONES * 0x2d)
        .wrapping_sub(from(plain, 0x30) * 2 + from(plain, 0x41) * 7 + from(plain, 0x5f) * 4 + from(plain, 0x61));
    // Only signs come back.
    let digits = d & (ONES * 0x3f);
    let back = digits + ONES * 0x2d + from(digits, 1) * 2 + from(digits, 11) * 7 + from(digits, 37) * 4 + from(digits, 38);
    (digits, (back ^ x) | (d ^ digits))
}

/// The 48 bits of eight digits with 6 bits each, the first one on top.
#[inline(always)]
fn packed(d: u64) -> u64 {
    let d = (d >> 2 & 0x0fc0_0fc0_0fc0_0fc0) | (d & 0x003f_003f_003f_003f);
    let d = (d >> 4 & 0x00ff_f000_00ff_f000) | (d & 0x0000_0fff_0000_0fff);
    (d >> 8 & 0x0000_ffff_ff00_0000) | (d & 0x00ff_ffff)
}

/// `decode` of `all[from..to]`. Faster if there are at least 16 bytes before the end, whatever they are.
#[inline]
pub fn decode_in(all: &[u8], from: usize, to: usize) -> Option<i128> {
    let further = to.wrapping_sub(from).wrapping_sub(1);
    let window = to.checked_sub(16).filter(|_| (1..=16).contains(&further)).and_then(|w| all.get(w..to));
    let Some(window) = window else { return decode_bytes(&all[from..to]) };
    let first = usize::from(DIGITS[usize::from(all[from])]);
    let negative = first < ZERO;
    if first != if negative { ZERO - 1 - further } else { ZERO + further } {
        return None;
    }
    let signs = u128::from_be_bytes(window.try_into().expect("16 bytes"));
    // What is before the signs becomes zeros.
    let keep = u128::MAX >> (128 - 8 * further);
    let signs = (signs & keep) | (0x2d2d_2d2d_2d2d_2d2d_2d2d_2d2d_2d2d_2d2d & !keep);
    let flip = if negative { 0x3f3f_3f3f_3f3f_3f3f_3f3f_3f3f_3f3f_3f3f & keep } else { 0 };
    let ((high, bad), (low, worse)) = (eight((signs >> 64) as u64), eight(signs as u64));
    let (high, low) = (packed(high ^ (flip >> 64) as u64), packed(low ^ flip as u64));
    let v = u128::from(high) << 48 | u128::from(low);
    // A number has one text only.
    if bad | worse != 0 || v >> (6 * (further - 1)) == 0 {
        return None;
    }
    // Not more than 96 bits, so within the limit.
    Some(if negative { !(v as i128) } else { v as i128 })
}

/// Of a value in a column or an expression. SQL never makes one that is none.
pub fn value(s: &str) -> Result<i128> {
    decode(s).ok_or_else(|| Error::Unreadable("a text that stands for no decimal with up to 38 digits".into()))
}

/// As `decimal::parse`.
pub fn parse(s: &str, scale: u8) -> Option<i128> {
    let d = decimal::digits(s, scale)?;
    let mut v = 0i128;
    for b in d.all() {
        // Before, because ten times as much may be too large for an i128.
        if v >= LIMIT / 10 {
            return None;
        }
        v = v * 10 + i128::from(b - b'0');
    }
    Some(if d.negative { -v } else { v })
}

/// As `decimal::parse_rounded`.
pub fn parse_rounded(s: &str, scale: u8) -> Option<i128> {
    let (v, up) = decimal::rounded(s, scale, parse)?;
    checked(v + i128::from(up)).ok()
}

/// As `decimal::format`.
pub fn format(v: i128, scale: u8) -> String {
    let sign = if v < 0 { "-" } else { "" };
    let (v, one) = (v.unsigned_abs(), 10u128.pow(scale.into()));
    match scale {
        0 => format!("{sign}{v}"),
        _ => format!("{sign}{}.{:0width$}", v / one, v % one, width = scale.into()),
    }
}

/// The text in a column as a number with its point. Damaged data shows as it is.
pub fn show(s: &str, scale: u8) -> String {
    decode(s).map_or_else(|| s.into(), |v| format(v, scale))
}

/// Without the last `digits`. A half is rounded away from zero.
pub fn without(v: i128, digits: u8) -> i128 {
    let one = 10i128.pow(digits.into());
    // The rest is below 10^38, twice of which an i128 does not hold.
    let (whole, rest) = (v / one, v % one);
    whole + if digits > 0 && rest.abs() >= one / 2 { v.signum() } else { 0 }
}

/// The nearest f64.
pub fn to_f64(v: i128, scale: u8) -> f64 {
    // Both are exact below these limits, and then the division rounds only once.
    if v.unsigned_abs() < 1 << 53 && scale <= 22 {
        return v as f64 / 10f64.powi(scale.into());
    }
    format(v, scale).parse().expect("digits with a point")
}

/// What `x` is with so many places, a half away from zero. What counts is the exact value of `x`.
pub fn from_f64(x: f64, scale: u8) -> Result<i128> {
    if !x.is_finite() || x.abs() >= 1e38 {
        return Err(Error::Overflow);
    }
    // An f64 has at most 1074 places, and all of them are written here.
    parse_rounded(&format!("{x:.1074}"), scale).ok_or(Error::Overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_sort_as_their_numbers_do() {
        let mut all = vec![LIMIT - 1, LIMIT / 2, i128::from(i64::MAX), 0, 1, 2, 31, 32, 99];
        for bits in (6..126).step_by(6) {
            all.extend([(1 << bits) - 1, 1 << bits, (1 << bits) + 1, 3 << (bits - 1)]);
        }
        all.extend(all.clone().into_iter().map(|v| -v));
        all.retain(|v| checked(*v).is_ok());
        all.sort();
        all.dedup();
        assert!(all.len() > 150);
        let texts: Vec<String> = all.iter().map(|v| encode(*v)).collect();
        assert!(texts.windows(2).all(|w| w[0] < w[1]), "{texts:?}");
        for (v, t) in all.iter().zip(&texts) {
            assert_eq!(decode(t), Some(*v), "{t}");
            for before in ["", "x", "-zA_0 <b9{-zA_0 <b9{", "zzzzzzzzzzzzzzzzzzzz", "--------------------"] {
                let all = format!("{before}{t}");
                assert_eq!(decode_in(all.as_bytes(), before.len(), all.len()), Some(*v), "{all}");
            }
            assert!(t.len() <= 23);
        }
        assert_eq!([encode(0), encode(-1), encode(1)], ["V", "U", "W0"]);
    }

    #[test]
    fn other_texts_are_no_numbers() {
        for s in ["", "V0", "W", "W-", "Tz", "W00", "é", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", "W,", "1.5"] {
            assert_eq!(decode(s), None, "{s}");
        }
        // Any byte at any place is read as it is one by one.
        let mut all = *b"zzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
        for further in 1..=17 {
            for negative in [false, true] {
                let from = all.len() - further - 1;
                all[from] = SIGNS[if negative { ZERO - 1 - further } else { ZERO + further }];
                for at in from..all.len() {
                    let before = all[at];
                    for b in 0..=255 {
                        all[at] = b;
                        assert_eq!(decode_in(&all, from, all.len()), decode_bytes(&all[from..]), "{b} at {at}, {further} signs");
                    }
                    all[at] = before;
                }
                all[from] = b'z';
                all[from + 1..].fill(if negative { b'a' } else { b'Z' });
            }
        }
        assert!(encode(LIMIT - 1).starts_with('q'));
        assert_eq!(decode(&format!("q{}", "z".repeat(22))), None);
    }

    #[test]
    fn digits_and_back() {
        let nines = "9".repeat(38);
        assert_eq!(parse(&nines, 0), Some(LIMIT - 1));
        assert_eq!(parse(&format!("-{nines}"), 0), Some(1 - LIMIT));
        assert_eq!(parse(&format!("1{}", "0".repeat(38)), 0), None);
        assert_eq!(parse("1", 38), None);
        assert_eq!(format(parse("-0.5", 38).unwrap(), 38), format!("-0.5{}", "0".repeat(37)));
        assert_eq!(parse("1.25", 1), None);
        assert_eq!(parse_rounded("1.25", 1), Some(13));
        assert_eq!(parse_rounded("-1.25", 1), Some(-13));
        assert_eq!(parse_rounded(&format!("{nines}.5"), 0), None);
        assert_eq!(format(-5, 2), "-0.05");
        for s in ["", "-", "1e3", "x", "1.2.3"] {
            assert_eq!(parse_rounded(s, 2), None, "{s}");
        }
    }

    #[test]
    fn rounding_and_doubles() {
        assert_eq!([without(149, 2), without(150, 2), without(-150, 2), without(-149, 2), without(7, 0)], [1, 2, -2, -1, 7]);
        assert_eq!(without(LIMIT - 1, 38), 1);
        assert_eq!(without(LIMIT / 2 - 1, 38), 0);
        assert_eq!(to_f64(12_345_678_901_234_567_890_123, 3), 12_345_678_901_234_567_890.123);
        assert_eq!(to_f64(-25, 1), -2.5);
        assert_eq!(from_f64(1e20, 2).unwrap(), 10i128.pow(22));
        assert_eq!(from_f64(-2.5, 0).unwrap(), -3);
        // 2.675 is a little less than it says.
        assert_eq!(from_f64(2.675, 2).unwrap(), 267);
        for x in [f64::NAN, f64::INFINITY, 1e38, -1e300] {
            assert_eq!(from_f64(x, 0), Err(Error::Overflow));
        }
        assert_eq!(from_f64(1e37, 2), Err(Error::Overflow));
        assert_eq!(from_f64(5e-324, 38).unwrap(), 0);
    }
}
