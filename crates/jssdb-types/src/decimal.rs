//! Decimal numbers. They are stored and computed with as integers: the value times ten
//! to the power of the scale, which is the number of decimal places.

/// Ten to this power is the largest that fits an i64.
pub const MAX_SCALE: u8 = 18;

/// `10^scale`. Panics above `MAX_SCALE`.
pub fn power(scale: u8) -> i64 {
    10i64.pow(scale.into())
}

/// The digits of a number without its point, filled up with zeros to the scale.
pub(crate) struct Digits<'a> {
    pub negative: bool,
    whole: &'a [u8],
    places: &'a [u8],
    zeros: usize,
}

impl Digits<'_> {
    pub fn all(&self) -> impl Iterator<Item = u8> {
        self.whole.iter().chain(self.places).copied().chain(std::iter::repeat_n(b'0', self.zeros))
    }
}

pub(crate) fn digits(s: &str, scale: u8) -> Option<Digits<'_>> {
    let (negative, digits) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let scale = usize::from(scale);
    let (kept, rest) = fraction.as_bytes().split_at(fraction.len().min(scale));
    if rest.iter().any(|b| *b != b'0') {
        return None;
    }
    let whole = whole.as_bytes();
    if !whole.iter().chain(kept).all(u8::is_ascii_digit) {
        return None;
    }
    Some(Digits { negative, whole, places: kept, zeros: scale - kept.len() })
}

/// Digits with an optional sign and point, such as `-12.50`. `None` if there are more
/// decimal places than `scale`, trailing zeros aside, or if the result is no i64.
pub fn parse(s: &str, scale: u8) -> Option<i64> {
    let d = digits(s, scale)?;
    let mut v = 0i64;
    // Negative, because i64::MIN has no positive counterpart.
    for b in d.all() {
        v = v.checked_mul(10)?.checked_sub(i64::from(b - b'0'))?;
    }
    if d.negative { Some(v) } else { v.checked_neg() }
}

/// Like `parse`, but further decimal places are rounded, a half away from zero.
pub fn parse_rounded(s: &str, scale: u8) -> Option<i64> {
    let (v, up) = rounded(s, scale, parse)?;
    v.checked_add(up.into())
}

/// The number without its further places, and what rounding adds to it.
pub(crate) fn rounded<T>(s: &str, scale: u8, parse: fn(&str, u8) -> Option<T>) -> Option<(T, i8)> {
    let Some((whole, fraction)) = s.split_once('.').filter(|(_, f)| f.len() > scale.into()) else {
        return parse(s, scale).map(|v| (v, 0));
    };
    // Also makes the cut below one between characters.
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (kept, rest) = fraction.split_at(scale.into());
    // Without decimal places nothing may be left of a number such as `.5`.
    let bare = kept.is_empty() && matches!(whole, "" | "+" | "-");
    let v = parse(&format!("{whole}{}.{kept}", if bare { "0" } else { "" }), scale)?;
    Some((v, match (rest.as_bytes()[0] >= b'5', whole.starts_with('-')) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => -1,
    }))
}

/// Always shows `scale` decimal places.
pub fn format(v: i64, scale: u8) -> String {
    let sign = if v < 0 { "-" } else { "" };
    let (v, one) = (v.unsigned_abs(), power(scale) as u64);
    match scale {
        0 => format!("{sign}{v}"),
        _ => format!("{sign}{}.{:0width$}", v / one, v % one, width = scale.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_back() {
        for v in [0, 1, -1, 99, -100, 12345, i64::MAX, i64::MIN] {
            for scale in 0..=MAX_SCALE {
                let s = format(v, scale);
                assert_eq!(parse(&s, scale), Some(v), "{s}");
            }
        }
        assert_eq!(format(-5, 2), "-0.05");
        assert_eq!(format(i64::MIN, 18), "-9.223372036854775808");
        for (s, want) in [("1", 100), ("+1.5", 150), (".25", 25), ("3.", 300), ("-0.10000", -10), ("007", 700)] {
            assert_eq!(parse(s, 2), Some(want), "{s}");
        }
        for s in ["", "-", ".", "+.", "1.234", "1e2", "--1", "1.2.3", " 1", "1 ", "é", "1.é", "92233720368547758.08", "1,5"] {
            assert_eq!(parse(s, 2), None, "{s}");
        }
        assert_eq!(parse("-92233720368547758.08", 2), Some(i64::MIN));
    }
}
