//! What runs did to each table: how many rows came from where, how long it took, and what went
//! wrong. A table keeps it for finished runs, `Progress` for the one that is under way.

use crate::build::{Change, ERRORS, edit_own};
use crate::model::{Kind, Project, Table, Type};
use crate::runs::{FAILED, NOTES, OK, now};
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The table with a line for each table that a run has changed, or on which it failed.
pub const STEPS: &str = "plattform_schritte";

/// More lines than this are cut, the oldest first.
const MOST: usize = 20_000;

/// How a table was computed, beside what came out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    /// In microseconds since 1970, or 0 for tables of the platform itself.
    pub begin: i64,
    pub millis: i64,
    /// The file or database that it is loaded from. Empty for computed tables.
    pub from: String,
    /// Rows that came from there, with those that were set aside. `None` for computed tables.
    pub read: Option<i64>,
    pub aside: i64,
}

/// What a run did to one table.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// The `beginn` of the run.
    pub run: i64,
    pub table: String,
    pub work: Work,
    pub new: i64,
    pub changed: i64,
    pub removed: i64,
    /// Rows in the table afterwards.
    pub rows: i64,
    pub result: String,
    pub message: String,
}

/// Where a table is loaded from, as people know it.
pub fn origin(t: &Table) -> String {
    match &t.origin {
        Some(o) if let Some(t) = &o.topic => format!("Quelle '{}', {}", o.source, o.title(t)),
        Some(o) if !t.file.is_empty() => format!("Quelle '{}', {}", o.source, t.file),
        Some(o) if let Some(t) = &o.log => format!("Quelle '{}', Änderungen von {t}", o.source),
        Some(o) => format!("Quelle '{}'", o.source),
        None => t.file.clone(),
    }
}

impl Step {
    /// `None` for the tables of the platform itself.
    fn of(c: &Change) -> Option<Step> {
        let [new, changed, removed] = c.counts();
        let message = [&c.note].into_iter().chain(&c.warnings).cloned().collect::<Vec<_>>().join("\n");
        let result = if c.warnings.is_empty() { OK } else { NOTES };
        (c.work.begin != 0).then(|| Step {
            run: 0, table: c.table.clone(), work: c.work.clone(), new, changed, removed, rows: c.after as i64, result: result.into(), message,
        })
    }

    fn row(&self) -> Vec<Value> {
        let (text, number) = (|s: &str| Value::Utf8(s.into()), Value::Int64);
        let w = &self.work;
        vec![number(self.run), text(&self.table), text(&w.from), number(w.begin), number(w.millis), w.read.map_or(Value::Null, number),
            number(self.new), number(self.changed), number(self.removed), number(w.aside), number(self.rows), text(&self.result), text(&self.message)]
    }

    fn read(row: Vec<Value>) -> Option<Step> {
        let text = |i: usize| if let Value::Utf8(s) = &row[i] { Some(s.clone()) } else { None };
        let number = |i: usize| if let Value::Int64(n) = row[i] { Some(n) } else { None };
        let work = Work { from: text(2)?, begin: number(3)?, millis: number(4)?, read: number(5), aside: number(9)? };
        Some(Step {
            run: number(0)?, table: text(1)?, work, new: number(6)?, changed: number(7)?, removed: number(8)?, rows: number(10)?,
            result: text(11)?, message: text(12)?,
        })
    }

    pub fn end(&self) -> i64 {
        self.work.begin + self.work.millis * 1000
    }

    /// The numbers as a sentence.
    pub fn counts(&self) -> String {
        let all = [(self.work.read, "gelesen"), (Some(self.new), "neu"), (some(self.changed), "geändert"), (some(self.removed), "entfernt"), (some(self.work.aside), "aussortiert")];
        all.iter().filter_map(|(n, what)| n.map(|n| format!("{n} {what}"))).collect::<Vec<_>>().join(", ")
    }
}

fn some(n: i64) -> Option<i64> {
    (n > 0).then_some(n)
}

fn schema() -> Vec<Field> {
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    let (text, number) = (|n| Type::TEXT.field(n, false), |n| Type::INTEGER.field(n, false));
    vec![time.field("lauf", false), text("tabelle"), text("quelle"), time.field("beginn", false), number("dauer_ms"), Type::INTEGER.field("gelesen", true),
        number("neu"), number("geaendert"), number("entfernt"), number("aussortiert"), number("zeilen"), text("ergebnis"), text("meldung")]
}

/// All steps that are kept, the oldest first.
pub fn steps(db: &Database) -> Vec<Step> {
    let Some(t) = db.table(STEPS).filter(|t| t.schema().fields == schema()) else { return Vec::new() };
    (0..t.rows()).filter_map(|r| Step::read(t.columns().iter().map(|c| c.get(r)).collect())).collect()
}

/// The change that writes down what the run that began at `run` did. Runs that share a line in the
/// log share these as well.
pub fn write(run: i64, changes: &[Change], failed: Option<Step>, db: &Database) -> Result<Option<Change>, String> {
    let worth = |c: &&Change| !c.is_nothing() || !c.warnings.is_empty();
    let mut new: Vec<Step> = changes.iter().filter(worth).filter_map(Step::of).chain(failed).map(|s| Step { run, ..s }).collect();
    if new.is_empty() {
        return Ok(None);
    }
    let old = steps(db);
    let mut gone = BTreeSet::new();
    for (i, before) in old.iter().enumerate().rev().take_while(|(_, s)| s.run == run) {
        let Some(s) = new.iter_mut().find(|s| s.table == before.table) else { continue };
        s.work.millis += before.work.millis;
        s.work.aside += before.work.aside;
        s.work.read = s.work.read.map(|n| n + before.work.read.unwrap_or(0));
        (s.new, s.changed, s.removed) = (s.new + before.new, s.changed + before.changed, s.removed + before.removed);
        gone.insert(i);
    }
    if old.len() > MOST + MOST / 10 {
        // What tells how fresh a table is stays, however long ago it was.
        let mut stays = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for (i, s) in old.iter().enumerate().rev() {
            if s.result != FAILED && seen.insert(&s.table) {
                stays.insert(i);
            }
        }
        gone.extend((0..old.len() - MOST).filter(|i| !stays.contains(i)));
    }
    edit_own(STEPS, schema(), ranges(gone), &new.iter().map(Step::row).collect::<Vec<_>>(), db).map(Some)
}

/// Neighbours as one range.
pub fn ranges(rows: impl IntoIterator<Item = usize>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in rows {
        match out.last_mut() {
            Some(last) if last.end == r => last.end += 1,
            _ => out.push(r..r + 1),
        }
    }
    out
}

/// How far a run is.
#[derive(Clone, Debug, Default)]
pub struct Now {
    /// Tables that it looks at.
    pub tables: usize,
    pub done: Vec<Step>,
    /// The table that is being computed, and since when. `None` before the first and while storing.
    pub table: Option<(String, Work)>,
}

/// Others can look at it while the run goes on.
#[derive(Default)]
pub struct Progress(Mutex<Now>);

impl Progress {
    fn lock(&self) -> MutexGuard<'_, Now> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn now(&self) -> Now {
        self.lock().clone()
    }

    /// It may be computed again if somebody has changed a table meanwhile.
    pub fn begin(&self, tables: usize) {
        *self.lock() = Now { tables, ..Now::default() };
    }

    pub fn start(&self, table: &str, from: String) {
        self.lock().table = Some((table.into(), Work { begin: now(), from, ..Work::default() }));
    }

    /// The table that was started is computed.
    pub fn done(&self, c: &mut Change) {
        let mut all = self.lock();
        if let Some((_, w)) = all.table.take() {
            c.work = Work { begin: w.begin, millis: (now() - w.begin) / 1000, from: w.from, ..c.work.clone() };
        }
        all.done.extend(Step::of(c));
    }

    /// The step in which the run failed, if it was one.
    pub fn failed(&self, message: &str, db: &Database) -> Option<Step> {
        let (table, w) = self.lock().table.take()?;
        let rows = db.table(&table).map_or(0, |t| t.rows() as i64);
        let work = Work { millis: (now() - w.begin) / 1000, ..w };
        Some(Step { run: 0, table, work, new: 0, changed: 0, removed: 0, rows, result: FAILED.into(), message: message.into() })
    }
}

/// How fresh a table is.
pub struct Fresh {
    pub table: String,
    pub raw: bool,
    pub from: String,
    pub rows: usize,
    /// The last step that changed it.
    pub changed: Option<Step>,
    /// If the run after that failed here.
    pub failed: Option<Step>,
    /// The column in `neu_ab` and how far it reaches.
    pub reached: Option<(String, String)>,
    /// It has not changed for longer than this, which is too long.
    pub too_old: Option<String>,
    /// Rows that are set aside now.
    pub aside: usize,
}

/// How fresh the tables of the model are, first those that are loaded.
pub fn fresh(p: &Project, db: &Database) -> Result<Vec<Fresh>, String> {
    let mut last: BTreeMap<String, (Option<Step>, Option<Step>)> = BTreeMap::new();
    for s in steps(db) {
        let of = last.entry(s.table.clone()).or_default();
        if s.result == FAILED {
            of.1 = Some(s);
        } else {
            *of = (Some(s), None);
        }
    }
    // Whoever loads everything without an error has got over the failure, even if nothing was new.
    let worked = [false, true].map(|quick| crate::runs::last_good(db, quick));
    let mut out = Vec::new();
    for (name, t) in &p.tables {
        let stored = db.table(name);
        let (changed, failed) = last.remove(name).unwrap_or_default();
        let since = t.origin.as_ref().and_then(|o| o.since.as_ref());
        let reached = match since.zip(stored).and_then(|(s, t)| t.schema().index_of(&s.field).map(|i| (s, t, i))) {
            Some((s, t, i)) => {
                t.load_columns(&[i]).map_err(|e| e.to_string())?;
                t.columns()[i].stats().max.clone().map(|v| (s.field.clone(), t.schema().fields[i].show(&v)))
            }
            None => None,
        };
        out.push(Fresh {
            table: name.clone(),
            raw: t.kind == Kind::Raw,
            from: origin(t),
            rows: stored.map_or(0, |t| t.rows()),
            too_old: t.max_age.as_ref().filter(|m| changed.as_ref().is_some_and(|s| m.is_over(s, now()))).map(|m| m.text.clone()),
            changed,
            failed: failed.filter(|f| f.end() > worked[usize::from(t.origin.as_ref().is_some_and(|o| o.is_quick()))]),
            reached,
            aside: 0,
        });
    }
    if let Some((t, i)) = db.table(ERRORS).and_then(|t| Some((t, t.schema().index_of("tabelle")?))) {
        for r in 0..t.rows() {
            let of = t.columns()[i].get(r);
            if let Some(f) = out.iter_mut().find(|f| matches!(&of, Value::Utf8(n) if *n == f.table)) {
                f.aside += 1;
            }
        }
    }
    out.sort_by_key(|f| !f.raw);
    Ok(out)
}

/// The headings of `set_aside`.
pub const ASIDE: [&str; 5] = ["Lieferung", "Zeile", "Spalte", "Wert", "Grund"];

/// The rows of a table that are set aside: the first `most` of them, and how many there are.
pub fn set_aside(table: &str, most: usize, db: &Database) -> (Vec<[String; 5]>, usize) {
    let Some(t) = db.table(ERRORS).filter(|t| t.columns().len() == ASIDE.len() + 1) else { return (Vec::new(), 0) };
    let show = |v: Value| if let Value::Utf8(s) = v { s } else { v.to_string() };
    let own: Vec<usize> = (0..t.rows()).filter(|r| matches!(t.columns()[0].get(*r), Value::Utf8(n) if n == table)).collect();
    let row = |r: &usize| std::array::from_fn(|c| show(t.columns()[c + 1].get(*r)));
    (own.iter().take(most).map(row).collect(), own.len())
}

/// How long something took.
pub fn show_millis(ms: i64) -> String {
    match ms {
        ..1000 => format!("{ms} ms"),
        1000..60_000 => format!("{},{} s", ms / 1000, ms % 1000 / 100),
        _ => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_of_steps_does_not_grow_without_end() {
        let step = |run: i64, table: &str| Step {
            run, table: table.into(), work: Work { begin: run, ..Work::default() }, new: 1, changed: 0, removed: 0, rows: 1, result: OK.into(), message: String::new(),
        };
        let rows: Vec<_> = (0..MOST as i64 + 3000).map(|i| step(i, if i == 5 { "selten" } else { "oft" }).row()).collect();
        let mut db = Database::default();
        db.insert(STEPS, jssdb_storage::Table::from_rows(schema(), &rows).unwrap());
        let last = MOST as i64 + 2999;
        // One more for the last run, which shares its line.
        write(last, &[], Some(step(0, "oft")), &db).unwrap().unwrap().put(&mut db).unwrap();
        let left = steps(&db);
        assert_eq!(left.len(), MOST + 1);
        assert_eq!((left[0].table.as_str(), left[1].run, left.last().unwrap().run, left.last().unwrap().new), ("selten", 3000, last, 2));
    }

    #[test]
    fn durations_are_short() {
        assert_eq!([7, 1250, 185_000].map(show_millis), ["7 ms", "1,2 s", "3 min 5 s"]);
    }
}
