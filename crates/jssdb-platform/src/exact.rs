//! Numbers in JSON that are longer than what a computer calculates with.

use serde_json::{Number, Value as Json};
use std::cell::Cell;
use std::io::{self, Read};
use std::rc::Rc;

/// The digits of a number without zeros at its ends, and where its decimal point is: 1.50 is 15 and 1.
fn parts(number: &str) -> Option<(bool, &str, String, i64)> {
    let (minus, rest) = number.strip_prefix('-').map_or((false, number), |r| (true, r));
    let (mantissa, exponent) = rest.split_once(['e', 'E']).map_or((rest, "0"), |(m, e)| (m, e));
    let (whole, part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let exponent: i64 = exponent.strip_prefix('+').unwrap_or(exponent).parse().ok()?;
    let digits = format!("{whole}{part}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let cut = digits.trim_start_matches('0');
    let point = whole.len() as i64 + exponent.checked_sub((digits.len() - cut.len()) as i64)?;
    let digits = cut.trim_end_matches('0').to_string();
    Some(if digits.is_empty() { (false, rest, digits, 0) } else { (minus, rest, digits, point) })
}

/// A number such as 1.5e3 or 5.0 without exponent and without zeros behind it, with all its digits.
pub fn plain(number: &str) -> Option<String> {
    let (minus, _, digits, point) = parts(number)?;
    // Nothing that fits into a column is longer.
    if digits.is_empty() {
        return Some("0".into());
    }
    if point.abs() > 400 {
        return None;
    }
    let sign = if minus { "-" } else { "" };
    Some(match usize::try_from(point) {
        Ok(p) if p >= digits.len() => format!("{sign}{digits}{}", "0".repeat(p - digits.len())),
        Ok(p) if p > 0 => format!("{sign}{}.{}", &digits[..p], &digits[p..]),
        _ => format!("{sign}0.{}{digits}", "0".repeat(point.unsigned_abs() as usize)),
    })
}

/// Whether reading this number as JSON loses digits that somebody wrote on purpose.
fn is_lost(number: &str) -> bool {
    if number.len() < 16 || number.parse::<i64>().is_ok() || number.parse::<u64>().is_ok() {
        return false;
    }
    let Some(float) = number.parse::<f64>().ok().filter(|f| f.is_finite()) else { return false };
    let Some(own) = parts(number) else { return false };
    let is = |text: String| parts(&text).is_some_and(|p| (p.0, &p.2, p.3) == (own.0, &own.2, own.3));
    // As serde_json writes it, because that is what is stored. Between two equally short ones Rust itself takes another.
    if Number::from_f64(float).is_some_and(|n| is(n.to_string())) {
        return false;
    }
    // Some programs write all the digits that a float has: 1.1 as 1.1000000000000001. Nobody meant those.
    let written = number.split(['e', 'E']).next().unwrap_or("").trim_start_matches(['-', '0', '.']).bytes().filter(u8::is_ascii_digit).count();
    let behind = own.2.len() as i64 - own.3;
    behind < 6 || !is(format!("{float:.*e}", written.saturating_sub(1)))
}

/// About how much memory an answer may take once it is read.
const MOST: u64 = 2 << 30;
const TOO_MUCH: &str = "eine Antwort ist so groß, dass sie nicht in den Speicher passt";

/// About how much memory a byte of JSON leads to. Small values and objects take many times as much as their text.
fn cost(byte: u8) -> u64 {
    match byte {
        b'{' => 700,
        b',' | b'[' => 32,
        _ => 1,
    }
}

/// Whether this fits into the memory as JSON.
pub fn fits(text: &str) -> Result<(), String> {
    let all: u64 = text.bytes().map(cost).sum();
    if all > MOST { Err(TOO_MUCH.into()) } else { Ok(()) }
}

/// Stops reading when a single value becomes too large. Whoever reads sets the sum back after each value.
pub struct Meter<R> {
    pub inner: R,
    pub sum: Rc<Cell<u64>>,
}

impl<R: Read> Read for Meter<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.sum.set(self.sum.get() + buf[..n].iter().map(|b| cost(*b)).sum::<u64>());
        if self.sum.get() > MOST { Err(io::Error::other(TOO_MUCH)) } else { Ok(n) }
    }
}

/// Read JSON. Numbers with more digits than a float holds become texts, so that none is lost.
pub fn json(text: &str) -> serde_json::Result<Json> {
    let bytes = text.as_bytes();
    let (mut out, mut done, mut at) = (String::new(), 0, 0);
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += 1 + usize::from(bytes[at] == b'\\');
                }
                at += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = at;
                while at < bytes.len() && matches!(bytes[at], b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E') {
                    at += 1;
                }
                // What is no number must stay a mistake.
                if is_lost(&text[start..at]) && serde_json::from_str::<Number>(&text[start..at]).is_ok() {
                    out.push_str(&text[done..start]);
                    out.extend(["\"", &text[start..at], "\""]);
                    done = at;
                }
            }
            _ => at += 1,
        }
    }
    if done == 0 {
        return serde_json::from_str(text);
    }
    out.push_str(&text[done..]);
    serde_json::from_str(&out)
}

/// The same for what may be no text at all.
pub fn read(bytes: &[u8]) -> serde_json::Result<Json> {
    std::str::from_utf8(bytes).map_or_else(|_| serde_json::from_slice(bytes), json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_all_their_digits() {
        for (from, to) in [("1.50", "1.5"), ("5.0", "5"), ("1e3", "1000"), ("-1.25E-3", "-0.00125"), ("0.0", "0"), ("-0", "0"), ("0.1e1", "1"),
            ("12.5e+1", "125"), ("1234567890123456.780", "1234567890123456.78"), ("9007199254740993.0", "9007199254740993")] {
            assert_eq!(plain(from).as_deref(), Some(to), "{from}");
        }
        assert_eq!([plain("x"), plain(""), plain("1e999999999999"), plain("1e99999999999999999999")], [None, None, None, None]);
    }

    #[test]
    fn what_has_no_room_is_refused() {
        assert!(fits("[{\"a\":1}]").is_ok());
        assert!(fits(&"0,".repeat(1 << 20)).is_ok());
        // 20 MB of small objects.
        assert!(fits(&"{},".repeat(7 << 20)).is_err());
        let sum = Rc::new(Cell::new(0));
        let mut all = Meter { inner: io::repeat(b'{').take(16 << 20), sum: sum.clone() };
        assert!(io::copy(&mut all, &mut io::sink()).is_err());
        sum.set(0);
        assert_eq!(all.read(&mut [0; 10]).unwrap(), 10);
    }

    #[test]
    fn only_numbers_that_would_change_become_texts() {
        let read = |t: &str| json(t).unwrap().to_string();
        for same in [r#"{"a":[1,-2.5,18446744073709551615,0.30000000000000004],"b":"x \" 12345678901234567890123"}"#, "[1.7976931348623157e+308]", "-9223372036854775808"] {
            assert_eq!(read(same), same);
        }
        assert_eq!(read("[1.1000000000000001, 1.50]"), "[1.1,1.5]");
        assert_eq!(read(r#"{"a": 1234567890123456.78, "b":[12345678901234567890123 ,-99999999999999.991]}"#),
            r#"{"a":"1234567890123456.78","b":["12345678901234567890123","-99999999999999.991"]}"#);
        // Also where little is left of it, and where only a float was written with all its digits.
        for lost in ["2026000000000000000001", "500123456789012.03", "232762829599804.63", "266451428128123.63", "0.123456789012345678", "1000000000000000000000.5"] {
            assert_eq!(read(lost), format!("\"{lost}\""));
        }
        for float in ["0.78872335113551317", "-0.1000000000000000055511151231257827", "0.10000000000000000", "1.4999999999999999e-7"] {
            assert!(json(float).unwrap().is_number(), "{float}");
        }
        for wrong in ["[1234567890123456.78.9]", "[01234567890123456.78]", "[1234567890123456.78", "\"abc", "\"abc\\"] {
            assert!(json(wrong).is_err(), "{wrong}");
        }
    }
}
