//! Runs: carrying them out, writing them down, and when the next one is due.

use crate::build::{Change, Load, compute, edit_own, fits, is_log_long, store};
use crate::steps::{self, Progress};
use crate::model::{Project, Schedule, Type};
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};

/// The table with a line for every run that was tried.
pub const RUNS: &str = "plattform_laeufe";

pub fn schema() -> Vec<Field> {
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
    pub progress: &'a Progress,
}

/// The reason of runs that only ask databases for new rows.
pub const QUICK: &str = "Neue Zeilen";

/// The reason of a run for a new model, before the commit.
pub const SHIPPED: &str = "Auslieferung ";

/// Between the reason and the table or area of a run that loaded only this one.
const ONLY: &str = ", nur ";

/// The reason of a run, with the table or area if it loads only one.
pub fn reason(why: &str, load: Load) -> String {
    match load {
        Load::Table(t) | Load::Less(t) => format!("{why}{ONLY}{t}"),
        // No table has a capital letter in its name.
        Load::Area(a) => format!("{why}{ONLY}Bereich {a}"),
        Load::Only(names) => format!("{why}{ONLY}{}", names.join(", ")),
        _ => why.into(),
    }
}

/// Whether a run for this reason looks at everything.
pub fn is_whole(reason: &str) -> bool {
    reason != QUICK && !reason.contains(ONLY)
}

/// Whether this run looked at everything.
pub fn whole(l: &Past) -> bool {
    is_whole(&l.reason)
}

/// More lines than this are cut, the oldest first.
const MOST: usize = 10_000;

pub const OK: &str = "in Ordnung";
pub const NOTES: &str = "mit Hinweisen";
pub const FAILED: &str = "Fehler";

impl Run<'_> {
    /// Its line in the log, and the `beginn` in there. Runs that ask for new rows every few seconds
    /// share a line as long as they say the same.
    fn line(&self, result: &str, message: &str, db: &Database) -> Result<(Change, i64), String> {
        let text = |s: &str| Value::Utf8(s.into());
        let same = last(db).filter(|l| self.reason == QUICK && l.reason == QUICK && l.result == result && l.message == message);
        let begin = same.as_ref().map_or(self.begin, |l| l.begin);
        let row = vec![Value::Int64(begin), Value::Int64(now()), text(self.reason), text(self.user), text(result), text(message)];
        let rows = db.table(RUNS).filter(|t| t.schema().fields == schema()).map_or(0, |t| t.rows());
        let mut gone: Vec<usize> = Vec::new();
        if rows > MOST + MOST / 10 {
            // The schedule needs the last whole run, however long ago it was.
            let whole = past(db).position(|l| whole(&l)).map(|back| rows - 1 - back);
            gone.extend((0..rows - MOST).filter(|r| Some(*r) != whole));
        }
        gone.extend(same.map(|_| rows - 1));
        Ok((edit_own(RUNS, schema(), steps::ranges(gone), &[row], db)?, begin))
    }

    /// Write down that the run failed. Returns its line if that fails, too, as on a full disk.
    pub fn failed(&self, message: &str, to: &mut Store) -> Option<Past> {
        // A database that is down for hours is worth one line and no writing every few seconds.
        if self.reason == QUICK && last(to.database()).is_some_and(|l| l.reason == QUICK && l.result == FAILED && l.message == message) {
            return None;
        }
        let write = |db: &Database| {
            let (line, begin) = self.line(FAILED, message, db)?;
            let step = steps::write(begin, &[], self.progress.failed(message, db), db)?;
            Ok::<_, String>([line].into_iter().chain(step).collect())
        };
        let done = write(to.database()).and_then(|changes| store(changes, to));
        done.is_err().then(|| Past {
            begin: self.begin,
            end: now(),
            reason: self.reason.into(),
            user: self.user.into(),
            result: FAILED.into(),
            message: message.into(),
        })
    }

    /// Store what was computed together with a line that says so. `None` if somebody has changed
    /// tables since that the run replaces; then it has to be computed again.
    pub fn finish(&self, mut changes: Vec<Change>, to: &mut Store) -> Result<Option<()>, String> {
        if !fits(&changes, to.database()) {
            return Ok(None);
        }
        // That nothing is new is worth a line only if it did not work before.
        let worked = || last(to.database()).is_none_or(|l| l.reason != QUICK || l.result != FAILED);
        if self.reason == QUICK && changes.iter().all(Change::is_nothing) && worked() {
            return Ok(Some(()));
        }
        let warnings: Vec<_> = changes.iter().flat_map(|c| &c.warnings).cloned().collect();
        let result = if warnings.is_empty() { OK } else { NOTES };
        let (line, begin) = self.line(result, &warnings.join("\n"), to.database())?;
        let steps = steps::write(begin, &changes, None, to.database())?;
        changes.extend([line].into_iter().chain(steps));
        store(changes, to).map(Some)
    }

    /// The whole run, for somebody who has the database alone.
    pub fn alone(&self, p: &Project, to: &mut Store, load: Load, show: &mut dyn FnMut(&[Change])) -> Result<(), String> {
        let done = compute(p, to.database(), load, self.progress).and_then(|changes| {
            show(&changes);
            self.finish(changes, to)
        });
        match done {
            Ok(_) => {
                if is_log_long(to) {
                    // Everything is stored already.
                    let _ = to.checkpoint();
                }
                Ok(())
            }
            Err(e) => {
                // Whoever started it sees the error.
                let _ = self.failed(&e, to);
                Err(e)
            }
        }
    }
}

/// A line of the log.
#[derive(Clone, Debug)]
pub struct Past {
    pub begin: i64,
    pub end: i64,
    pub reason: String,
    pub user: String,
    pub result: String,
    pub message: String,
}

/// All runs, the last one first.
pub fn past(db: &Database) -> impl Iterator<Item = Past> {
    let t = db.table(RUNS).filter(|t| t.schema().fields == schema());
    t.into_iter().flat_map(|t| (0..t.rows()).rev().filter_map(|r| {
        let at = |c: usize| t.columns()[c].get(r);
        match (at(0), at(1), at(2), at(3), at(4), at(5)) {
            (Value::Int64(begin), Value::Int64(end), Value::Utf8(reason), Value::Utf8(user), Value::Utf8(result), Value::Utf8(message)) => {
                Some(Past { begin, end, reason, user, result, message })
            }
            _ => None,
        }
    }))
}

fn last(db: &Database) -> Option<Past> {
    past(db).next()
}

/// The last run that looked at everything.
pub fn last_whole(db: &Database) -> Option<Past> {
    past(db).find(whole)
}

/// What was shipped last, and the run that did it.
pub fn last_shipped(db: &Database) -> Option<(String, Past)> {
    past(db).filter(|l| l.result != FAILED).find_map(|l| Some((l.reason.strip_prefix(SHIPPED)?.to_string(), l)))
}

/// The last run that looked at the sources of this area.
pub fn last_of(db: &Database, area: &str) -> Option<Past> {
    let own = reason("", Load::Area(area));
    past(db).find(|l| whole(l) || l.reason.ends_with(&own))
}

/// When the last run began that worked, a whole one or, with `quick`, also one that asked for new rows.
pub fn last_good(db: &Database, quick: bool) -> i64 {
    past(db).find(|l| (quick && l.reason == QUICK || whole(l)) && l.result != FAILED).map_or(0, |l| if l.reason == QUICK { l.end } else { l.begin })
}

/// The last run that only asked for new rows, unless a whole one came after it.
pub fn last_quick(db: &Database) -> Option<Past> {
    last(db).filter(|l| l.reason == QUICK)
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
            let due = next_due(&Schedule { daily: daily.to_vec(), every, quick: None }, after, &berlin).unwrap();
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
