//! Runs: carrying them out, writing them down, and when the next one is due.

use crate::build::{Change, append_own, compute, fits, store};
use crate::model::{Project, Schedule, Type};
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};

/// The table with a line for every run that was tried.
pub const RUNS: &str = "plattform_laeufe";

fn schema() -> Vec<Field> {
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    let text = |n| Type::TEXT.field(n, false);
    vec![time.field("beginn", false), time.field("ende", false), text("anlass"), text("nutzer"), text("ergebnis"), text("meldung")]
}

/// Microseconds since 1970, in UTC.
pub fn now() -> i64 {
    Timestamp::now().as_microsecond()
}

/// The user of the operating system.
pub fn user() -> String {
    ["USERNAME", "USER"].iter().find_map(|n| std::env::var(n).ok()).unwrap_or("unbekannt".into())
}

/// One run, from its beginning to its line in the log.
pub struct Run<'a> {
    pub begin: i64,
    pub reason: &'a str,
    pub user: &'a str,
}

impl Run<'_> {
    fn line(&self, result: &str, message: &str, db: &Database) -> Result<Change, String> {
        let text = |s: &str| Value::Utf8(s.into());
        let row = vec![Value::Int64(self.begin), Value::Int64(now()), text(self.reason), text(self.user), text(result), text(message)];
        append_own(RUNS, schema(), row, db)
    }

    /// Write down that the run failed. That it could not be written down is worth no second error.
    pub fn failed(&self, message: &str, to: &mut Store) {
        if let Ok(line) = self.line("Fehler", message, to.database()) {
            let _ = store(vec![line], to);
        }
    }

    /// Store what was computed together with a line that says so. `None` if somebody has changed
    /// tables since that the run replaces; then it has to be computed again.
    pub fn finish(&self, mut changes: Vec<Change>, to: &mut Store) -> Result<Option<()>, String> {
        if !fits(&changes, to.database()) {
            return Ok(None);
        }
        let warnings: Vec<_> = changes.iter().flat_map(|c| &c.warnings).cloned().collect();
        let result = if warnings.is_empty() { "in Ordnung" } else { "mit Hinweisen" };
        changes.push(self.line(result, &warnings.join("\n"), to.database())?);
        store(changes, to).map(Some)
    }

    /// The whole run, for somebody who has the database alone.
    pub fn alone(&self, p: &Project, to: &mut Store, anew: bool, show: &mut dyn FnMut(&[Change])) -> Result<(), String> {
        let done = compute(p, to.database(), anew).and_then(|changes| {
            show(&changes);
            self.finish(changes, to)
        });
        match done {
            Ok(_) => Ok(()),
            Err(e) => {
                self.failed(&e, to);
                Err(e)
            }
        }
    }
}

/// Beginning, result and message of the last run.
pub fn last(db: &Database) -> Option<(i64, String, String)> {
    let t = db.table(RUNS).filter(|t| t.schema().fields == schema() && t.rows() > 0)?;
    let at = |c: usize| t.columns()[c].get(t.rows() - 1);
    match (at(0), at(4), at(5)) {
        (Value::Int64(begin), Value::Utf8(result), Value::Utf8(message)) => Some((begin, result, message)),
        _ => None,
    }
}

/// A point in time as the clock on the wall shows it.
pub fn show_time(micros: i64) -> String {
    let time = Timestamp::from_microsecond(micros).map(|t| t.to_zoned_datetime(TimeZone::system()));
    time.map_or(String::new(), |t| t.strftime("%d.%m.%Y %H:%M").to_string())
}

/// The first point in time after `after` at which a run is due, in microseconds.
pub fn next_due(s: &Schedule, after: i64, zone: &TimeZone) -> Option<i64> {
    let after = Timestamp::from_microsecond(after).ok()?.to_zoned_datetime(zone.clone());
    let every = s.every.and_then(|m| after.checked_add(i64::from(m).minutes()).ok());
    let daily = s.daily.iter().flat_map(|(hour, minute)| {
        // A time that the change to summer time skips comes an hour later.
        let at = |days: i64| after.date().checked_add(days.days()).ok()?.at(*hour, *minute, 0, 0).to_zoned_datetime(zone.clone()).ok();
        [0, 1, 2].into_iter().filter_map(at).find(|t| *t > after)
    });
    daily.chain(every).map(|t| t.timestamp().as_microsecond()).min()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_follow_the_wall_clock() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let next = |daily: &[(i8, i8)], every, after: &str| {
            let after = format!("{after}[Europe/Berlin]").parse::<jiff::ZonedDateTime>().unwrap().timestamp().as_microsecond();
            let due = next_due(&Schedule { daily: daily.to_vec(), every }, after, &berlin).unwrap();
            Timestamp::from_microsecond(due).unwrap().to_zoned_datetime(berlin.clone()).strftime("%Y-%m-%d %H:%M").to_string()
        };
        let two = [(18, 0), (6, 30)];
        assert_eq!(next(&two, None, "2027-01-05T06:29:59"), "2027-01-05 06:30");
        assert_eq!(next(&two, None, "2027-01-05T06:30:00"), "2027-01-05 18:00");
        assert_eq!(next(&two, None, "2027-01-05T18:00:00"), "2027-01-06 06:30");
        assert_eq!(next(&two, Some(15), "2027-01-05T06:20:00"), "2027-01-05 06:30");
        assert_eq!(next(&[], Some(15), "2027-01-05T06:20:00"), "2027-01-05 06:35");
        // The clock is put forward from 2 to 3, and the day has 23 hours.
        assert_eq!(next(&[(2, 30)], None, "2027-03-28T01:00:00"), "2027-03-28 03:30");
        assert_eq!(next(&[(6, 0)], None, "2027-03-27T07:00:00"), "2027-03-28 06:00");
    }
}
