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
    if y == 0 || !(1..=12).contains(&m) || !(1..=month_length(y, m)).contains(&d) {
        return None;
    }
    Some(days_until(y, m, d))
}

/// Days from 1970-01-01 to a day of the years 0001 to 9999.
fn days_until(y: i64, m: i64, d: i64) -> i64 {
    // Years starting in March, so that the leap day comes last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468
}

/// The last day of a month.
fn month_length(y: i64, m: i64) -> i64 {
    match m {
        2 => 28 + i64::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days whose parts `near` can compute, more than 100,000 years to both sides.
const NEAR: i64 = 1 << 26;
/// Whole cycles of 400 years, so that none of these is negative.
const CYCLES: u32 = 500;

/// Year, month and day.
pub fn civil(days: i64) -> (i64, i64, i64) {
    if (-NEAR..NEAR).contains(&days) { near(days) } else { far(days) }
}

/// `pick` a number of each day from its year, month and day.
#[inline(always)]
pub fn civil_all(days: &[i64], pick: impl Fn(i64, i64, i64) -> i64) -> Vec<i64> {
    let (lo, hi) = days.iter().fold((0, 0), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
    let one = |(y, m, d)| pick(y, m, d);
    // Loops without a branch, which the compiler turns into SIMD code.
    if lo >= -NEAR && hi < NEAR {
        days.iter().map(|d| one(near(*d))).collect()
    } else {
        days.iter().map(|d| one(far(*d))).collect()
    }
}

/// With numbers of 32 bits and few divisions, all by constants, after Neri and Schneider,
/// "Euclidean affine functions and their application to calendar algorithms".
#[inline(always)]
fn near(days: i64) -> (i64, i64, i64) {
    let n = 4 * (days as u32).wrapping_add(719_468 + 146_097 * CYCLES) + 3;
    let century = n / 146_097;
    // Years begin in March.
    let p = 2_939_745 * u64::from((n % 146_097) | 3);
    let (year, day) = ((p >> 32) as u32, p as u32 / 2_939_745 / 4);
    let n = 2_141 * day + 197_913;
    let (month, day, next) = (n >> 16, (n & 0xffff) / 2_141, u32::from(day >= 306));
    let year = i64::from(100 * century + year + next) - 400 * i64::from(CYCLES);
    (year, i64::from(month - 12 * next), i64::from(day + 1))
}

fn far(days: i64) -> (i64, i64, i64) {
    // Whole cycles of 400 years keep the sum in range for the largest numbers.
    let (days, before) = if days > 0 { (days - 5 * 146_097, 5) } else { (days, 0) };
    let z = days + 719_468;
    let (era, day) = (z.div_euclid(146_097) + before, z.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    let d = day - (153 * m + 2) / 5 + 1;
    if m < 10 { (era * 400 + year, m + 3, d) } else { (era * 400 + year + 1, m - 9, d) }
}

/// The first day of the group of 1, 3 or 12 months that contains a day, counting from January.
pub fn start_of_months(days: i64, group: i64) -> i64 {
    let (y, m, d) = civil(days);
    let whole: i64 = (m - (m - 1) % group..m).map(|m| month_length(y, m)).sum();
    // It only wraps for numbers that are no dates.
    days.wrapping_sub(whole + d - 1)
}

/// The Monday on or before a day.
pub fn start_of_week(days: i64) -> i64 {
    // Day 0 was a Thursday.
    days.wrapping_sub((days.rem_euclid(7) + 3) % 7)
}

/// The same day some months later, or the last day of a shorter month. `None` if that is
/// outside the years 0001 to 9999.
pub fn add_months(days: i64, months: i64) -> Option<i64> {
    let (y, m, d) = civil(days);
    let months = y.checked_mul(12)?.checked_add(m - 1)?.checked_add(months)?;
    let (y, m) = (months.div_euclid(12), months.rem_euclid(12) + 1);
    (1..=9999).contains(&y).then(|| days_until(y, m, d.min(month_length(y, m))))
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

/// A timestamp with what the clocks there were ahead of UTC, as `Z`, `+HH`, `+HHMM` or `+HH:MM`, also after a space.
/// Without it, UTC is meant.
pub fn parse_instant(s: &str) -> Option<i64> {
    if !s.is_ascii() || s.len() < 10 {
        return None;
    }
    let Some(at) = s[10..].find(['+', '-', 'Z', 'z']).map(|i| i + 10) else { return parse_timestamp(s) };
    let (shown, zone) = (s[..at].strip_suffix(' ').unwrap_or(&s[..at]), &s[at..]);
    let ahead = match zone.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign, rest @ ..] => {
            let (h, m) = match rest {
                [_, _] => (&zone[1..], "00"),
                [_, _, b':', _, _] => (&zone[1..3], &zone[4..]),
                [_, _, _, _] => zone[1..].split_at(2),
                _ => return None,
            };
            let (h, m) = (digits(h)?, digits(m)?);
            // No place was ever further away from UTC.
            if h > 15 || m > 59 {
                return None;
            }
            (h * 60 + m) * if *sign == b'-' { -1 } else { 1 }
        }
        [] => return None,
    };
    Some(parse_timestamp(shown)? - ahead * 60 * MICROS_PER_SECOND)
}

pub fn format_instant(micros: i64) -> String {
    format_timestamp(micros) + "+00"
}

fn digits(s: &str) -> Option<i64> {
    // `parse` alone would accept a sign.
    if s.bytes().all(|b| b.is_ascii_digit()) { s.parse().ok() } else { None }
}

pub fn format_date(days: i64) -> String {
    let (y, m, d) = civil(days);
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
    fn instants() {
        for (s, want) in [
            ("2027-01-01 12:00:00.5", "2027-01-01 12:00:00.5+00"), ("2027-01-01T12:00Z", "2027-01-01 12:00:00+00"), ("2027-01-01 00:30 +01", "2026-12-31 23:30:00+00"),
            ("2027-01-01 12:00:00-0330", "2027-01-01 15:30:00+00"), ("2027-01-01+05:45", "2026-12-31 18:15:00+00"),
        ] {
            let t = parse_instant(s).unwrap();
            assert_eq!((format_instant(t).as_str(), parse_instant(want)), (want, Some(t)));
        }
        for bad in ["2027-01-01 12:00+1", "2027-01-01 12:00+16", "2027-01-01 12:00+01:60", "2027-01-01 12:00ZZ", "2027-01-01 12:00+", "2027-01-01 12:00 CET", "2027-01-01 12:00+01:", "-01"] {
            assert_eq!(parse_instant(bad), None, "{bad}");
        }
    }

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
        assert_eq!(format_date(i64::MIN), "-25252734927764585-06-07");
        assert_eq!(format_date(i64::MAX), "25252734927768524-07-27");
        format_timestamp(i64::MAX);
    }

    #[test]
    fn near_days_are_as_all_others() {
        let edges = [-NEAR, -NEAR + 1, NEAR - 1];
        let days: Vec<i64> = (-1_000_000..3_500_000).chain((-NEAR..NEAR).step_by(997)).chain(edges).collect();
        assert!(days.iter().all(|d| near(*d) == far(*d)));
        let pick = |y: i64, m: i64, d: i64| y.wrapping_mul(10_000) + 100 * m + d;
        let same = |days: &[i64]| civil_all(days, pick).iter().zip(days).all(|(got, d)| {
            let (y, m, d) = far(*d);
            *got == pick(y, m, d)
        });
        assert!(same(&days[..1000]) && same(&[0, i64::MIN, i64::MAX, NEAR, -NEAR - 1]) && same(&[]));
    }

    #[test]
    fn months() {
        let add = |d: &str, m| add_months(parse_date(d).unwrap(), m).map(format_date);
        for (d, m, want) in [("1994-01-01", 12, "1995-01-01"), ("1995-12-31", 2, "1996-02-29"), ("1995-12-31", -10, "1995-02-28"),
            ("2000-03-15", -3, "1999-12-15"), ("0001-01-01", 0, "0001-01-01"), ("9999-11-30", 1, "9999-12-30")] {
            assert_eq!(add(d, m).unwrap(), want);
        }
        assert_eq!((add("0001-01-01", -1), add("9999-12-01", 1), add("2000-01-01", i64::MAX)), (None, None, None));
        assert_eq!(add_months(i64::MAX, i64::MIN), None);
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

    #[test]
    fn starts_of_weeks_months_and_years() {
        for days in -800_000i64..3_000_000 {
            let (y, m, _) = civil(days);
            assert_eq!(civil(start_of_months(days, 1)), (y, m, 1));
            assert_eq!(civil(start_of_months(days, 3)), (y, (m - 1) / 3 * 3 + 1, 1));
            assert_eq!(civil(start_of_months(days, 12)), (y, 1, 1));
            let monday = start_of_week(days);
            // 2024-01-01 was a Monday.
            assert!((0..7).contains(&(days - monday)) && (monday - 19_723) % 7 == 0);
        }
        for days in [i64::MIN, i64::MAX] {
            start_of_months(days, 12);
            start_of_week(days);
        }
    }
}
