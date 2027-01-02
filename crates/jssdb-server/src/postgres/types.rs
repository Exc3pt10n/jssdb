//! PostgreSQL's names for JSSDB's types, and values as text and in binary.

use super::wire::{Problem, Res, fail};
use jssdb_sql::ParamType;
use jssdb_types::{DataType, Field, Meaning, Value, decimal, long, time};
use std::borrow::Cow;

pub const BOOL: u32 = 16;
pub const INT8: u32 = 20;
const INT2: u32 = 21;
const INT4: u32 = 23;
const OID: u32 = 26;
pub const TEXT: u32 = 25;
const FLOAT4: u32 = 700;
pub const FLOAT8: u32 = 701;
const UNKNOWN: u32 = 705;
/// char, name, bpchar and varchar.
const OTHER_TEXTS: [u32; 4] = [18, 19, 1042, 1043];
pub const DATE: u32 = 1082;
pub const TIMESTAMP: u32 = 1114;
const TIMESTAMPTZ: u32 = 1184;
pub const NUMERIC: u32 = 1700;

/// Days from 1970 to 2000, where PostgreSQL begins to count.
const TO_2000: i64 = 10_957;

pub fn oid((ty, meaning): ParamType) -> u32 {
    match (ty, meaning) {
        (DataType::Bool, _) => BOOL,
        (DataType::Int64, Meaning::Plain) => INT8,
        (DataType::Int64, Meaning::Date) => DATE,
        (DataType::Int64, Meaning::Timestamp) => TIMESTAMP,
        (DataType::Int64, Meaning::Instant) => TIMESTAMPTZ,
        (DataType::Int64, Meaning::Decimal(_)) => NUMERIC,
        (DataType::Float64, _) => FLOAT8,
        (DataType::Utf8, Meaning::Long(_)) => NUMERIC,
        (DataType::Utf8, _) => TEXT,
        (DataType::Int64, Meaning::Long(_)) => unreachable!("only texts are long decimals"),
    }
}

/// What a modifier says about a decimal.
fn digits(most: u8, places: u8) -> i32 {
    (i32::from(most) << 16 | i32::from(places)) + 4
}

/// Bytes of a value, or -1 if that varies, and the digits and decimal places of a decimal.
pub fn size(f: &Field) -> (i16, i32) {
    match oid((f.ty, f.meaning)) {
        BOOL => (1, -1),
        DATE => (4, -1),
        INT8 | FLOAT8 | TIMESTAMP | TIMESTAMPTZ => (8, -1),
        _ => match f.meaning {
            Meaning::Decimal(places) => (-1, digits(decimal::MAX_SCALE, places)),
            Meaning::Long(places) => (-1, digits(long::MAX_DIGITS, places)),
            _ => (-1, -1),
        },
    }
}

/// The type of a parameter that the client declares, or `None` if it leaves that to the statement.
pub fn declared(oid: u32) -> Res<Option<ParamType>> {
    let plain = |t| Ok(Some((t, Meaning::Plain)));
    match oid {
        0 | UNKNOWN => Ok(None),
        BOOL => plain(DataType::Bool),
        INT2 | INT4 | INT8 | OID => plain(DataType::Int64),
        FLOAT4 | FLOAT8 => plain(DataType::Float64),
        TEXT => plain(DataType::Utf8),
        o if OTHER_TEXTS.contains(&o) => plain(DataType::Utf8),
        DATE => Ok(Some((DataType::Int64, Meaning::Date))),
        TIMESTAMP => Ok(Some((DataType::Int64, Meaning::Timestamp))),
        TIMESTAMPTZ => Ok(Some((DataType::Int64, Meaning::Instant))),
        // How many places it has turns out with its value.
        NUMERIC => Ok(Some((DataType::Int64, Meaning::Decimal(0)))),
        o => Err(Problem::unsupported(format!("parameters of the type with the number {o}"))),
    }
}

/// Append a value of a column that was announced as `oid`; false for NULL.
pub fn write(out: &mut Vec<u8>, f: &Field, v: &Value, oid: u32, binary: bool) -> Res<bool> {
    // The number of decimal places, and with it whether a number is a decimal at all, may depend on parameters.
    let v = &match (v, f.meaning) {
        (Value::Int64(v), Meaning::Decimal(places)) if oid == FLOAT8 => {
            Value::Float64(*v as f64 / decimal::power(places) as f64)
        }
        (Value::Utf8(s), Meaning::Long(places)) if oid == FLOAT8 => {
            Value::Float64(long::to_f64(long::value(s).map_err(|e| Problem::new("XX001", e.to_string()))?, places))
        }
        _ => v.clone(),
    };
    match v {
        Value::Null => return Ok(false),
        Value::Utf8(s) if matches!(f.meaning, Meaning::Long(_)) => {
            let Meaning::Long(places) = f.meaning else { unreachable!("just matched") };
            let text = long::show(s, places);
            if binary && oid == NUMERIC { write_numeric(out, &text) } else { out.extend(text.as_bytes()) }
        }
        Value::Bool(b) if binary => out.push((*b).into()),
        Value::Bool(b) => out.push(if *b { b't' } else { b'f' }),
        Value::Utf8(s) => {
            if s.contains('\0') {
                return fail("22021", "a text with a zero byte, which the protocol cannot carry");
            }
            out.extend(s.as_bytes());
        }
        Value::Float64(v) if oid == NUMERIC => {
            // As many digits as it takes to tell it from others.
            let text = if v.is_finite() { format!("{v}") } else { "NaN".into() };
            if binary { write_numeric(out, &text) } else { out.extend(text.as_bytes()) }
        }
        Value::Float64(v) if binary => out.extend(v.to_be_bytes()),
        Value::Float64(v) => out.extend(float(*v).as_bytes()),
        Value::Int64(v) => match (f.meaning, binary) {
            (Meaning::Plain, false) => out.extend(v.to_string().as_bytes()),
            (Meaning::Plain, true) => out.extend(v.to_be_bytes()),
            (Meaning::Decimal(places), false) => out.extend(decimal::format(*v, places).as_bytes()),
            (Meaning::Decimal(places), true) => write_numeric(out, &decimal::format(*v, places)),
            (Meaning::Date, false) => out.extend(era(*v, time::format_date).as_bytes()),
            (Meaning::Timestamp, false) => out.extend(era(*v, time::format_timestamp).as_bytes()),
            (Meaning::Long(_), _) => unreachable!("only texts are long decimals"),
            (Meaning::Instant, false) => out.extend(era(*v, time::format_instant).as_bytes()),
            (Meaning::Date, true) => match v.checked_sub(TO_2000).and_then(|v| i32::try_from(v).ok()) {
                Some(v) => out.extend(v.to_be_bytes()),
                None => return fail("22008", "a date outside the range of the protocol"),
            },
            (Meaning::Timestamp | Meaning::Instant, true) => match v.checked_sub(TO_2000 * time::MICROS_PER_DAY) {
                Some(v) => out.extend(v.to_be_bytes()),
                None => return fail("22008", "a timestamp outside the range of the protocol"),
            },
        },
    }
    Ok(true)
}

pub fn float(v: f64) -> String {
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    // `1.0` and `1e300`; PostgreSQL leaves out the `.0`.
    let s = format!("{v:?}");
    s.strip_suffix(".0").map_or(s.clone(), String::from)
}

/// PostgreSQL has no year 0 and writes earlier ones as `0001-01-01 BC`.
fn era(v: i64, format: fn(i64) -> String) -> String {
    let s = format(v);
    // The year is the only part that can have a minus in front or be 0000.
    let (year, rest) = match s.strip_prefix('-') {
        Some(s) => s.split_once('-').map(|(y, r)| (y.parse::<i64>().unwrap_or(0) + 1, r)),
        None => s.strip_prefix("0000-").map(|r| (1, r)),
    }
    .unwrap_or((0, ""));
    if year == 0 { s } else { format!("{year:04}-{rest} BC") }
}

/// A number written with digits, a point and a sign, or NaN, as groups of four digits.
pub fn write_numeric(out: &mut Vec<u8>, text: &str) {
    let mut head = |groups: &[i16], weight: i16, sign: u16, places: i16| {
        out.extend((groups.len() as i16).to_be_bytes());
        out.extend(weight.to_be_bytes());
        out.extend(sign.to_be_bytes());
        out.extend(places.to_be_bytes());
        groups.iter().for_each(|g| out.extend(g.to_be_bytes()));
    };
    if text == "NaN" {
        return head(&[], 0, 0xC000, 0);
    }
    let (negative, digits) = text.strip_prefix('-').map_or((false, text), |d| (true, d));
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    // The point is between two groups.
    let padded = format!("{}{whole}{fraction}{}", "0".repeat(whole.len().next_multiple_of(4) - whole.len()),
        "0".repeat(fraction.len().next_multiple_of(4) - fraction.len()));
    let mut groups: Vec<i16> = (0..padded.len() / 4).map(|i| padded[4 * i..4 * i + 4].parse().unwrap_or(0)).collect();
    let mut weight = whole.len().div_ceil(4) as i16 - 1;
    while groups.last() == Some(&0) {
        groups.pop();
    }
    let zeros = groups.iter().take_while(|g| **g == 0).count();
    groups.drain(..zeros);
    weight = if groups.is_empty() { 0 } else { weight - zeros as i16 };
    head(&groups, weight, if negative && !groups.is_empty() { 0x4000 } else { 0 }, fraction.len() as i16);
}

/// The inverse of `write_numeric`.
fn read_numeric(b: &[u8]) -> Option<String> {
    let mut words = b.chunks(2).map(|c| <[u8; 2]>::try_from(c).ok().map(u16::from_be_bytes));
    let mut word = || words.next().flatten();
    let (n, weight, sign, places) = (word()?, word()? as i16, word()?, word()?);
    if b.len() != 8 + 2 * usize::from(n) || !matches!(sign, 0 | 0x4000) {
        return None;
    }
    // More cannot fit anyway, and the numbers could be anything.
    if !(-10..=10).contains(&weight) || n > 20 || places > 80 {
        return None;
    }
    let groups: Vec<u16> = (0..n).map(|_| word().filter(|g| *g < 10_000)).collect::<Option<_>>()?;
    let group = |power: i16| usize::try_from(weight - power).ok().and_then(|i| groups.get(i)).copied().unwrap_or(0);
    let mut s = if sign == 0 { String::new() } else { "-".into() };
    (0..=weight.max(0)).rev().for_each(|p| s += &format!("{:04}", group(p)));
    s.push('.');
    let last = weight - n as i16 + 1;
    (last.min(0)..0).rev().for_each(|p| s += &format!("{:04}", group(p)));
    // As many places as were announced, or more if there are digits.
    let end = s.find('.').map_or(s.len(), |i| i + 1 + usize::from(places));
    while s.len() > end && s.ends_with('0') {
        s.pop();
    }
    while s.len() < end {
        s.push('0');
    }
    Some(s)
}

/// A decimal with as many places as it is written with, or fewer if it would not fit.
fn number(s: &str) -> Option<(ParamType, Value)> {
    let digits = s.split_once('.').map_or(0, |(_, f)| f.len());
    let needed = s.split_once('.').map_or(0, |(_, f)| f.trim_end_matches('0').len());
    let short = (needed..=digits.min(decimal::MAX_SCALE.into())).rev().find_map(|places| {
        let places = u8::try_from(places).ok()?;
        Some(((DataType::Int64, Meaning::Decimal(places)), Value::Int64(decimal::parse(s, places)?)))
    });
    short.or_else(|| {
        (needed..=digits.min(long::MAX_DIGITS.into())).rev().find_map(|places| {
            let places = u8::try_from(places).ok()?;
            Some(((DataType::Utf8, Meaning::Long(places)), Value::Utf8(long::encode(long::parse(s, places)?))))
        })
    })
}

/// A decimal written as `-6.5E-8`, as Python does for small ones and for 0 with places, without the exponent.
fn without_exponent(s: &str) -> Option<Cow<'_, str>> {
    let Some((number, exponent)) = s.split_once(['e', 'E']) else { return Some(s.into()) };
    // Further than that no number fits, and a few bytes must not become a long text.
    let exponent = exponent.parse::<i32>().ok().filter(|e| (-100..=100).contains(e))?;
    let unsigned = number.trim_start_matches(['-', '+']);
    let sign = &number[..number.len() - unsigned.len()];
    let (whole, places) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let mut digits = format!("{whole}{places}");
    if sign.len() > 1 || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let point = whole.len() as i32 + exponent;
    if point < 1 {
        digits.insert_str(0, &"0".repeat((1 - point) as usize));
    }
    let point = point.max(1) as usize;
    if point >= digits.len() {
        digits.extend(std::iter::repeat_n('0', point - digits.len()));
        return Some(format!("{sign}{digits}").into());
    }
    Some(format!("{sign}{}.{}", &digits[..point], &digits[point..]).into())
}

/// The time zone behind a date or time, which PostgreSQL ignores for types without one.
fn without_zone(s: &str) -> &str {
    let Some(clock) = s.get(10..) else { return s };
    let end = clock.find(['+', 'Z']).or_else(|| clock.rfind('-'));
    s[..end.map_or(s.len(), |i| 10 + i)].trim_end()
}

/// Microseconds that the zone in `s` is ahead of UTC.
fn zone(s: &str) -> Option<i64> {
    let z = s.get(without_zone(s).len()..)?.trim();
    if z.is_empty() || z == "Z" {
        return Some(0);
    }
    let (sign, z) = match z.strip_prefix('-') {
        Some(z) => (-1, z),
        None => (1, z.strip_prefix('+')?),
    };
    let mut seconds = 0;
    for (p, unit) in z.split(':').zip([3600, 60, 1]) {
        seconds += p.parse::<u8>().ok().filter(|p| *p < 60).map(i64::from)? * unit;
    }
    Some(sign * seconds * time::MICROS_PER_SECOND)
}

/// The value of a parameter, with the type `ty` and declared as `oid`. A decimal brings its own places.
pub fn read(b: &[u8], ty: ParamType, oid: u32, binary: bool) -> Res<(ParamType, Value)> {
    let bad = || Problem::new(if binary { "22P03" } else { "22P02" }, format!("a parameter is no valid {}", ty.1.type_name(ty.0)));
    let int = |v: i64| (ty, Value::Int64(v));
    // A long decimal is read like any other.
    let ty = if matches!(ty.1, Meaning::Long(_)) { (DataType::Int64, Meaning::Decimal(0)) } else { ty };
    if ty.0 == DataType::Utf8 {
        let s = std::str::from_utf8(b).map_err(|_| Problem::new("22021", "text that is not UTF-8"))?;
        return Ok((ty, Value::Utf8(s.into())));
    }
    if !binary {
        let s = std::str::from_utf8(b).map_err(|_| bad())?.trim();
        let v = match ty {
            (DataType::Bool, _) => match s.to_ascii_lowercase().as_str() {
                "t" | "true" | "1" | "y" | "yes" | "on" => Some((ty, Value::Bool(true))),
                "f" | "false" | "0" | "n" | "no" | "off" => Some((ty, Value::Bool(false))),
                _ => None,
            },
            (DataType::Float64, _) => s.parse().ok().map(|v| (ty, Value::Float64(v))),
            (_, Meaning::Plain) => s.parse().ok().map(int),
            (_, Meaning::Decimal(_) | Meaning::Long(_)) => without_exponent(s).and_then(|s| number(&s)),
            (_, Meaning::Date) => s.get(..10).filter(|_| s.len() == 10 || time::parse_timestamp(without_zone(s)).is_some())
                .and_then(time::parse_date).map(int),
            (_, Meaning::Timestamp | Meaning::Instant) => {
                let has_zone = ty.1 == Meaning::Instant || oid == TIMESTAMPTZ;
                let ahead = if has_zone { zone(s).ok_or_else(bad)? } else { 0 };
                time::parse_timestamp(without_zone(s)).map(|t| int(t - ahead))
            }
        };
        return v.ok_or_else(bad);
    }
    let whole = || match *b {
        [a, b] => Some(i64::from(i16::from_be_bytes([a, b]))),
        [a, b, c, d] if oid == OID => Some(i64::from(u32::from_be_bytes([a, b, c, d]))),
        [a, b, c, d] => Some(i64::from(i32::from_be_bytes([a, b, c, d]))),
        _ => b.try_into().ok().map(i64::from_be_bytes),
    };
    let v = match ty {
        (DataType::Bool, _) => match b {
            [v @ (0 | 1)] => Some((ty, Value::Bool(*v == 1))),
            _ => None,
        },
        (DataType::Float64, _) => match *b {
            // The decimal that was meant, not the f64 nearest to the f32.
            [a, b, c, d] => f32::from_be_bytes([a, b, c, d]).to_string().parse().ok(),
            _ => b.try_into().ok().map(f64::from_be_bytes),
        }
        .map(|v| (ty, Value::Float64(v))),
        (_, Meaning::Plain) => whole().map(int),
        (_, Meaning::Decimal(_) | Meaning::Long(_)) => read_numeric(b).and_then(|s| number(&s)),
        (_, Meaning::Date) if b.len() == 4 => whole().map(|v| int(v + TO_2000)),
        (_, Meaning::Date) => None,
        (_, Meaning::Timestamp | Meaning::Instant) if b.len() == 8 => {
            whole().and_then(|v| v.checked_add(TO_2000 * time::MICROS_PER_DAY)).map(int)
        }
        (_, Meaning::Timestamp | Meaning::Instant) => None,
    };
    let v = v.ok_or_else(bad)?;
    // The compiler reads them as text, which holds years 0001 to 9999.
    let known = match (&v.1, ty.1) {
        (Value::Int64(d), Meaning::Date) => time::parse_date(&time::format_date(*d)).is_some(),
        (Value::Int64(t), Meaning::Timestamp | Meaning::Instant) => time::parse_timestamp(&time::format_timestamp(*t)).is_some(),
        _ => true,
    };
    if known { Ok(v) } else { fail("22008", "a parameter outside the years 0001 to 9999") }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEC: ParamType = (DataType::Int64, Meaning::Decimal(0));
    const DAY: ParamType = (DataType::Int64, Meaning::Date);
    const TIME: ParamType = (DataType::Int64, Meaning::Timestamp);

    fn show((ty, v): (ParamType, Value)) -> String {
        Field::new("x", ty.0, true).meaning(ty.1).show(&v)
    }

    #[test]
    fn decimals_in_binary() {
        for s in ["0", "0.00", "1", "-1", "9999", "10000", "0.0001", "0.00010", "-12345678.90", "100000000", "1234.5678",
            "9223372036854775807", "99999999999999999999999999999999999999", "-1234567890123456789.0123456789012345678", "0.00000000000000000000000000000000000001", "-9.223372036854775808", "0.000000000000000001", "10.05", "120000.5"] {
            let mut b = vec![];
            write_numeric(&mut b, s);
            assert_eq!(show(read(&b, DEC, NUMERIC, true).unwrap()), s, "{b:?}");
            assert_eq!(show(read(s.as_bytes(), DEC, NUMERIC, false).unwrap()), s);
        }
        // As PostgreSQL sends 12345.670: two groups, the first counting ten thousands.
        let mut b = vec![];
        write_numeric(&mut b, "12345.670");
        assert_eq!(b, [0, 3, 0, 1, 0, 0, 0, 3, 0, 1, 9, 41, 26, 44]);
        for bad in [&[][..], &[0, 1], &[0, 0, 0, 0, 0xC0, 0, 0, 0], &[0, 1, 0, 0, 0, 0, 0, 0], &[0, 1, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF],
            &[0, 1, 0x7F, 0xFF, 0, 0, 0, 0, 0, 1], &[0, 1, 0x80, 0, 0, 0, 0, 0, 0, 1], &[0, 1, 0, 10, 0, 0, 0, 0, 0, 1]] {
            assert!(read(bad, DEC, NUMERIC, true).is_err(), "{bad:?}");
        }
        // Zeros that do not fit are left out, digits are not.
        assert_eq!(show(read(b"1234567890.0000000000", DEC, NUMERIC, false).unwrap()), "1234567890.000000000");
        assert_eq!(show(read(b"1234567890.0000000001", DEC, NUMERIC, false).unwrap()), "1234567890.0000000001");
        assert!(read(&[b'9'; 39], DEC, NUMERIC, false).is_err());
        for (s, want) in [
            ("6E-8", "0.00000006"), ("0E-10", "0.0000000000"), ("-1.25e-3", "-0.00125"), ("1.5E+3", "1500"), ("+12.345E1", "123.45"), ("1E20", "100000000000000000000"),
            ("1E-38", "0.00000000000000000000000000000000000001"),
        ] {
            assert_eq!(show(read(s.as_bytes(), DEC, NUMERIC, false).unwrap()), want, "{s}");
        }
        for bad in ["E5", "1E", "--1E2", "1E-2147483648", "1E999999999", "1E38", "1.2.3E1", ".E1", "1E1E1", "1E 1", "üE1"] {
            assert!(read(bad.as_bytes(), DEC, NUMERIC, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn times_with_and_without_a_zone() {
        let get = |s: &str, ty, oid| read(s.as_bytes(), ty, oid, false).map(show).map_err(|p| p.state);
        for s in ["2020-02-29", "2020-02-29 +01", "2020-02-29 00:00:00-08:30", "2020-02-29T23:59:59Z"] {
            assert_eq!(get(s, DAY, 0).unwrap(), "2020-02-29", "{s}");
        }
        for s in ["2020-02-29 10:00:00.5", "2020-02-29 10:00:00.5+01", "2020-02-29T10:00:00.5-08:30", "2020-02-29 10:00:00.5 +00"] {
            assert_eq!(get(s, TIME, TIMESTAMP).unwrap(), "2020-02-29 10:00:00.5", "{s}");
        }
        for (s, want) in [("2020-03-01 00:30:00+01", "2020-02-29 23:30:00"), ("2020-02-29 10:00:00-08:30", "2020-02-29 18:30:00"),
            ("2020-02-29 10:00:00", "2020-02-29 10:00:00"), ("2020-02-29 10:00:00Z", "2020-02-29 10:00:00")] {
            assert_eq!(get(s, TIME, TIMESTAMPTZ).unwrap(), want, "{s}");
        }
        for s in ["", "2020-02-30", "2020-02-29x", "infinity", "20-02-2020", "2020-02-29 é", "2020-02-2é"] {
            assert_eq!(get(s, DAY, 0), Err("22P02"), "{s}");
            assert_eq!(get(s, TIME, TIMESTAMPTZ), Err("22P02"), "{s}");
        }
        assert!(read(&i32::MAX.to_be_bytes(), DAY, DATE, true).is_err());
        assert!(read(&i64::MAX.to_be_bytes(), TIME, TIMESTAMP, true).is_err());
        let mut day = vec![];
        let f = Field::new("d", DataType::Int64, false).meaning(Meaning::Date);
        assert!(write(&mut day, &f, &Value::Int64(TO_2000 + 1), DATE, true).unwrap());
        assert_eq!(day, [0, 0, 0, 1]);
        assert!(write(&mut day, &f, &Value::Int64(i64::MIN), DATE, true).is_err());
        assert_eq!(era(-719_163, time::format_date), "0001-12-31 BC");
        assert_eq!(era(-719_163 - 366, time::format_date), "0002-12-31 BC");
    }

    #[test]
    fn floats() {
        for (v, want) in [(1.0, "1"), (-0.0, "-0"), (0.1, "0.1"), (1e300, "1e300"), (f64::NAN, "NaN"), (f64::NEG_INFINITY, "-Infinity")] {
            assert_eq!(float(v), want);
        }
        let float = (DataType::Float64, Meaning::Plain);
        for s in ["Infinity", "-infinity", "NaN", "1e5", "inf"] {
            assert!(read(s.as_bytes(), float, FLOAT8, false).is_ok(), "{s}");
        }
        assert!(matches!(read(&0.1f32.to_be_bytes(), float, FLOAT4, true).unwrap().1, Value::Float64(0.1)));
    }
}
