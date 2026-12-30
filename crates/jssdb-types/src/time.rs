//! Dates and points in time. They are stored and computed with as integers: days and
//! microseconds since 1970-01-01, without a time zone, in the Gregorian calendar.

pub const MICROS_PER_SECOND: i64 = 1_000_000;
pub const MICROS_PER_DAY: i64 = 86_400 * MICROS_PER_SECOND;

/// `YYYY-MM-DD`, years 0001 to 9999.
pub fn parse_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = (digits(&s[..4])?, digits(&s[5..7])?, digits(&s[8..])?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let last = match m {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if y == 0 || !(1..=last).contains(&d) {
        return None;
    }
    // Years starting in March, so that the leap day comes last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    Some(y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468)
}

/// A date, alone or followed by a space or `T` and `HH:MM[:SS[.ffffff]]`.
pub fn parse_timestamp(s: &str) -> Option<i64> {
    if !s.is_ascii() || s.len() < 10 {
        return None;
    }
    let (date, time) = s.split_at(10);
    let days = parse_date(date)? * MICROS_PER_DAY;
    if time.is_empty() {
        return Some(days);
    }
    let time = time.strip_prefix([' ', 'T'])?;
    let (clock, fraction) = match time.split_once('.') {
        Some((c, f)) if c.len() == 8 && (1..=6).contains(&f.len()) => (c, digits(&format!("{f:0<6}"))?),
        Some(_) => return None,
        None => (time, 0),
    };
    let mut parts = clock.split(':');
    let mut next = |limit: i64| {
        let p = parts.next()?;
        digits(p).filter(|n| p.len() == 2 && *n < limit)
    };
    let (h, m) = (next(24)?, next(60)?);
    let s = if clock.len() > 5 { next(60)? } else { 0 };
    parts.next().is_none().then_some(days + ((h * 60 + m) * 60 + s) * MICROS_PER_SECOND + fraction)
}

fn digits(s: &str) -> Option<i64> {
    // `parse` alone would accept a sign.
    if s.bytes().all(|b| b.is_ascii_digit()) { s.parse().ok() } else { None }
}

pub fn format_date(days: i64) -> String {
    // Wider, because any i64 may be stored.
    let z = i128::from(days) + 719_468;
    let (era, day) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    let d = day - (153 * m + 2) / 5 + 1;
    let (y, m) = if m < 10 { (era * 400 + year, m + 3) } else { (era * 400 + year + 1, m - 9) };
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn format_timestamp(micros: i64) -> String {
    let (days, rest) = (micros.div_euclid(MICROS_PER_DAY), micros.rem_euclid(MICROS_PER_DAY));
    let (s, fraction) = (rest / MICROS_PER_SECOND, rest % MICROS_PER_SECOND);
    let mut out = format!("{} {:02}:{:02}:{:02}", format_date(days), s / 3600, s / 60 % 60, s % 60);
    if fraction > 0 {
        out += format!(".{fraction:06}").trim_end_matches('0');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_date_follows_the_one_before() {
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("2013-07-14"), Some(15_900));
        let (first, last) = (parse_date("0001-01-01").unwrap(), parse_date("9999-12-31").unwrap());
        assert_eq!(last - first + 1, 3_652_059);
        let mut before = String::new();
        for d in first..=last {
            let s = format_date(d);
            assert!(parse_date(&s) == Some(d) && s > before, "{d} {s}");
            before = s;
        }
        format_date(i64::MIN);
        format_timestamp(i64::MAX);
    }

    #[test]
    fn times() {
        for s in ["1970-01-01 00:00:00", "1969-12-31 23:59:59.5", "2013-07-14 20:38:47", "2000-02-29 00:00:00.000001"] {
            assert_eq!(format_timestamp(parse_timestamp(s).unwrap()), s);
        }
        assert_eq!(parse_timestamp("1969-12-31T23:59"), Some(-60 * MICROS_PER_SECOND));
        assert_eq!(parse_timestamp("1970-01-02"), Some(MICROS_PER_DAY));
        for s in ["", "2013-7-14", "2013-02-29", "1900-02-29", "2013-13-01", "2013-00-10", "2013-01-00", "0000-01-01",
            "+013-01-01", "2013-01-0é", "2013-01-01 24:00", "2013-01-01 1:00", "2013-01-01 10", "2013-01-01 10:00:60",
            "2013-01-01 10:00.5", "2013-01-01 10:00:00.", "2013-01-01 10:00:00.1234567", "2013-01-01 10:00:00:00", "2013-01-01x10:00"] {
            assert_eq!(parse_timestamp(s), None, "{s}");
        }
    }
}
