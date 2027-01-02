//! Time zones: what clocks showed at a point in time, and the other way round, by the database of IANA.
//!
//! The database comes with the program, not from the computer, so the same query has the same result everywhere.

use crate::time::{MICROS_PER_DAY, MICROS_PER_SECOND};
use jiff::tz::{Offset, TimeZoneDatabase};
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};

/// A time zone. Cheap to copy: each one is read once and stays in memory, a few kilobytes of it.
#[derive(Clone, Copy)]
pub struct Zone(&'static Rules);

struct Rules {
    name: String,
    /// What to add to UTC before the first change.
    first: i64,
    /// When clocks were changed, in UTC and as they showed then, and what to add to UTC from there on.
    changes: Vec<(i64, i64, i64)>,
}

/// From here on the rules of today repeat every 400 years, which are whole weeks.
/// Up to 2400, all of them are listed. 1600-01-01 was 135,140 days before 1970.
const REPEATS: i64 = (2 * 146_097 - 135_140) * MICROS_PER_DAY;
const CYCLE: i64 = 146_097 * MICROS_PER_DAY;

static SOURCE: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);
static KNOWN: LazyLock<Mutex<BTreeMap<String, Zone>>> = LazyLock::new(Mutex::default);

impl Zone {
    /// The zone with this name, such as `Europe/Berlin`, in any case.
    pub fn find(name: &str) -> Option<Zone> {
        // The name of an offset such as +02 has the opposite sign for some programs.
        if name.len() > 60 || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            return None;
        }
        let key = name.to_ascii_lowercase();
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(z) = known.get(&key) {
            return Some(*z);
        }
        let zone = Zone(Box::leak(Box::new(read(name)?)));
        known.insert(key, zone);
        Some(zone)
    }

    pub fn name(self) -> &'static str {
        &self.0.name
    }

    /// What clocks show at a point in time.
    pub fn from_utc(self, t: i64) -> i64 {
        let near = within(t);
        let i = self.0.changes.partition_point(|c| c.0 <= near);
        // It only wraps for numbers that are no timestamps.
        t.wrapping_add(self.after(i))
    }

    /// When clocks showed this. What they skipped counts as if they had not been changed, and what they
    /// showed twice as the second time, as in PostgreSQL.
    pub fn to_utc(self, t: i64) -> i64 {
        let near = within(t);
        let i = self.0.changes.partition_point(|c| c.1 <= near);
        t.wrapping_sub(self.after(i))
    }

    /// What to add to UTC after so many changes.
    fn after(self, changes: usize) -> i64 {
        changes.checked_sub(1).map_or(self.0.first, |i| self.0.changes[i].2)
    }
}

/// The same point of an earlier cycle, for which the changes are listed.
fn within(t: i64) -> i64 {
    if t < REPEATS { t } else { REPEATS - CYCLE + (t - REPEATS) % CYCLE }
}

fn read(name: &str) -> Option<Rules> {
    let zone = SOURCE.get(name).ok()?;
    let micros = |o: Offset| i64::from(o.seconds()) * MICROS_PER_SECOND;
    let start = jiff::Timestamp::MIN;
    let first = micros(zone.to_offset(start));
    let mut changes: Vec<(i64, i64, i64)> = Vec::new();
    let mut before = first;
    for c in zone.following(start) {
        let (at, after) = (c.timestamp().as_microsecond(), micros(c.offset()));
        if at >= REPEATS {
            break;
        }
        // Some only give the zone another name.
        if after != before {
            // Clocks that go back show some time twice, and those that go forward skip it. Both end here.
            let shown = changes.last().map_or(i64::MIN, |l| l.1).max(at + after);
            changes.push((at, shown, after));
        }
        before = after;
    }
    Some(Rules { name: zone.iana_name().unwrap_or(name).into(), first, changes })
}

impl fmt::Debug for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Zone({})", self.name())
    }
}

impl PartialEq for Zone {
    fn eq(&self, other: &Zone) -> bool {
        self.name() == other.name()
    }
}

impl Eq for Zone {}

impl Hash for Zone {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name().hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{format_timestamp, parse_timestamp};

    #[test]
    fn clocks_in_berlin() {
        let berlin = Zone::find("europe/berlin").unwrap();
        assert_eq!((berlin.name(), berlin), ("Europe/Berlin", Zone::find("Europe/Berlin").unwrap()));
        let at = |s: &str| parse_timestamp(s).unwrap();
        for (utc, shown) in [
            ("1800-01-01 00:00", "1800-01-01 00:53:28"), ("2027-01-01 12:00", "2027-01-01 13:00:00"), ("2027-07-01 23:30", "2027-07-02 01:30:00"),
            ("2027-03-28 00:59:59.999999", "2027-03-28 01:59:59.999999"), ("2027-03-28 01:00", "2027-03-28 03:00:00"),
            ("2027-10-31 01:00", "2027-10-31 02:00:00"), ("9999-07-01 00:00", "9999-07-01 02:00:00"), ("2400-01-01 00:00", "2400-01-01 01:00:00"),
        ] {
            assert_eq!(format_timestamp(berlin.from_utc(at(utc))), shown, "{utc}");
            assert_eq!(berlin.to_utc(at(shown)), at(utc), "{shown}");
        }
        // Shown twice, and never.
        assert_eq!(berlin.from_utc(at("2027-10-31 00:30")), at("2027-10-31 02:30"));
        assert_eq!(berlin.to_utc(at("2027-10-31 02:30")), at("2027-10-31 01:30"));
        assert_eq!(berlin.to_utc(at("2027-03-28 02:30")), at("2027-03-28 01:30"));
        for t in [i64::MIN, i64::MAX] {
            berlin.from_utc(t);
            berlin.to_utc(t);
        }
        for bad in ["", "Mars/Olympus", "+02", "../Europe/Berlin", "Europe/Berlin "] {
            assert!(Zone::find(bad).is_none(), "{bad}");
        }
    }

    /// Against the library that reads the database, at every change and around it, also in far years.
    #[test]
    fn all_zones_agree_with_their_source() {
        let mut compared = 0;
        for name in SOURCE.available() {
            let (Some(zone), Ok(other)) = (Zone::find(name.as_str()), SOURCE.get(name.as_str())) else { continue };
            let far = |t: i64, cycles| t + cycles * CYCLE;
            let changes = zone.0.changes.iter().map(|c| c.0);
            let times = changes.flat_map(|t| [t - 1, t, t + 1]).chain([parse_timestamp("2399-12-31").unwrap(), REPEATS, -CYCLE]);
            for t in times.flat_map(|t| if t > 0 { [t, far(t, 1 + t % 18)] } else { [t, t] }) {
                let Ok(stamp) = jiff::Timestamp::from_microsecond(t) else { continue };
                let want = t + i64::from(other.to_offset(stamp).seconds()) * MICROS_PER_SECOND;
                // Before 2100 a cycle earlier other rules held.
                if t < REPEATS || t % CYCLE > 0 && within(t) > parse_timestamp("2100-01-01").unwrap() {
                    assert_eq!(zone.from_utc(t), want, "{} {}", name.as_str(), format_timestamp(t));
                    compared += 1;
                }
            }
        }
        assert!(compared > 100_000, "{compared}");
    }
}
