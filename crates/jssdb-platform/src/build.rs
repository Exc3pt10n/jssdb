//! Turns deliveries into the tables of the model. Everything is computed first and stored last, in
//! one step. A table takes in only new deliveries as long as nothing else has changed that it depends on.

pub use self::gather::Gather;
use self::depot::{Delivered, Depot, Memory, deliver, listed};
use self::stream::{AllPositions, POSITIONS, load_stream, position_rows, read_positions};
use crate::carry;
use crate::disk::not_stored;
use crate::review;
use crate::check::{broken_sql, columns, guides};
use crate::csv;
use crate::database::{query, rows_for, rows_within};
use crate::follow::{self, Delta, Part, part};
use crate::report::add;
use crate::source::{self, Found};
use crate::steps::{self, Progress, STEPS, Work, origin};
use crate::connect::{HASHES, Links, Sent, rows};
use crate::model::{Journal, Kind, Origin, Planning, Project, Since, Table, Topic, Type, Update};
use jssdb_persist::Store;
use jssdb_storage::{Column, Database, Room, Table as Stored, Zones};
use jssdb_types::{Cancel, DataType, Field, Meaning, Schema, Value};
use std::collections::hash_map::Entry;
use std::io::{ErrorKind, Read};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

mod buckets;
mod depot;
mod gather;
mod log;
mod repeated;
pub use repeated::adds_up;
pub mod stream;
pub mod testdata;

/// Columns that `Rohdaten` have besides those of the file.
pub const DELIVERY: &str = "ladung";
pub const CHECKSUM: &str = "pruefsumme";

/// The table that says from what every other one was computed.
pub const STATE: &str = "plattform_stand";

/// The table with the rows of deliveries that were set aside.
pub const ERRORS: &str = "plattform_fehler";

/// Part of every definition. Raise it when the same model leads to other content than before.
const RULES: u32 = 1;

/// Whether a table becomes the same from several deliveries of a stream at once as from one after the other.
fn any_number_at_once(raw: &Table, t: &Table, sql: &str, db: &Database) -> bool {
    let Some(columns) = crate::database::row_by_row(sql, db) else { return false };
    let numbered = |from: &String| raw.fields.iter().any(|f| f.name == *from && f.message == Some(crate::stream::About::Number));
    t.order.as_ref().is_none_or(|(o, _)| columns.iter().any(|(name, from)| name == o && from.as_ref().is_some_and(numbered)))
}

/// So many rows of a stream are computed at once.
const AT_ONCE: usize = 1 << 20;

/// The numbers of the deliveries of larger tables are not kept in memory, even if it is asked for new rows every few seconds.
const KEPT: usize = 1 << 24;

/// A larger log is folded into table files after a run.
pub const MAX_LOG: u64 = 64 << 20;

/// The columns of a table. `None` if it uses an unknown `Merkmal`.
pub fn table_schema(p: &Project, t: &Table) -> Option<Vec<Field>> {
    if t.kind == Kind::Raw {
        let own = [Type::INTEGER.field(DELIVERY, false), Type::TEXT.field(CHECKSUM, false)];
        return Some(own.into_iter().chain(t.fields.iter().map(|f| f.ty.field(&f.name, true))).collect());
    }
    let mut fields = Vec::new();
    for (names, nullable) in [(&t.key, t.kind == Kind::Movements), (&t.attributes, true)] {
        for (n, _) in names {
            fields.push(p.traits.get(n)?.ty.field(n, nullable));
        }
    }
    fields.extend(t.fields.iter().map(|f| f.ty.field(&f.name, true)));
    Some(fields)
}

/// The columns of the table with what was entered. `None` if the model is not valid.
pub fn journal_schema(p: &Project, plan: &Planning) -> Option<Vec<Field>> {
    let mut fields = vec![Type::TEXT.field(Journal::VERSION, false)];
    for (n, _) in &plan.traits {
        fields.push(p.traits.get(n)?.ty.field(n, true));
    }
    let measure = p.view_measures(&plan.view.0).into_iter().find(|f| f.name == plan.measure.0)?.ty;
    fields.push(measure.field(Journal::DIFFERENCE, false));
    fields.push(Type::TEXT.field(Journal::USER, false));
    let time = Type { ty: DataType::Int64, meaning: jssdb_types::Meaning::Timestamp };
    fields.push(time.field(Journal::TIME, false));
    Some(fields)
}

/// What a run does to one table.
#[derive(Debug)]
pub struct Change {
    pub table: String,
    /// Rows before, or `None` if the table is new.
    pub before: Option<usize>,
    pub after: usize,
    pub note: String,
    /// What somebody should look at, although the run goes on.
    pub warnings: Vec<String>,
    pub work: Work,
    what: What,
}

#[derive(Debug)]
enum What {
    Nothing,
    /// New content as a whole.
    All(Stored),
    /// Rows to take out and rows to add at the end.
    Part(Vec<Range<usize>>, Stored),
}

impl Change {
    pub fn is_nothing(&self) -> bool {
        matches!(self.what, What::Nothing)
    }

    /// Rows that are new, changed and gone. What takes the place of another row changes it.
    pub fn counts(&self) -> [i64; 3] {
        match &self.what {
            What::Nothing => [0; 3],
            What::All(t) => [t.rows() as i64, 0, self.before.unwrap_or(0) as i64],
            What::Part(removed, added) => {
                let (gone, added) = (removed.iter().map(Range::len).sum::<usize>() as i64, added.rows() as i64);
                [added - gone.min(added), gone.min(added), gone - gone.min(added)]
            }
        }
    }

    /// Carry it out in `db` alone.
    pub fn put(&self, db: &mut Database) -> Result<(), String> {
        self.what.apply(&self.table, db)
    }
}

/// What a run looks at.
#[derive(Clone, Copy, PartialEq)]
pub enum Load<'a> {
    /// All sources.
    All,
    /// All sources, and every table is computed from all deliveries, as if it were empty.
    Anew,
    /// All sources, and this table is computed as if it were empty. Others follow it.
    Table(&'a str),
    /// The same, and rows that the source no longer has may go. Only for tables with `neu_ab` from a database.
    Less(&'a str),
    /// Only sources that can be asked for new rows. The model must be the one of the last run;
    /// whatever does not fit to it is loaded as usual.
    Quick,
    /// The sources of one area, and every table that follows from them, whatever area it is in.
    Area(&'a str),
    /// The sources of these tables, and every table that follows from them.
    Only(&'a [String]),
}

impl What {
    fn held(&self, room: Room) -> usize {
        match self {
            What::Nothing => 0,
            What::All(t) | What::Part(_, t) => held(t, room),
        }
    }

    fn apply(&self, name: &str, db: &mut Database) -> Result<(), String> {
        match self {
            What::Nothing => Ok(()),
            What::All(t) => {
                db.insert(name, t.clone());
                Ok(())
            }
            What::Part(removed, added) => db.replace_rows(name, removed, added).map_err(storage),
        }
    }
}

/// From what a table was computed.
#[derive(Clone, Debug, PartialEq)]
struct Basis {
    /// Hash of all that the model says about it.
    definition: String,
    /// Changes with the content, except when `Rohdaten` only got another delivery.
    version: i64,
    /// The last delivery it contains.
    delivery: i64,
    /// Tables it was computed from, with their versions.
    reads: String,
    /// If this differs, somebody else has changed the table.
    rows: i64,
}

type Bases = BTreeMap<String, Basis>;

/// The change that gives a table this content, where it had `before` rows.
pub fn replaced(name: &str, table: Stored, before: Option<usize>) -> Change {
    Change { table: name.into(), before, after: table.rows(), note: String::new(), warnings: Vec::new(), work: Work::default(), what: What::All(table) }
}

/// The number of the last delivery that has rows. The next one gets the number after it, and what was computed from these
/// `Rohdaten` must not count it as known.
fn last_delivery(t: &Stored) -> Result<i64, String> {
    Ok(deliveries(t)?.iter().map(|d| d.1).max().unwrap_or(0))
}

/// Write down in `db` that the content of some `Rohdaten` was changed there, so that everything that follows from them is
/// computed anew.
pub fn changed_raw(names: &[String], db: &mut Database) -> Result<(), String> {
    let mut bases = read_bases(db);
    for n in names {
        let Some(t) = db.table(n) else { continue };
        let (rows, last) = (t.rows() as i64, last_delivery(t)?);
        if let Some(b) = bases.get_mut(n) {
            (b.version, b.rows, b.delivery) = (b.version + 1, rows, last);
        }
    }
    own_table(STATE, state_schema(), &base_rows(&bases), db, "")?.put(db)
}

/// Load the tables of the platform itself. Reading them cannot fail from then on. They are small, and
/// asking again costs nothing.
pub fn load_own(db: &Database) -> Result<(), String> {
    let own = [STATE, ERRORS, testdata::TESTS, POSITIONS, crate::runs::RUNS, STEPS, crate::locks::LOCKS, crate::review::COMMENTS, crate::review::STEPS];
    own.iter().filter_map(|n| db.table(n)).try_for_each(|t| t.load().map_err(storage))
}

fn state_schema() -> Vec<Field> {
    let (text, number) = (|n| Type::TEXT.field(n, false), |n| Type::INTEGER.field(n, false));
    vec![text("tabelle"), text("definition"), number("version"), number("lieferung"), text("gelesen"), number("zeilen")]
}

fn read_bases(db: &Database) -> Bases {
    let Some(t) = db.table(STATE).filter(|t| t.schema().fields == state_schema()) else { return Bases::new() };
    let row = |r: usize| {
        let mut v = t.columns().iter().map(|c| c.get(r));
        let (Value::Utf8(name), Value::Utf8(definition)) = (v.next()?, v.next()?) else { return None };
        let (Value::Int64(version), Value::Int64(delivery)) = (v.next()?, v.next()?) else { return None };
        let (Value::Utf8(reads), Value::Int64(rows)) = (v.next()?, v.next()?) else { return None };
        Some((name, Basis { definition, version, delivery, reads, rows }))
    };
    (0..t.rows()).filter_map(row).collect()
}

fn base_rows(bases: &Bases) -> Vec<Vec<Value>> {
    let text = |s: &str| Value::Utf8(s.into());
    let row = |(n, b): (&String, &Basis)| {
        vec![text(n), text(&b.definition), Value::Int64(b.version), Value::Int64(b.delivery), text(&b.reads), Value::Int64(b.rows)]
    };
    bases.iter().map(row).collect()
}

fn definition(t: &Table, schema: &[Field]) -> String {
    let columns: Vec<_> = t.fields.iter().map(|f| (&f.heading, f.update)).collect();
    let rules: Vec<_> = t.rules.iter().map(|r| (&r.name, &r.condition, r.warn)).collect();
    let mut text = format!("{RULES} {:?} ({:?}, {}, {:?}) {schema:?} {columns:?} {rules:?} {}", t.kind, t.format, t.part.print(), t.sort_out, t.sql.1);
    if let Some(o) = &t.origin {
        // How far to go back changes nothing in what is there.
        text += &format!(" {:?}", (&o.source, &o.sql.1, o.since.as_ref().map(|s| &s.field)));
        if let Some(log) = &o.log {
            text += &format!(" log {log:?} {:?}", t.fields.iter().map(|f| &f.message).collect::<Vec<_>>());
        }
        if let Some(r) = &o.request {
            text += &format!(" {r:?}");
        }
        if let Some(topic) = &o.topic {
            text += &format!(" {:?} {:?}", topic, t.fields.iter().map(|f| &f.message).collect::<Vec<_>>());
        }
    }
    if t.turn.is_some() || t.fields.iter().any(|f| f.from_name) {
        text += &format!(" {:?}", (&t.turn, t.fields.iter().map(|f| f.from_name).collect::<Vec<_>>()));
    }
    if t.whole {
        text += " whole";
    }
    if t.sums == crate::model::SumLines::LeaveOut {
        text += " without sums";
    }
    if t.trims {
        text += " trimmed";
    }
    if t.order.is_some() || t.deleted.is_some() {
        text += &format!(" {:?}", [&t.order, &t.deleted].map(|c| c.as_ref().map(|c| &c.0)));
    }
    if t.fields.iter().any(|f| f.from_name) {
        // With another pattern the `*` stands for something else.
        text += &t.file;
    }
    if t.fields.iter().any(|f| f.star > 0) {
        text += &format!(" {:?}", t.fields.iter().map(|f| f.star).collect::<Vec<_>>());
    }
    checksum(text.as_bytes())
}

/// FNV-1a with 128 bits. Recognizes content that was delivered before; it is no protection
/// against someone who makes up a file with the same sum.
fn hash(bytes: &[u8]) -> u128 {
    hash_on(FIRST, bytes)
}

/// The sum of nothing, to go on from with `hash_on`.
pub const FIRST: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;

/// Go on with more bytes.
pub fn hash_on(hash: u128, bytes: &[u8]) -> u128 {
    let mix = |h: u128, b: &u8| (h ^ u128::from(*b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    bytes.iter().fold(hash, mix)
}

pub fn checksum(bytes: &[u8]) -> String {
    format!("{:032x}", hash(bytes))
}

/// About how much of a new table is in memory, where a loader may have used `room`.
fn held(t: &Stored, room: Room) -> usize {
    let all = t.columns().iter().map(Column::heap_bytes).sum::<usize>();
    if t.columns().iter().all(Column::is_loaded) { all } else { all.min(room.bytes) }
}

/// Some rows of a table. A small part of a large one is read by itself: a delivery must not take longer or need more
/// memory because of all those before it. Otherwise columns that are not loaded stay so.
fn only(t: &Stored, rows: Range<usize>, room: Room) -> jssdb_types::Result<Stored> {
    if t.columns().iter().all(Column::is_loaded) {
        return t.select(&[rows]);
    }
    if rows.len() <= t.rows() / 2 && let Some(part) = read_part(t, rows.clone(), room.bytes / 4)? {
        return Ok(part);
    }
    let others = [0..rows.start, rows.end..t.rows()];
    let mut t = t.clone();
    t.remove(&others.into_iter().filter(|r| !r.is_empty()).collect::<Vec<_>>())?;
    Ok(t)
}

/// These rows in memory, unless they take more than `most` bytes.
fn read_part(t: &Stored, rows: Range<usize>, most: usize) -> jssdb_types::Result<Option<Stored>> {
    let all: Vec<usize> = (0..t.columns().len()).collect();
    let mut part = Stored::from_rows(t.schema().fields.clone(), &[])?;
    for r in pieces(rows.len()) {
        let piece = rows.start + r.start..rows.start + r.end;
        part.append(&Stored::new(t.schema().clone(), t.read_rows(&all, &[piece])?)?)?;
        if part.columns().iter().map(Column::heap_bytes).sum::<usize>() > most {
            return Ok(None);
        }
    }
    Ok(Some(part))
}

/// All rows, some thousands at a time.
fn pieces(rows: usize) -> impl Iterator<Item = Range<usize>> {
    (0..rows).step_by(1 << 16).map(move |r| r..rows.min(r + (1 << 16)))
}

type Deliveries = Vec<(Range<usize>, i64, String)>;

/// Rows, delivery number and checksum of each delivery.
fn deliveries(t: &Stored) -> Result<Deliveries, String> {
    let (Some(numbers), Some(sums)) = (t.schema().index_of(DELIVERY), t.schema().index_of(CHECKSUM)) else { return Ok(Vec::new()) };
    let mut out: Vec<(Range<usize>, i64)> = Vec::new();
    for rows in pieces(t.rows()) {
        // Most pieces of a large one are from one delivery, and the file says so without them being read.
        if let (Some(n), Some((last, m))) = (only_number(&t.columns()[numbers], &rows), out.last_mut()) && n == *m {
            last.end = rows.end;
            continue;
        }
        let column = t.read_rows(&[numbers], std::slice::from_ref(&rows)).map_err(storage)?.remove(0);
        let Some(values) = column.data().integers(0..rows.len()) else { return Ok(Vec::new()) };
        for (row, n) in rows.zip(values.iter()) {
            match out.last_mut() {
                Some((rows, last)) if last == n => rows.end = row + 1,
                _ => out.push((row..row + 1, *n)),
            }
        }
    }
    // All rows of a delivery have the same checksum. Reading it for each would take most of the time with many small ones.
    let firsts: Vec<_> = out.iter().map(|(rows, _)| rows.start..rows.start + 1).collect();
    let named = t.read_rows(&[sums], &firsts).map_err(storage)?.remove(0);
    Ok(out.into_iter().enumerate().map(|(i, (rows, n))| (rows, n, named.get(i).to_string())).collect())
}

/// The number that all these rows of a stored column have, if its zones tell.
fn only_number(c: &Column, rows: &Range<usize>) -> Option<i64> {
    let mut one = None;
    for (zones, which) in c.stored_zones(rows.clone()).ok()? {
        let Zones::Int64(zones) = zones else { return None };
        for z in zones.get(which)? {
            let (least, most) = (*z)?;
            if least != most || one.is_some_and(|n| n != least) {
                return None;
            }
            one = Some(least);
        }
    }
    one.filter(|_| !c.may_have_nulls())
}

fn storage(e: jssdb_types::Error) -> String {
    e.to_string()
}

fn error_schema() -> Vec<Field> {
    let (text, number) = (|n| Type::TEXT.field(n, false), |n| Type::INTEGER.field(n, false));
    vec![text("tabelle"), number("lieferung"), number("zeile"), text("spalte"), text("wert"), text("grund")]
}

/// By table and delivery.
type Errors = BTreeMap<(String, i64), Vec<Vec<Value>>>;

fn read_errors(db: &Database) -> Errors {
    let mut out = Errors::new();
    let Some(t) = db.table(ERRORS).filter(|t| t.schema().fields == error_schema()) else { return out };
    for r in 0..t.rows() {
        let row: Vec<Value> = t.columns().iter().map(|c| c.get(r)).collect();
        if let (Value::Utf8(name), Value::Int64(delivery)) = (&row[0], &row[1]) {
            out.entry((name.clone(), *delivery)).or_default().push(row);
        }
    }
    out
}

/// The change that gives a table of the platform itself new content.
fn own_table(name: &str, fields: Vec<Field>, rows: &[Vec<Value>], db: &Database, note: &str) -> Result<Change, String> {
    let table = Stored::from_rows(fields, rows).map_err(storage)?;
    let before = db.table(name).filter(|t| t.schema() == table.schema()).map(Stored::rows);
    let what = match before {
        None => What::All(table),
        Some(0) => What::Part(Vec::new(), table),
        Some(n) => What::Part(vec![Range { start: 0, end: n }], table),
    };
    Ok(Change { table: name.into(), before, after: rows.len(), note: note.into(), warnings: Vec::new(), work: Work::default(), what })
}

/// The change that adds a row to a table of the platform itself.
pub fn append_own(name: &str, fields: Vec<Field>, row: Vec<Value>, db: &Database) -> Result<Change, String> {
    edit_own(name, fields, Vec::new(), &[row], db)
}

/// The change that takes rows out of a table of the platform itself and adds others. If it has
/// other columns or does not exist, it begins anew.
pub fn edit_own(name: &str, fields: Vec<Field>, removed: Vec<Range<usize>>, rows: &[Vec<Value>], db: &Database) -> Result<Change, String> {
    let table = Stored::from_rows(fields, rows).map_err(storage)?;
    let before = db.table(name).filter(|t| t.schema() == table.schema()).map(Stored::rows);
    let gone: usize = removed.iter().map(Range::len).sum();
    let after = before.map_or(0, |n| n - gone) + table.rows();
    let what = if before.is_some() { What::Part(removed, table) } else { What::All(table) };
    Ok(Change { table: name.into(), before, after, note: String::new(), warnings: Vec::new(), work: Work::default(), what })
}

/// Whether the changed tables still have as many rows as when the changes were computed. Only
/// runs change most of them, one after the other, but people enter plans at any time.
pub fn fits(changes: &[Change], db: &Database) -> bool {
    let same = |c: &Change| matches!(c.what, What::Nothing) || db.table(&c.table).map_or(0, Stored::rows) == c.before.unwrap_or(0);
    changes.iter().all(same)
}

/// Add a delivery to the `Rohdaten`, if it is new, and follow changes of the model.
#[allow(clippy::too_many_arguments)]
fn load_raw(
    p: &Project, name: &str, t: &Table, old: Option<&Stored>, bases: &mut Bases, errors: &mut Errors, links: &mut Links,
    positions: &mut AllPositions, tests: &std::collections::BTreeSet<String>, room: Room,
) -> Result<Change, String> {
    let mut notes = Notes::default();
    let mut c = match &t.origin {
        Some(o) if let Some(topic) = &o.topic => load_stream(p, (name, t), o, topic, old, &mut notes, stream::Known { bases, errors, links, positions })?,
        Some(o) if let Some(relation) = &o.log => log::load_log(p, (name, t), o, relation, old, &mut notes, stream::Known { bases, errors, links, positions }, tests, room)?,
        Some(o) if t.file.is_empty() => load_from_database(p, name, t, o, old, bases, errors, &mut notes, links, room)?,
        _ => {
            let (c, memory) = load_delivery(p, name, t, old, bases, errors, &mut notes, Depot::of(p, name, t, links, positions.get(name), room)?, room)?;
            positions.extend(memory.map(|m| (name.to_string(), m)));
            c
        }
    };
    if !t.file.is_empty() && !t.whole {
        // With a changed model all deliveries are new.
        let (before, added) = match &c.what {
            What::Nothing => (None, None),
            What::All(all) => (None, Some(all)),
            What::Part(_, added) => (old, Some(added)),
        };
        if let Some(added) = added {
            notes.warnings.extend(repeated::warnings(p, name, t, before, added, room)?);
        }
    }
    c.warnings.extend(notes.warnings);
    match notes.left_out {
        0 => {}
        1 => c.note += ", 1 Summenzeile weggelassen",
        n => c.note += &format!(", {n} Summenzeilen weggelassen"),
    }
    c.work = Work { read: Some(notes.read as i64), aside: notes.aside as i64, ..Work::default() };
    Ok(c)
}

/// What is said about loading a table.
#[derive(Default)]
struct Notes {
    warnings: Vec<String>,
    /// Rows that came from the source, with those that were set aside.
    read: usize,
    aside: usize,
    /// Lines with the sum of others that were not loaded.
    left_out: usize,
}

impl Notes {
    /// Take in what there is to say about a file, and return the lines that do not fit.
    fn hear(&mut self, p: &Project, from: &str, name: &str, o: csv::Outcome) -> Vec<csv::Bad> {
        self.left_out += o.left_out.len();
        self.warnings.extend(o.warnings.into_iter().map(|w| format!("{from}: {w}")));
        // A query may leave them out already.
        let is_known = |f: &crate::untidy::Found| f.label.as_ref().is_some_and(|l| {
            let text = format!("'{}'", l.replace('\'', "''"));
            p.tables.iter().any(|(n, t)| n != name && t.sql.1.contains(&text))
        });
        let kept: Vec<_> = o.kept.into_iter().filter(|f| !is_known(f)).collect();
        if !kept.is_empty() {
            self.warnings.push(format!("{from}: {}", csv::says_sums(&kept)));
        }
        o.bad
    }
}

/// Remember lines that do not fit, or stop because of them. They replace those of the same delivery.
fn set_aside(
    (name, t): (&str, &Table), from: &str, number: i64, bad: Vec<csv::Bad>, good: usize, errors: &mut Errors, notes: &mut Notes,
) -> Result<(), String> {
    let key = (name.to_string(), number);
    errors.remove(&key);
    notes.read += bad.len() + good;
    let Some(first) = bad.first() else { return Ok(()) };
    let more = if bad.len() > 1 { format!(" und {} weitere", bad.len() - 1) } else { String::new() };
    let what = format!("{from}: {first}{more}");
    if !t.sort_out {
        return Err(what);
    }
    notes.aside += bad.len();
    notes.warnings.push(format!("{} von {} Zeilen aussortiert, siehe {ERRORS}. {what}", bad.len(), bad.len() + good));
    let text = |s: String| Value::Utf8(s);
    let row = |b: csv::Bad| {
        vec![text(name.into()), Value::Int64(number), Value::Int64(b.line as i64), text(b.column), text(b.value), text(b.reason)]
    };
    errors.insert(key, bad.into_iter().map(row).collect());
    Ok(())
}

/// The beginning of the checksums of what came from a database. Only such rows are ever replaced.
const FROM_DATABASE: &str = "quelle:";

/// The smallest and the largest value of a column of numbers or times.
#[derive(Default)]
struct Bounds {
    range: Option<(i64, i64)>,
    empty: bool,
}

impl Bounds {
    fn add(&mut self, v: &Value) {
        match v {
            Value::Int64(v) => self.range = Some(self.range.map_or((*v, *v), |(a, b)| (a.min(*v), b.max(*v)))),
            _ => self.empty = true,
        }
    }

    /// An error if a value was empty, because such a row would never be seen as new.
    fn get(&self, since: &Since) -> Result<Option<(i64, i64)>, String> {
        if self.empty {
            return Err(format!("'{}' steht in 'neu_ab', ist aber in manchen Zeilen leer. Lass sie in der Abfrage weg oder nimm eine andere Spalte", since.field));
        }
        Ok(self.range)
    }
}

/// Make the `Rohdaten` a copy of what the query yields now, as one delivery. With `neu_ab`, add
/// what is new as another delivery, as long as the model stays the same.
#[allow(clippy::too_many_arguments)]
fn load_from_database(
    p: &Project, name: &str, t: &Table, o: &Origin, old: Option<&Stored>, bases: &mut Bases, errors: &mut Errors, notes: &mut Notes,
    links: &mut Links, room: Room,
) -> Result<Change, String> {
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let own = fields.len() - t.fields.len();
    let known = old.map(deliveries).transpose()?.unwrap_or_default();
    if known.iter().any(|d| !d.2.starts_with(FROM_DATABASE)) {
        return Err(format!("{name}: in der Tabelle stehen Lieferungen aus einer Datei, die durch die Quelle '{}' ersetzt würden. \
                            Gib der Tabelle für die Quelle einen neuen Namen", o.source));
    }
    let new_definition = definition(t, &fields);
    let basis = bases.get(name).cloned();
    let (version, last) = basis.as_ref().map_or((1, 0), |b| (b.version, b.delivery));
    let next = known.iter().map(|d| d.1).fold(last, i64::max) + 1;
    let same = old.filter(|t| t.schema().fields == fields && basis.is_some_and(|b| b.definition == new_definition && b.rows == t.rows() as i64));
    let before = old.map(Stored::rows);
    let mut done = |note: String, version: i64, delivery: i64, after: usize, what: What| {
        bases.insert(name.into(), Basis { definition: new_definition.clone(), version, delivery, reads: String::new(), rows: after as i64 });
        Ok(Change { table: name.into(), before, after, note, warnings: Vec::new(), work: Work::default(), what })
    };
    let link = links.get(&o.source).map_err(|e| format!("tabellen/{name}.yaml: {e}"))?;
    let from = format!("Quelle '{}', {}", o.source, o.sql.0);
    let wrong = |e: String| format!("Quelle '{}': {e}", o.source);
    let sum = |sent: &mut Sent| {
        // Without ORDER BY a database yields the same rows in any order.
        sent.hashes.sort_unstable();
        match sent.rows {
            0..=HASHES => format!("{FROM_DATABASE}{}", checksum(&sent.hashes.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<_>>())),
            n => format!("{FROM_DATABASE}{n}:{:032x}", sent.sum),
        }
    };
    // `check` has made sure that the field exists.
    let since = o.since.as_ref().and_then(|s| Some((s, t.fields.iter().position(|f| f.name == s.field)?)));
    if let Some((_, at)) = since {
        link.ordered(&o.sql.1, &t.fields[at].heading).map_err(|e| wrong(format!("{}: {e}", o.sql.0)))?;
    }
    let old_bounds = |old: &Stored, at: usize| {
        old.load_columns(&[at]).map_err(storage)?;
        let stats = old.columns()[at].stats();
        Ok::<_, String>(match (&stats.min, &stats.max) {
            (Some(Value::Int64(a)), Some(Value::Int64(b))) => Some((*a, *b)),
            _ => None,
        })
    };

    if let (Some(old), Some((s, at))) = (same, since) && let Some((_, last_value)) = old_bounds(old, own + at)? {
        let field = &t.fields[at];
        let (unit, whole) = match field.ty.meaning {
            Meaning::Timestamp => (60_000_000, "Minuten"),
            Meaning::Date => (1, "Tage"),
            _ => (1, "Nummern"),
        };
        let first = last_value.saturating_sub(i64::from(s.overlap) * unit);
        let text = fields[own + at].show(&Value::Int64(first));
        // The source sends again what is not below `first`. Each stored row takes one of them away.
        let mut there: HashMap<String, usize> = HashMap::new();
        for rows in pieces(old.rows()) {
            let column = &old.read_rows(&[own + at], std::slice::from_ref(&rows)).map_err(storage)?[0];
            let again = steps::ranges(rows.clone().filter(|r| matches!(column.get(r - rows.start), Value::Int64(v) if v >= first)));
            if !again.is_empty() {
                for row in rows_at(old, &again)? {
                    *there.entry(format!("{:?}", &row[own..])).or_default() += 1;
                }
            }
        }
        let (mut added, mut bounds, mut fit) = (Gather::new(fields.clone(), room), Bounds::default(), 0);
        let mut sent = rows(link, &o.sql, &t.fields, Some((&field.heading, &text)), hash, &mut |r| {
            fit += 1;
            bounds.add(&r[at]);
            match there.get_mut(&format!("{r:?}")) {
                Some(n) if *n > 0 => *n -= 1,
                _ => added.push(r)?,
            }
            Ok(())
        }).map_err(wrong)?;
        set_aside((name, t), &from, next, std::mem::take(&mut sent.bad), fit, errors, notes)?;
        bounds.get(s).map_err(wrong)?;
        if added.rows() == 0 {
            return done("nichts Neues in der Quelle".into(), version, last, old.rows(), What::Nothing);
        }
        let going_back = if s.overlap > 0 { format!(", {} {whole} zurück", s.overlap) } else { String::new() };
        let note = format!("Lieferung {next} aus der Quelle, neu ab {text}{going_back}");
        added.delivered(next, &sum(&mut sent))?;
        let added = added.finish()?;
        return done(note, version, next, old.rows() + added.rows(), What::Part(Vec::new(), added));
    }

    let (mut new, mut bounds) = (Gather::new(fields.clone(), room), Bounds::default());
    let mut sent = rows(link, &o.sql, &t.fields, None, hash, &mut |r| {
        if let Some((_, at)) = since {
            bounds.add(&r[at]);
        }
        new.push(r)
    }).map_err(wrong)?;
    let sum = sum(&mut sent);
    let nothing = sent.rows == 0;
    if let (Some(old), true) = (same, since.is_none() || nothing) && known.last().map_or(nothing, |d| d.2 == sum) {
        notes.read += sent.rows;
        return done("die Quelle ist unverändert".into(), version, last, old.rows(), What::Nothing);
    }
    // What was set aside before is gone with the rows around it.
    errors.retain(|(table, _), _| table != name);
    set_aside((name, t), &from, next, sent.bad, new.rows(), errors, notes)?;
    if let Some((s, at)) = since {
        let now = bounds.get(s).map_err(wrong)?;
        // Rows may exist only here by now, if the source deletes old ones.
        let place = old.and_then(|o| o.schema().index_of(&s.field).map(|i| (o, i)));
        if let Some((oldest, _)) = place.map(|(o, i)| old_bounds(o, i)).transpose()?.flatten() && now.is_none_or(|(first, _)| first > oldest) {
            let show = |v: i64| fields[own + at].show(&Value::Int64(v));
            let reach = now.map_or("liefert keine Zeilen mehr".into(), |n| format!("reicht nur noch bis {} zurück", show(n.0)));
            return Err(wrong(format!(
                "{name} müsste neu gelesen werden, aber die Quelle {reach}. In der Tabelle stehen Zeilen ab {}, die verloren gingen. \
                 Lass die Tabelle und die Abfrage, wie sie waren, oder gib der Tabelle einen neuen Namen. Dürfen diese Zeilen weg, dann lade mit --tabelle {name} --verwerfen", show(oldest))));
        }
    }
    if new.rows() == 0 && before.is_some_and(|n| n > 0) {
        notes.warnings.push(wrong(format!("die Quelle liefert keine Zeilen mehr, deshalb ist {name} jetzt leer")));
    }
    new.delivered(next, &sum)?;
    let table = new.finish()?;
    let note = if before.is_some() { "neu aus der Quelle gelesen" } else { "aus der Quelle gelesen" };
    done(note.into(), version + 1, next, table.rows(), What::All(table))
}

/// The `checksum` of all bytes of a file.
pub fn file_checksum(path: &Path) -> std::io::Result<String> {
    let mut from = std::fs::File::open(path)?;
    let (mut sum, mut bytes) = (hash(&[]), vec![0; 1 << 18]);
    loop {
        match from.read(&mut bytes) {
            Ok(0) => return Ok(format!("{sum:032x}")),
            Ok(n) => sum = hash_on(sum, &bytes[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// What tells that a file is still the same: its size, when it was changed, and on Linux which file it is and when
/// anything about it changed last, which nobody can set back.
type Mark = (u64, SystemTime, [i64; 4]);

/// Nothing if the file was changed so recently that it may change once more without its times telling.
fn mark(path: &Path) -> Option<Mark> {
    let m = std::fs::metadata(path).ok()?;
    let changed = m.modified().ok()?;
    #[cfg(unix)]
    let (more, last) = {
        use std::os::unix::fs::MetadataExt;
        let since = Duration::new(m.ctime().max(0) as u64, m.ctime_nsec() as u32);
        ([m.dev() as i64, m.ino() as i64, m.ctime(), m.ctime_nsec()], changed.max(SystemTime::UNIX_EPOCH + since))
    };
    #[cfg(not(unix))]
    let (more, last) = ([0; 4], changed);
    let settled = SystemTime::now().duration_since(last).is_ok_and(|d| d > SETTLED);
    settled.then_some((m.len(), changed, more))
}

/// Some file systems count in steps of two seconds.
const SETTLED: Duration = Duration::from_secs(3);

/// The checksum of a file that `compute` finds, without computing it again as long as the file and the `way` of reading
/// it stay the same. Every delivery stays in its folder, and each run looks at all of them.
fn known_checksum(path: &Path, way: String, compute: impl FnOnce() -> Result<String, String>) -> Result<String, String> {
    /// By path and way.
    type Sums = HashMap<(PathBuf, String), (Mark, String)>;
    static KNOWN: LazyLock<Mutex<Sums>> = LazyLock::new(Mutex::default);
    let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let key = (path.to_path_buf(), way);
    let before = mark(path);
    if let Some(mark) = &before && let Some((_, sum)) = known().get(&key).filter(|k| k.0 == *mark) {
        return Ok(sum.clone());
    }
    let sum = compute()?;
    if let Some(before) = before && mark(path) == Some(before) {
        let mut known = known();
        // More files than anybody has. Then it only takes longer.
        if known.len() >= 100_000 {
            known.clear();
        }
        known.insert(key, (before, sum.clone()));
    }
    Ok(sum)
}

/// Whether the rows of a file that is there are in the database, so that the file can go.
pub fn holds(p: &Project, name: &str, file: Found, db: &Database) -> Result<bool, String> {
    let Some(old) = db.table(name) else { return Ok(false) };
    Ok(before_change(&deliver(p, &p.tables[name], file)?, &by_sum(&deliveries(old)?), &BTreeMap::<i64, ()>::new()).is_some())
}

/// Whether any line of a file can be loaded.
pub fn is_usable(t: &Table, file: &Found, bytes: &[u8]) -> Result<bool, String> {
    let (lines, format) = source::lines(&file.name, bytes, &t.part, &t.format)?;
    let (mut reading, mut any): (Option<csv::Reading>, bool) = (None, false);
    for line in lines {
        match &mut reading {
            Some(r) => r.line(line, &mut |_| {
                any = true;
                Ok(())
            })?,
            None => reading = Some(csv::Reading::new(&line, &format, t, &file.star)?),
        }
        if any {
            break;
        }
    }
    Ok(any)
}

/// The numbers of the lines of a file that are left out because they have the sum of others.
pub fn sum_lines(t: &Table, file: &Found, bytes: &[u8]) -> Result<HashSet<usize>, String> {
    let (lines, format) = source::lines(&file.name, bytes, &t.part, &t.format)?;
    let mut lines = lines.into_iter();
    let Some(head) = lines.next() else { return Ok(HashSet::new()) };
    let mut reading = csv::Reading::new(&head, &format, t, &file.star)?;
    lines.try_for_each(|l| reading.line(l, &mut |_| Ok(())))?;
    Ok(reading.finish()?.left_out.into_iter().collect())
}

/// The checksum that the rows of this file have, and the one that they will have once it has other bytes.
pub fn checksums(p: &Project, t: &Table, file: Found, new: &[u8]) -> Result<[String; 2], String> {
    let d = deliver(p, t, file)?;
    let content = checksum(new);
    let named = t.fields.iter().any(|f| f.from_name);
    Ok([d.sums[0].clone(), if named { named_sum(&content, &d.file.star) } else { content }])
}

fn sheets_checksum(path: &Path, name: &str, part: &source::Part, format: &csv::Format) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{name}: nicht lesbar: {e}"))?;
    let (lines, _) = source::lines(name, &bytes, part, format).map_err(|e| format!("{name}: {e}"))?;
    Ok(checksum(format!("{:?}", lines.iter().map(|r| &r.values).collect::<Vec<_>>()).as_bytes()))
}

/// Which delivery a workbook was when the table read fewer of its sheets. Without this, its rows would be there twice.
fn with_fewer_sheets(d: &Delivered, t: &Table, known: &Known) -> Option<i64> {
    // One in the cloud that is known need not be looked at.
    let path = d.path()?;
    let named = t.fields.iter().any(|f| f.from_name);
    let sum = |part: source::Part| {
        let content = sheets_checksum(path, &d.file.name, &part, &t.format).ok()?;
        Some(if named { named_sum(&content, &d.file.star) } else { content })
    };
    t.part.before().into_iter().filter_map(sum).find_map(|sum| known.get(sum.as_str())?.first().copied())
}

/// A file that has everything takes the place of all that came before. Of several the last one counts.
#[allow(clippy::too_many_arguments)]
fn replace_delivery(
    p: &Project, name: &str, t: &Table, old: Option<&Stored>, bases: &mut Bases, errors: &mut Errors, notes: &mut Notes, depot: &mut Depot, room: Room,
) -> Result<Change, String> {
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let new_definition = definition(t, &fields);
    let basis = bases.get(name).cloned();
    let known = old.map(deliveries).transpose()?.unwrap_or_default();
    let same = old.is_some_and(|t| t.schema().fields == fields && basis.as_ref().is_some_and(|b| b.definition == new_definition && b.rows == t.rows() as i64));
    let (version, last) = basis.map_or((1, 0), |b| (b.version, b.delivery));
    let number = known.iter().map(|d| d.1).fold(last, i64::max) + 1;
    let before = old.map(Stored::rows);
    let mut done = |note: String, version: i64, delivery: i64, after: usize, what: What| {
        bases.insert(name.into(), Basis { definition: new_definition.clone(), version, delivery, reads: String::new(), rows: after as i64 });
        Ok(Change { table: name.into(), before, after, note, warnings: Vec::new(), work: Work::default(), what })
    };
    let (mut files, warnings) = depot.files(t)?;
    notes.warnings.extend(warnings);
    let Some(file) = files.pop() else {
        return match old {
            Some(old) if same => done("keine Datei da, die letzte Lieferung bleibt".into(), version, last, old.rows(), What::Nothing),
            Some(_) => Err(format!("{}: die Beschreibung hat sich geändert, deshalb wird die Datei noch einmal gebraucht, aber es gibt sie nicht", t.file)),
            None => Err(format!("{}: die Datei gibt es nicht", t.file)),
        };
    };
    let mut d = depot.deliver(t, file)?;
    let from = &d.file.name.clone();
    if let (Some(old), true) = (old, same && known.last().is_some_and(|k| k.2 == d.sums[0])) {
        return done("die Datei ist unverändert".into(), version, last, old.rows(), What::Nothing);
    }
    let mut all = Gather::new(fields, room);
    let (rows, said) = depot.read(t, &mut d, room, &mut |r| all.push(r))?;
    let bad = notes.hear(p, from, name, said);
    if rows == 0 {
        let why = bad.first().map_or(String::new(), |b| format!(". {b}"));
        return Err(format!("{from}: die Datei hat keine brauchbaren Zeilen und würde alles in {name} löschen{why}"));
    }
    // What was set aside before is gone with the rows around it.
    errors.retain(|(table, _), _| table != name);
    set_aside((name, t), from, number, bad, rows, errors, notes)?;
    all.delivered(number, &d.sums[0])?;
    let table = all.finish()?;
    let note = match before {
        None => "erste Lieferung".into(),
        Some(_) => format!("Lieferung {number} ersetzt die vorherige: {from}"),
    };
    done(note, version + 1, number, table.rows(), What::All(table))
}

/// The numbers of the deliveries with each checksum.
type Known<'a> = HashMap<&'a str, Vec<i64>>;

fn by_sum(known: &Deliveries) -> Known<'_> {
    let mut out = Known::new();
    known.iter().for_each(|k| out.entry(k.2.as_str()).or_default().push(k.1));
    out
}

/// Which delivery a file was when the model was another one, which may have looked at a different
/// part of its name, or at none. Only deliveries that no other file has taken yet.
fn before_change<T>(d: &Delivered, known: &Known, taken: &BTreeMap<i64, T>) -> Option<i64> {
    let free = |sum: &String| known.get(sum.as_str())?.iter().find(|n| !taken.contains_key(n)).copied();
    let name = d.file.name.rsplit('/').next().unwrap_or("");
    let ends: Vec<_> = name.char_indices().map(|c| c.0).chain([name.len()]).collect();
    // Long parts first, because a short one is more likely to be in the names of other files too.
    let parts = (0..ends.len()).rev().flat_map(|n| ends.iter().zip(&ends[n..]).map(|(a, b)| &name[*a..*b]));
    d.before.iter().chain(&d.sums).find_map(free).or_else(|| parts.map(|part| named_sum(&d.sums[1], part)).find_map(|sum| free(&sum)))
}

fn named_sum(content: &str, star: &str) -> String {
    checksum(format!("{content} {star}").as_bytes())
}

#[allow(clippy::too_many_arguments)]
fn load_delivery(
    p: &Project, name: &str, t: &Table, old: Option<&Stored>, bases: &mut Bases, errors: &mut Errors, notes: &mut Notes, mut depot: Depot, room: Room,
) -> Result<(Change, Option<Memory>), String> {
    let change = load_files(p, name, t, old, bases, errors, notes, &mut depot, room)?;
    Ok((change, depot.memory(t)))
}

#[allow(clippy::too_many_arguments)]
fn load_files(
    p: &Project, name: &str, t: &Table, old: Option<&Stored>, bases: &mut Bases, errors: &mut Errors, notes: &mut Notes, depot: &mut Depot, room: Room,
) -> Result<Change, String> {
    if crate::person::is_unfinished(p)? {
        return Err("das Löschen einer Person ist noch nicht zu Ende, und bis dahin passen Dateien und Tabellen vielleicht nicht zusammen. Lade noch einmal".into());
    }
    if t.whole {
        return replace_delivery(p, name, t, old, bases, errors, notes, depot, room);
    }
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let many = t.file.contains('*');
    let (files, warnings) = depot.files(t)?;
    notes.warnings.extend(warnings);
    if files.is_empty() && old.is_none() {
        return Err(match many {
            true => format!("{}: dazu gibt es keine Datei", t.file),
            false => format!("{}: die Datei gibt es nicht", t.file),
        });
    }
    let before = old.map(Stored::rows);
    let known = old.map(deliveries).transpose()?.unwrap_or_default();
    let by_sum = by_sum(&known);
    let new_definition = definition(t, &fields);
    let basis = bases.get(name).cloned();
    let version = basis.as_ref().map_or(1, |b| b.version);
    // Somebody wants it anew, although the model is the same.
    let again = basis.as_ref().is_some_and(|b| b.definition.is_empty());
    let same_model = old.is_some_and(|t| t.schema().fields == fields && basis.is_some_and(|b| b.definition == new_definition && b.rows == t.rows() as i64));

    let mut read = |depot: &mut Depot, d: &mut Delivered, number: i64, into: &mut Gather| -> Result<usize, String> {
        let (rows, said) = depot.read(t, d, room, &mut |r| into.push(r))?;
        let from = &d.file.name;
        let bad = notes.hear(p, from, name, said);
        if let (true, true, Some(first)) = (many, rows == 0, bad.first()) {
            return Err(format!("{from}: keine Zeile ist brauchbar. {first}"));
        }
        set_aside((name, t), from, number, bad, rows, errors, notes)?;
        into.delivered(number, &d.sums[0])?;
        Ok(rows)
    };
    let first = known.iter().map(|d| d.1).max().unwrap_or(0) + 1;
    let (mut next, mut loaded) = (first, Vec::new());
    let mut new = Gather::new(fields.clone(), room);
    // Files that are there still, by the delivery that they were.
    let mut there: BTreeMap<i64, Option<Delivered>> = BTreeMap::new();
    let mut sums = HashSet::new();
    // Deliveries that say the same as another one now, for example because the year from the name is no column any more.
    // Only those from the cloud, where copies are common, become one. Of those in the project nobody loses rows that way.
    let from_cloud = matches!(depot, Depot::Cloud(_));
    let mut twice = HashSet::new();
    for file in files {
        let mut d = depot.deliver(t, file)?;
        let named = |sum: &String| by_sum.get(sum.as_str())?.first().copied();
        let is_new = sums.insert(d.sums[0].clone());
        if let (false, false, Some(before)) = (same_model, is_new, &d.before) {
            // What this file was is known, so no other delivery is meant.
            twice.extend(by_sum.get(before.as_str()).into_iter().flatten().filter(|n| !there.contains_key(n)));
            d.leave();
            continue;
        }
        let same = if same_model { None } else { before_change(&d, &by_sum, &there) }.or_else(|| named(&d.sums[0]));
        let same = same.or_else(|| if same_model || !t.part.told { None } else { with_fewer_sheets(&d, t, &by_sum).filter(|n| !there.contains_key(n)) });
        if let Some(number) = same {
            d.leave();
            if from_cloud && !same_model && !is_new {
                if !there.contains_key(&number) {
                    twice.insert(number);
                }
                continue;
            }
            there.insert(number, (!same_model).then_some(d));
        } else if is_new && !(same_model && d.is_empty) {
            // A file without rows leaves no trace, so it is no delivery.
            if read(depot, &mut d, next, &mut new)? > 0 {
                loaded.push(d.file.name);
                next += 1;
            }
        }
    }
    let mut done = |note: String, version: i64, after: usize, what: What| {
        let (definition, reads) = (new_definition.clone(), String::new());
        bases.insert(name.into(), Basis { definition, version, delivery: next - 1, reads, rows: after as i64 });
        Ok(Change { table: name.into(), before, after, note, warnings: Vec::new(), work: Work::default(), what })
    };
    let note = match loaded.len() {
        0 | 1 => format!("Lieferung {first}"),
        n => format!("Lieferungen {first} bis {}", first + n as i64 - 1),
    };
    let note = if many && !loaded.is_empty() { format!("{note}: {}", listed(&loaded)) } else { note };
    let Some(old) = old else {
        let table = new.finish()?;
        return done(if many { note } else { "erste Lieferung".into() }, version + 1, table.rows(), What::All(table));
    };
    if same_model {
        if new.rows() > 0 {
            let added = new.finish()?;
            return done(note, version, old.rows() + added.rows(), What::Part(Vec::new(), added));
        }
        let mut note = |note: &str| done(note.into(), version, old.rows(), What::Nothing);
        return match there.keys().next_back() {
            _ if many => note("keine neue Datei"),
            Some(n) => {
                let mut c = note(&format!("Datei ist schon Lieferung {n}"))?;
                if n + 1 < first {
                    c.warnings.push(format!("{}: die Datei gleicht wieder Lieferung {n}, danach kam aber Lieferung {}. Sie wird nicht noch einmal \
                        geladen, es gelten die späteren Werte. Soll sie wieder gelten, muss sich ihr Inhalt unterscheiden", t.file, first - 1));
                }
                Ok(c)
            }
            None if sums.is_empty() => note("keine Datei da, bisherige Lieferungen bleiben"),
            None => note("die Datei hat keine Zeilen"),
        };
    }
    // The model has changed. What the files still hold is read anew, the rest must fit.
    let new = new.finish()?;
    let mut all = Gather::new(fields.clone(), Room { bytes: room.bytes.saturating_sub(held(&new, room)), ..room });
    depot.will_read(known.iter().filter_map(|k| Some(there.get(&k.1)?.as_ref()?.file.name.clone())));
    for (range, number, _) in &known {
        if twice.contains(number) && !there.contains_key(number) {
            continue;
        }
        if let Some(Some(d)) = there.get_mut(number) {
            read(depot, d, *number, &mut all)?;
            continue;
        }
        for f in &old.schema().fields {
            if !fields.contains(f) {
                return Err(format!(
                    "{name}: die Spalte '{}' ({}) wurde entfernt oder geändert, aber Lieferung {number} liegt nur noch in \
                     der Datenbank und ginge verloren. Lass die Spalte, wie sie war, oder gib der Tabelle einen neuen Namen",
                    f.name, f.type_name()));
            }
        }
        all.stored(old, range.clone())?;
    }
    let mut table = all.finish()?;
    table.append(&new).map_err(storage)?;
    errors.retain(|(table, n), _| table != name || !twice.contains(n) || there.contains_key(n));
    let note = if again { "neu eingelesen" } else { "Beschreibung geändert" };
    done(note.into(), version + 1, table.rows(), What::All(table))
}

/// `db`, but the empty table `name` also has the columns `guides` of its query, which yields `fields`.
pub fn with_guides(name: &str, fields: &[Field], guides: &[String], db: &Database) -> Database {
    let mut db = db.clone();
    if let (false, Some(t)) = (guides.is_empty(), db.table(name)) {
        let more = fields.iter().filter(|f| guides.contains(&f.name)).map(|f| Field { nullable: true, ..f.clone() });
        if let Ok(wide) = Stored::from_rows(t.schema().fields.iter().cloned().chain(more).collect(), &[]) {
            db.insert(name, wide);
        }
    }
    db
}

/// The row of a key, and what wrote it last.
struct At {
    row: usize,
    /// A deleted row stays in its place, because a later one may bring the key back.
    gone: bool,
    delivery: usize,
    order: i64,
}

/// The rows of a `Bestand`, one per key.
struct State<'a> {
    t: &'a Table,
    schema: Vec<Field>,
    rows: Vec<Vec<Value>>,
    places: HashMap<Vec<Part>, At>,
    /// Each delivery is a file of its own, such as one per year.
    series: bool,
    seen: Vec<Seen>,
}

/// What tells whether numbers began again in a delivery.
#[derive(Clone, Copy, Default)]
struct Seen {
    rows: usize,
    /// Rows whose key was there before, and those of them that say something else about nearly everything.
    met: usize,
    others: usize,
}

impl<'a> State<'a> {
    fn new(t: &'a Table, schema: &[Field], series: bool) -> State<'a> {
        State { t, schema: schema.to_vec(), rows: Vec::new(), places: HashMap::new(), series, seen: Vec::new() }
    }

    /// Begin with rows that are stored already.
    fn with(mut self, rows: Vec<Vec<Value>>) -> State<'a> {
        let keys = self.t.key.len();
        let at = |(row, r): (usize, &Vec<Value>)| (r[..keys].iter().map(part).collect(), At { row, gone: false, delivery: usize::MAX, order: 0 });
        self.places = rows.iter().enumerate().map(at).collect();
        self.rows = rows;
        self
    }

    /// Add rows of a delivery. Without `reihenfolge` they may come in several parts.
    fn add(&mut self, new: &Stored, delivery: usize) -> Result<(), String> {
        let (keys, wide) = (self.t.key.len(), self.schema.len());
        let first_measure = keys + self.t.attributes.len();
        let kept: Vec<usize> = (keys..self.schema.len()).filter(|i| *i < first_measure || self.t.fields[i - first_measure].update != Update::Add).collect();
        let (mut met, mut others) = (0, 0);
        let guide = |c: &Option<(String, usize)>| c.as_ref().and_then(|c| new.schema().index_of(&c.0));
        let (order, deleted) = (guide(&self.t.order), guide(&self.t.deleted));
        let show = |fields: &[Field], row: &[Value]| {
            let key: Vec<_> = fields.iter().zip(&row[..keys]).map(|(f, v)| format!("{} {}", f.name, f.show(v))).collect();
            key.join(", ")
        };
        let mut rows: Vec<(i64, usize)> = Vec::with_capacity(new.rows());
        for r in 0..new.rows() {
            rows.push(match order.map(|c| new.columns()[c].get(r)) {
                None => (0, r),
                Some(Value::Int64(n)) => (n, r),
                Some(_) => {
                    let row: Vec<Value> = new.columns()[..keys].iter().map(|c| c.get(r)).collect();
                    let name = self.t.order.as_ref().map_or("", |c| &c.0);
                    return Err(format!("'{name}' steht in 'reihenfolge', ist aber leer zu {}", show(&self.schema, &row)));
                }
            });
        }
        rows.sort_unstable();
        for (order, r) in rows {
            let row: Vec<Value> = new.columns()[..wide].iter().map(|c| c.get(r)).collect();
            let gone = deleted.is_some_and(|c| new.columns()[c].get(r) == Value::Bool(true));
            let key = row[..keys].iter().map(part).collect();
            let at = match self.places.entry(key) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    e.insert(At { row: self.rows.len(), gone, delivery, order });
                    self.rows.push(row);
                    continue;
                }
            };
            // Nothing says which of them is the last.
            let level = at.delivery == delivery && at.order == order;
            let last = at.delivery;
            (at.delivery, at.order) = (delivery, order);
            let old = &mut self.rows[at.row];
            if gone || at.gone {
                if level && gone != at.gone {
                    return Err(format!("in einer Lieferung ist {} gelöscht und zugleich nicht gelöscht. 'reihenfolge' muss sagen, was zuletzt gilt",
                        show(&self.schema, &row)));
                }
                if !gone && !level {
                    // The key begins anew, so nothing is added to what was there before.
                    *old = row;
                    at.gone = false;
                    continue;
                }
                if gone {
                    at.gone = true;
                    continue;
                }
            }
            // What says itself what came last replaces others on purpose.
            if last != delivery && self.t.order.is_none() {
                let differ = |all: &[usize]| all.iter().filter(|i| old[**i] != row[**i]).count();
                let (attributes, all) = (differ(&kept[..first_measure - keys]), differ(&kept));
                met += 1;
                others += usize::from(match self.series {
                    true => attributes > 0 && all > 1 && all * 2 > kept.len(),
                    false => attributes > 1 && attributes * 2 > first_measure - keys,
                });
            }
            for (i, v) in row.into_iter().enumerate().skip(keys) {
                let adds = i >= first_measure && self.t.fields[i - first_measure].update == Update::Add;
                if adds {
                    old[i] = add(&old[i], &v).ok_or_else(|| format!("'{}' wird zu groß", self.schema[i].name))?;
                } else if level && old[i] != v {
                    let f = &self.schema[i];
                    return Err(format!(
                        "in einer Lieferung stehen zu {} zwei Werte für '{}': {} und {}. Entweder fehlt dem Schlüssel ein \
                         Merkmal, oder die Kennzahl gehört auf 'addieren', oder 'reihenfolge' muss sagen, welcher zuletzt kam",
                        show(&self.schema, old), f.name, f.show(&old[i]), f.show(&v)));
                } else {
                    old[i] = v;
                }
            }
        }
        self.seen.resize(self.seen.len().max(delivery + 1), Seen::default());
        let seen = &mut self.seen[delivery];
        (seen.rows, seen.met, seen.others) = (seen.rows + new.rows(), seen.met + met, seen.others + others);
        Ok(())
    }

    fn rows(mut self) -> Vec<Vec<Value>> {
        let gone: HashSet<usize> = self.places.values().filter(|a| a.gone).map(|a| a.row).collect();
        let mut at = 0..;
        self.rows.retain(|_| !at.next().is_some_and(|i| gone.contains(&i)));
        self.rows
    }

}

/// What to say if numbers seem to begin again. `seen` has an entry for each delivery.
fn restarted(t: &Table, series: bool, seen: &[Seen]) -> Option<String> {
        // Corrections change some rows, or little of each. Without files to tell apart it takes more to be sure.
        let is_new = |s: &&Seen| s.others * 2 > s.met && (series || s.others >= 3 && s.met * 2 >= s.rows);
        let others = seen.iter().filter(is_new).map(|s| s.others).sum::<usize>();
        if others == 0 {
            return None;
        }
        let key: Vec<&str> = t.key.iter().map(|k| k.0.as_str()).collect();
        Some(format!(
            "{others} {} ältere mit demselben Schlüssel ({}) ersetzt, obwohl fast alles andere darin anders ist. Beginnen die Nummern dort neu? Dann fehlen \
             jetzt die älteren Zeilen, und in den 'schluessel' gehört noch etwas, zum Beispiel ein Feld mit 'aus_dateiname: ja'",
            if others == 1 { "Zeile einer späteren Lieferung hat eine" } else { "Zeilen späterer Lieferungen haben" }, key.join(", ")))
}

/// Places in a table, and the values of rows.
type Rows = (Vec<Range<usize>>, Vec<Vec<Value>>);

/// Rows of a table.
fn rows_at(t: &Stored, places: &[Range<usize>]) -> Result<Vec<Vec<Value>>, String> {
    let columns = t.read_rows(&(0..t.columns().len()).collect::<Vec<_>>(), places).map_err(storage)?;
    let rows = places.iter().map(Range::len).sum();
    Ok((0..rows).map(|r| columns.iter().map(|c| c.get(r)).collect()).collect())
}

/// The rows of a stored `Bestand` whose keys occur in `new`: where they are, and what they say.
fn affected(old: &Stored, keys: usize, new: &[Stored]) -> Result<Rows, String> {
    let columns: Vec<usize> = (0..keys).collect();
    let mut wanted = HashSet::new();
    for t in new {
        wanted.extend(follow::keys(t, &columns).map_err(storage)?);
    }
    let places = follow::rows_with(old, &columns, &wanted).map_err(storage)?;
    let rows = rows_at(old, &places)?;
    Ok((places, rows))
}

/// Leave rows alone that are taken out only to be added again.
fn without_same(old: &Stored, places: Vec<Range<usize>>, new: Vec<Vec<Value>>) -> Result<Rows, String> {
    let mut there: HashMap<String, Vec<usize>> = HashMap::new();
    for (at, row) in places.iter().cloned().flatten().zip(rows_at(old, &places)?) {
        there.entry(format!("{row:?}")).or_default().push(at);
    }
    let mut stays = HashSet::new();
    let changed = new.into_iter().filter(|r| match there.get_mut(&format!("{r:?}")).and_then(Vec::pop) {
        Some(at) => {
            stays.insert(at);
            false
        }
        None => true,
    }).collect();
    Ok((steps::ranges(places.into_iter().flatten().filter(|r| !stays.contains(r))), changed))
}

/// Check the rules for new rows. An error if one is broken that stops the run.
fn broken(name: &str, t: &Table, new: &Stored, input: &Database) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    let mut db = input.clone();
    db.insert(name, new.clone());
    for r in &t.rules {
        let wrong = |e: String| format!("tabellen/{name}.yaml:{}: Regel '{}': {e}", r.line, r.name);
        let result = query(&broken_sql(name, r), &db).map_err(wrong)?;
        let Some(first) = result.rows.first() else { continue };
        let show = |(f, v): (&Field, &Value)| format!("{} {}", f.name, f.show(v));
        let example: Vec<_> = result.schema.fields.iter().zip(first).map(show).collect();
        let what = wrong(format!("{} Zeilen verstoßen dagegen, zum Beispiel: {}", result.rows.len(), example.join(", ")));
        if !r.warn {
            return Err(what);
        }
        warnings.push(what);
    }
    Ok(warnings)
}

/// What this run has changed so far.
struct Before<'a> {
    /// As it was before.
    bases: &'a Bases,
    /// The rows that changed in computed tables. Missing for those that were computed as a whole.
    deltas: BTreeMap<String, Delta>,
}

/// Fill a table from its query, which runs once for each delivery in turn.
#[allow(clippy::too_many_arguments)]
fn derive(
    p: &Project, name: &str, t: &Table, reads: &[String], db: &Database, bases: &mut Bases, run: &Before, room: Room,
) -> Result<Change, String> {
    let schema = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let (file, sql) = &t.sql;
    let wrong = |m: String| format!("{file}: {m}");
    let raw = reads.iter().find(|r| p.tables.get(*r).is_some_and(|t| t.kind == Kind::Raw));
    let old = db.table(name).filter(|t| t.schema().fields == schema);

    let version = |r: &String| format!("{r}@{}", bases.get(r).map_or(0, |b| b.version));
    let stored = bases.get(name).cloned();
    let last = stored.as_ref();
    let mut now = Basis {
        definition: definition(t, &schema),
        version: last.map_or(1, |b| b.version + 1),
        delivery: raw.and_then(|r| bases.get(r)).map_or(0, |b| b.delivery),
        reads: reads.iter().map(version).collect::<Vec<_>>().join(" "),
        rows: 0,
    };
    let fits = |b: &&Basis| b.definition == now.definition && b.reads == now.reads && old.is_some_and(|t| t.rows() as i64 == b.rows);
    // It would fit if the tables that it reads were still as before this run.
    let before_run = |r: &String| format!("{r}@{}", run.bases.get(r).map_or(0, |b| b.version));
    let followed = raw.is_none() && last.is_some_and(|b| b.reads == reads.iter().map(before_run).collect::<Vec<_>>().join(" ") && fits(&&Basis { reads: now.reads.clone(), ..b.clone() }));
    let last = last.filter(fits);
    let before = db.table(name).map(Stored::rows);
    if let (Some(b), Some(old)) = (last, old) && b.delivery == now.delivery {
        return Ok(Change { table: name.into(), before, after: old.rows(), note: "unverändert".into(), warnings: Vec::new(), work: Work::default(), what: What::Nothing });
    }

    // Run the query for all deliveries that the table lacks.
    let empty = Stored::from_rows(schema.clone(), &[]).map_err(storage)?;
    let mut input = db.clone();
    input.insert(name, empty.clone());
    let names = crate::database::describe(sql, &input).map_err(|e| wrong(e.to_string()))?.columns;
    let guides = guides(t);
    debug_assert_eq!(names.len(), columns(t).len() + guides.len());
    if !guides.is_empty() {
        let fields = crate::database::output(sql, &input).map_err(|e| wrong(e.1))?;
        input = with_guides(name, &fields, &guides, &input);
    }
    let mut new = Vec::new();
    if let (true, Some(old)) = (followed, old) {
        // Raw tables have no delta, and neither has what was computed as a whole.
        let changed: Vec<_> = reads.iter().filter(|r| run.bases.get(*r).map(|b| b.version) != bases.get(*r).map(|b| b.version)).collect();
        let deltas: Option<HashMap<&str, &Delta>> = changed.into_iter().map(|r| Some((r.as_str(), run.deltas.get(r)?))).collect();
        let split = if t.kind == Kind::State { t.key.len() } else { schema.len() };
        if let Some(a) = deltas.and_then(|d| follow::affected(sql, &names, old, split, &d, &input)) {
            let rows = rows_for(name, &names, sql, &a.input).and_then(|r| a.counted(&r).map_err(storage)).map_err(wrong)?;
            let mut rows = match t.kind {
                Kind::State => {
                    let mut state = State::new(t, &schema, false);
                    state.add(&rows, 0).map_err(wrong)?;
                    state.rows()
                }
                _ if rows.rows() == 0 => Vec::new(),
                _ => rows_at(&rows, &[Range { start: 0, end: rows.rows() }])?,
            };
            let computed = rows.len();
            let places;
            (places, rows) = without_same(old, a.places, rows)?;
            let gone: usize = places.iter().map(Range::len).sum();
            let added = Stored::from_rows(schema, &rows).map_err(storage)?;
            let warnings = broken(name, t, &added, &input)?;
            let after = old.rows() - gone + added.rows();
            let same = gone == 0 && added.rows() == 0;
            now.rows = after as i64;
            if let (true, Some(b)) = (same, &stored) {
                // Whoever reads this table need not look at it.
                now.version = b.version;
            }
            bases.insert(name.into(), now);
            let (note, what) = match same {
                true => ("die Änderungen betreffen sie nicht".into(), What::Nothing),
                false => (format!("{computed} Zeilen neu berechnet, {} davon anders", added.rows()), What::Part(places, added)),
            };
            return Ok(Change { table: name.into(), before, after, note, warnings, work: Work::default(), what });
        }
    }
    match raw.and_then(|r| db.table(r).map(|t| (r, t))) {
        None => new.push(rows_within(name, &names, sql, &input, room).map_err(wrong)?),
        Some((r, source)) => {
            let done = last.map_or(0, |b| b.delivery);
            let mut all: Vec<_> = deliveries(source)?.into_iter().filter(|d| d.1 > done).map(|d| d.0).collect();
            // Where one ends says only when somebody looked, and there can be thousands of them. Together they
            // must yield the same as one by one.
            if p.tables[r].origin.as_ref().is_some_and(|o| o.is_stream()) && any_number_at_once(&p.tables[r], t, sql, &input) {
                all.dedup_by(|next, whole| {
                    let fits = whole.end == next.start && next.end - whole.start <= AT_ONCE;
                    whole.end = if fits { next.end } else { whole.end };
                    fits
                });
            }
            for rows in all {
                let used: usize = new.iter().map(|t| held(t, room)).sum();
                let left = Room { bytes: room.bytes.saturating_sub(used), ..room };
                input.insert(r, only(source, rows, left).map_err(storage)?);
                new.push(rows_within(name, &names, sql, &input, left).map_err(wrong)?);
            }
        }
    }

    let base = old.filter(|_| last.is_some());
    let (mut removed, mut added, mut whole) = (Vec::new(), empty, None);
    let mut again = None;
    if t.kind == Kind::State {
        let series = raw.is_some_and(|r| p.tables[r].file.contains('*'));
        let used: usize = new.iter().map(|t| held(t, room)).sum();
        let done = buckets::apply(t, &schema, series, base, new, Room { bytes: room.bytes.saturating_sub(used), ..room }).map_err(wrong)?;
        again = restarted(t, series, &done.seen);
        (removed, added, whole) = (done.removed, done.added, done.whole);
    } else {
        for rows in new {
            if added.rows() == 0 {
                added = rows;
            } else {
                added.append(&rows).map_err(storage)?;
            }
        }
    }
    let mut warnings = broken(name, t, &added, &input)?;
    warnings.extend(again);
    let gone: usize = removed.iter().map(Range::len).sum();
    let after = base.map_or(0, |t| t.rows() - gone) + added.rows();
    now.rows = after as i64;
    bases.insert(name.into(), now);
    let (note, what) = match base {
        None => ("neu berechnet".into(), What::All(added)),
        Some(_) => {
            let less = gone.saturating_sub(added.rows());
            let less = if less > 0 { format!(", {less} gelöscht") } else { String::new() };
            (format!("{} Zeilen neu, {} geändert{less}", added.rows().saturating_sub(gone), gone.min(added.rows())), whole.map_or(What::Part(removed, added), What::All))
        }
    };
    Ok(Change { table: name.into(), before, after, note, warnings, work: Work::default(), what })
}

/// All that a run computes is in memory until it is stored, so its tables share what one may take. What they have
/// taken is missing for the columns that queries load, too.
struct Budget {
    room: usize,
    loading: usize,
    used: usize,
}

impl Budget {
    fn of(db: &Database) -> Budget {
        Budget { room: db.room(), loading: db.loading_room().bytes, used: 0 }
    }

    fn left<'a>(&self, db: &'a Database) -> Room<'a> {
        Room { bytes: self.loading.saturating_sub(self.used), ..db.loading_room() }
    }

    fn take(&mut self, bytes: usize, db: &mut Database) {
        self.used += bytes;
        db.set_room(self.room.saturating_sub(self.used));
    }
}

fn at(t: &Stored, rows: &[Range<usize>]) -> jssdb_types::Result<Stored> {
    let columns = t.read_rows(&(0..t.columns().len()).collect::<Vec<_>>(), rows)?;
    Stored::new(Schema::new(t.schema().fields.clone()), columns)
}

/// Whether a table is as the last run left it, with the present model.
fn is_present(p: &Project, name: &str, t: &Table, db: &Database, bases: &Bases) -> bool {
    let known = db.table(name).zip(bases.get(name)).zip(table_schema(p, t));
    known.is_some_and(|((old, b), fields)| old.schema().fields == fields && b.rows == old.rows() as i64 && b.definition == definition(t, &fields))
}

/// Refuse to go on with less than a table had that is gone now, with this many rows and deliveries. Earlier files may not be
/// there any more, and everything computed from it would shrink in silence.
fn check_whole(name: &str, t: &Table, (rows, deliveries): (i64, i64), c: &Change) -> Result<(), String> {
    // A copy is as large as its source is now.
    let adds = !t.whole && t.origin.as_ref().is_none_or(|o| !t.file.is_empty() || o.since.is_some() || o.topic.is_some());
    let files = t.origin.is_none() || !t.file.is_empty();
    let loaded = match &c.what {
        What::All(all) if files => last_delivery(all)?,
        _ => deliveries,
    };
    if !adds || c.after as i64 >= rows && loaded >= deliveries {
        return Ok(());
    }
    Err(format!(
        "{name}: die Tabelle fehlt in der Datenbank. Sie hatte {rows} Zeilen aus {deliveries} Lieferungen. Aus dem, was noch da ist, kommen {} aus {loaded}, \
         und in allen Berichten daraus würde etwas fehlen. \
         Nichts wurde gespeichert. Hol den letzten Stand aus der Sicherung, oder leg die fehlenden Lieferungen wieder ab. Dürfen die alten Zeilen \
         fehlen, dann lade mit --tabelle {name}", c.after))
}

/// Compute what a run would change. The project must have passed `check`.
/// `progress` learns how far it is.
pub fn compute(p: &Project, db: &Database, load: Load, progress: &Progress) -> Result<Vec<Change>, String> {
    compute_with(p, db, load, progress, Links::of(&p.root))
}

/// The same for somebody who only wants to see it, and will not store it. Nothing changes in a source either.
pub fn preview(p: &Project, db: &Database, load: Load) -> Result<Vec<Change>, String> {
    compute_with(p, db, load, &Progress::default(), Links::of(&p.root).looking())
}

fn compute_with(p: &Project, db: &Database, load: Load, progress: &Progress, mut links: Links) -> Result<Vec<Change>, String> {
    load_own(db)?;
    let before = db;
    let (stored, mut db) = (read_bases(db), db.clone());
    let mut bases = stored.clone();
    let known_errors = read_errors(&db);
    let mut errors = known_errors.clone();
    let known_positions = read_positions(&db);
    let mut positions = known_positions.clone();
    // Another version than any before, and no known content.
    let anew = |b: &mut Basis| *b = Basis { definition: String::new(), version: b.version + 1, ..b.clone() };
    match load {
        Load::Anew => bases.values_mut().for_each(anew),
        Load::Table(name) | Load::Less(name) if !p.tables.contains_key(name) => return Err(format!("die Tabelle '{name}' gibt es im Modell nicht")),
        Load::Less(name) if p.tables[name].origin.as_ref().is_none_or(|o| o.since.is_none()) => {
            return Err(format!("--verwerfen geht nur bei Tabellen mit 'neu_ab' aus einer Datenbank, und {name} ist keine. Lass es weg"));
        }
        Load::Table(name) | Load::Less(name) => bases.get_mut(name).into_iter().for_each(anew),
        Load::All | Load::Quick | Load::Area(_) | Load::Only(_) => {}
    }
    let mut changes: Vec<Change> = Vec::new();
    let mut budget = Budget::of(&db);
    let mut raw: Vec<_> = p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw).collect();
    if load == Load::Quick {
        raw.retain(|(name, t)| t.origin.as_ref().is_some_and(|o| o.is_quick()) || !is_present(p, name, t, &db, &bases));
    }
    if let Load::Area(area) = load {
        let ours = |name: &str| p.area("tabellen", name).unwrap_or(crate::area::SHARED) == area;
        raw.retain(|(name, t)| ours(name) || !is_present(p, name, t, &db, &bases));
    }
    if let Load::Only(names) = load {
        raw.retain(|(name, t)| names.contains(name) || !is_present(p, name, t, &db, &bases));
    }
    let order = p.order().map_err(|n| format!("diese Tabellen lesen sich im Kreis: {}", n.join(", ")))?;
    progress.begin(raw.len() + order.len());
    let tests = testdata::names(&db);
    // Finding out who was deleted takes a while, so only if something came.
    let mut gone: Option<Option<crate::person::Gone>> = None;
    for (name, t) in raw {
        if tests.contains(name) {
            progress.start(name, "Testdaten".into());
            errors.retain(|(table, _), _| table != name);
            positions.remove(name);
            let mut c = testdata::load(p, name, t, db.table(name), &mut bases, budget.left(&db))?;
            progress.done(&mut c);
            c.what.apply(name, &mut db)?;
            changes.push(c);
            continue;
        }
        progress.start(name, origin(t));
        if t.origin.as_ref().is_some_and(|o| o.is_quick()) && db.table(name).is_some_and(|t| t.rows() <= KEPT) {
            // Runs every few seconds would read them from the file again, and there can be many small deliveries.
            db.load_some(name, &[0, 1], &Cancel::new()).map_err(storage)?;
        }
        let room = budget.left(&db);
        // A table that is damaged or was dropped. Whoever asks for it anew knows that.
        let lost = stored.get(name).filter(|b| db.table(name).is_none() && !b.definition.is_empty() && ![Load::Table(name), Load::Less(name)].contains(&load)).map(|b| (b.rows, b.delivery));
        // What is not known cannot be missed.
        let less = load == Load::Less(name);
        let old = db.table(name).filter(|_| !less);
        let mut c = load_raw(p, name, t, old, &mut bases, &mut errors, &mut links, &mut positions, &tests, room)?;
        if less {
            c.before = db.table(name).map(Stored::rows);
        }
        if let Some(lost) = lost {
            check_whole(name, t, lost, &c)?;
        }
        let mut is_sifted = false;
        if !(c.is_nothing() && c.warnings.is_empty()) && gone.is_none() {
            gone = Some(crate::person::Gone::of(p)?);
        }
        if let Some(Some(g)) = &gone {
            // Somebody whose data were deleted does not come back with a later delivery.
            let old = db.table(name).map_or(0, Stored::rows);
            let sifted = match &c.what {
                What::Nothing => None,
                What::All(t) => g.sift(name, t, room)?.map(|t| (t.rows(), What::All(t))),
                What::Part(removed, t) => g.sift(name, t, room)?.map(|t| (old - removed.iter().map(Range::len).sum::<usize>() + t.rows(), What::Part(removed.clone(), t))),
            };
            if let Some((rows, what)) = sifted {
                (c.after, c.what, is_sifted) = (rows, what, true);
                bases.get_mut(name).into_iter().for_each(|b| b.rows = rows as i64);
                c.warnings.push("darin stand noch einmal jemand, dessen Daten gelöscht sind. In die Datenbank kam davon nichts, aber die Lieferung selbst hat es noch".into());
            }
            c.warnings.iter_mut().for_each(|w| *w = g.text(w));
        }
        let taken = c.what.held(room);
        budget.take(taken, &mut db);
        progress.done(&mut c);
        c.what.apply(name, &mut db)?;
        if is_sifted && let (Some(b), Some(t)) = (bases.get_mut(name), db.table(name)) {
            b.delivery = last_delivery(t)?;
        }
        changes.push(c);
    }
    let mut run = Before { bases: &stored, deltas: BTreeMap::new() };
    let left = if links.is_looking() { Vec::new() } else { log::let_go(p, &tests, &known_positions, &mut positions, &links) };
    // Sources need not wait for what is computed from them.
    drop(links);
    for (name, reads) in order {
        progress.start(name, String::new());
        let room = budget.left(&db);
        let mut c = derive(p, name, &p.tables[name], &reads, &db, &mut bases, &run, room)?;
        let taken = c.what.held(room);
        budget.take(taken, &mut db);
        progress.done(&mut c);
        // Following many changes takes a lot of memory and is no faster than computing everything.
        let few = |n: usize| n <= (db.room() / 1000).max(1 << 16);
        if let (What::Part(removed, added), Some(old)) = (&c.what, db.table(name)) && few(removed.iter().map(Range::len).sum::<usize>() + added.rows()) {
            run.deltas.insert(name.into(), Delta { removed: at(old, removed).map_err(storage)?, added: added.clone() });
        }
        c.what.apply(name, &mut db)?;
        changes.push(c);
    }
    // Only now, because Stammdaten may be computed after the tables that need them.
    for c in changes.iter_mut().filter(|c| !matches!(c.what, What::Nothing)) {
        if let Some(t) = p.tables.get(&c.table) {
            c.warnings.extend(crate::allowed::warnings(p, &c.table, t, &db)?);
        }
    }
    let changed = changes.iter().filter(|c| !matches!(c.what, What::Nothing)).map(|c| c.table.clone()).collect();
    for (table, text) in crate::overlap::warnings(p, &changed, &db) {
        changes.iter_mut().filter(|c| c.table == table).for_each(|c| c.warnings.push(text.clone()));
    }
    let (mut comments, mut moved) = (review::all_comments(&db), false);
    for (name, plan) in &p.plannings {
        let (journal, schema) = (Journal::table(name), journal_schema(p, plan).ok_or("das Modell ist nicht gültig")?);
        match db.table(&journal) {
            None => {
                let what = What::All(Stored::from_rows(schema, &[]).map_err(storage)?);
                changes.push(Change { table: journal, before: None, after: 0, note: "für Eingaben".into(), warnings: Vec::new(), work: Work::default(), what });
            }
            Some(t) if !carry::fits(t, &schema) && t.rows() > 0 => {
                let mut c = carry::carry(p, name, plan, schema, t, &db)?;
                // Their places name the `Merkmale` from now on.
                moved |= review::move_comments(name, &c.before, &c.filled, &mut comments);
                c.table.load().map_err(storage)?;
                changes.push(Change { table: journal, before: Some(t.rows()), after: t.rows(), note: c.note, warnings: std::mem::take(&mut c.warnings), work: Work::default(), what: What::All(c.table) });
            }
            Some(t) if !carry::fits(t, &schema) => {
                let (before, filled) = carry::places(plan, &schema, &t.schema().fields);
                moved |= review::move_comments(name, &before, &filled, &mut comments);
                let what = What::All(Stored::from_rows(schema, &[]).map_err(storage)?);
                changes.push(Change { table: journal, before: Some(0), after: 0, note: "Spalten geändert".into(), warnings: Vec::new(), work: Work::default(), what });
            }
            Some(_) => {}
        }
    }
    // Whoever asks for new rows every few seconds does not wait for this.
    for (name, plan) in p.plannings.iter().filter(|(_, plan)| plan.foresight.is_some() && !plan.off && load != Load::Quick) {
        let v = &p.views[&plan.view.0];
        let read = |t: &str| v.tables.iter().any(|(o, _)| o == t) || v.query.as_ref().is_some_and(|q| q.sql.1.contains(t));
        let changed = changes.iter().position(|c| !c.is_nothing() && p.tables.contains_key(&c.table) && read(&c.table));
        // It is only a remark, so what goes wrong with it is no reason to stop.
        if let Some(at) = changed && let Ok(Some(m)) = crate::outlook::news(p, name, before, &db) {
            changes[at].warnings.push(m);
        }
    }
    if moved {
        changes.push(own_table(review::COMMENTS, review::comments(), &comments, &db, "Merkmale geändert")?);
    }
    if errors != known_errors || db.table(ERRORS).is_none() {
        let mut rows: Vec<_> = errors.into_values().flatten().collect();
        if let Some(g) = gone.map_or_else(|| crate::person::Gone::of(p), Ok)? {
            rows.iter_mut().flatten().for_each(|v| if let Value::Utf8(s) = v { *s = g.text(s) });
        }
        changes.push(own_table(ERRORS, error_schema(), &rows, &db, "aussortierte Zeilen")?);
    }
    if positions != known_positions {
        let mut c = own_table(POSITIONS, stream::schema(), &position_rows(&positions), &db, "merkt sich, was gelesen ist")?;
        c.warnings = left;
        changes.push(c);
    }
    if bases != stored {
        changes.push(own_table(STATE, state_schema(), &base_rows(&bases), &db, "merkt sich, was verarbeitet ist")?);
    }
    Ok(changes)
}

/// Store what was computed for the present content of `store`: everything or, after an error, nothing.
pub fn store(changes: Vec<Change>, store: &mut Store) -> Result<(), String> {
    // It would be taken for a table that does not exist yet, and what it held would be lost.
    if let Some(d) = store.damaged().first() {
        return Err(format!("nicht gespeichert: die Tabelle '{}' ist beschädigt, siehe 'jssdb check' und 'jssdb recover'", d.table));
    }
    if changes.iter().any(|c| matches!(c.what, What::All(_))) {
        let mut db = Database::default();
        db.set_room(store.database().room());
        for c in changes.iter().filter(|c| !matches!(c.what, What::Nothing)) {
            if let Some(t) = store.database().table(&c.table) {
                db.insert(&c.table, t.clone());
            }
            c.what.apply(&c.table, &mut db)?;
        }
        db.encode_text();
        db.narrow_numbers();
        let names: Vec<_> = db.tables().map(|(n, _)| n.to_string()).collect();
        let tables = names.into_iter().filter_map(|n| db.remove(&n).map(|t| (n, Some(t)))).collect();
        store.switch_tables(tables).map_err(not_stored)?;
    } else {
        let part = |c: Change| match c.what {
            What::Part(removed, added) => Some(jssdb_persist::Change { table: c.table, removed, added }),
            _ => None,
        };
        store.commit(&changes.into_iter().filter_map(part).collect::<Vec<_>>()).map_err(not_stored)?;
    }
    Ok(())
}

/// Whether the log should be folded into the table files, so that it does not grow without end. `store` leaves that to its
/// callers, because it takes long.
pub fn is_log_long(store: &Store) -> bool {
    store.log_bytes() > MAX_LOG || store.is_log_too_large()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run looks at the new delivery alone, however many came before.
    #[test]
    fn a_small_part_is_read_without_the_rest() {
        let path = std::env::temp_dir().join(format!("jssdb-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let fields = vec![Type::INTEGER.field("zahl", false), Type::TEXT.field("wort", true)];
        let row = |i: usize| vec![Value::Int64(i as i64 * 7), if i % 5 == 0 { Value::Null } else { Value::Utf8(format!("w{}", i % 300)) }];
        let rows: Vec<_> = (0..200_000).map(row).collect();
        Store::open(&path).unwrap().create_table("t", Stored::from_rows(fields, &rows).unwrap()).unwrap();
        let store = Store::open(&path).unwrap();
        let t = store.database().table("t").unwrap();
        let room = |bytes| Room { bytes, ..store.database().loading_room() };
        for (part, bytes, alone) in [(60_000..140_000, usize::MAX, true), (199_999..200_000, usize::MAX, true), (0..150_000, usize::MAX, false), (60_000..140_000, 1000, false)] {
            let some = only(t, part.clone(), room(bytes)).unwrap();
            assert!(t.columns().iter().all(|c| !c.is_loaded()), "{part:?}");
            assert_eq!(some.columns().iter().all(Column::is_loaded), alone, "{part:?} with {bytes} bytes");
            let got = rows_at(&some, &[Range { start: 0, end: some.rows() }]).unwrap();
            assert!(got == rows[part.clone()], "{part:?}");
        }
        drop(store);
        std::fs::remove_dir_all(&path).unwrap();
    }

    #[test]
    fn a_file_is_read_again_only_if_it_has_changed() {
        let path = std::env::temp_dir().join(format!("jssdb-known-{}", std::process::id()));
        let sum = |way: &str, content: &str| known_checksum(&path, way.into(), || Ok(content.into())).unwrap();
        let old = |seconds| SystemTime::now() - Duration::from_secs(seconds);
        let write = |content: &str| {
            std::fs::write(&path, content).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(old(1000)).unwrap();
        };
        // Just written, it may change again at the same time.
        std::fs::write(&path, "1").unwrap();
        assert_eq!((sum("", "one"), sum("", "two")), ("one".into(), "two".into()));
        write("1");
        std::thread::sleep(SETTLED + Duration::from_millis(200));
        assert_eq!((sum("", "one"), sum("", "two"), sum("sheet", "three")), ("one".into(), "one".into(), "three".into()));
        // Another size, and on Linux also the same size and time.
        write(if cfg!(unix) { "2" } else { "22" });
        assert_eq!(sum("", "two"), "two");
        std::fs::remove_file(&path).unwrap();
        assert!(known_checksum(&path, String::new(), || Err("gone".into())).is_err());
    }

    /// Large and small ones, some in the file and some in the log, also after rows are gone.
    #[test]
    fn deliveries_are_found_without_loading_columns() {
        let path = std::env::temp_dir().join(format!("jssdb-deliveries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let fields = vec![Type::INTEGER.field(DELIVERY, false), Type::TEXT.field(CHECKSUM, false)];
        let table = |sizes: &[(i64, usize)]| {
            let rows: Vec<_> = sizes.iter().flat_map(|(n, size)| (0..*size).map(move |_| vec![Value::Int64(*n), Value::Utf8(format!("sum {n}"))])).collect();
            Stored::from_rows(fields.clone(), &rows).unwrap()
        };
        Store::open(&path).unwrap().create_table("t", table(&[(1, 200_000), (2, 1), (3, 65_536), (4, 10), (7, 140_000)])).unwrap();
        let mut store = Store::open(&path).unwrap();
        let mut want = vec![(1, 200_000), (2, 1), (3, 65_536), (4, 10), (7, 140_000)];
        let check = |store: &Store, want: &[(i64, usize)]| {
            let t = store.database().table("t").unwrap();
            let got: Vec<_> = deliveries(t).unwrap();
            let mut end = 0;
            let want: Vec<_> = want.iter().map(|(n, size)| { end += size; (end - size..end, *n, format!("sum {n}")) }).collect();
            assert_eq!(got, want);
            assert!(t.columns().iter().all(|c| !c.is_loaded()));
        };
        check(&store, &want);
        store.append("t", &table(&[(8, 70_000), (9, 3)])).unwrap();
        want.extend([(8, 70_000), (9, 3)]);
        check(&store, &want);
        store.replace_rows("t", &[5..100_000, 200_000..200_001], &table(&[(10, 5)])).unwrap();
        want[0].1 -= 99_995;
        want.remove(1);
        want.push((10, 5));
        check(&store, &want);
        drop(store);
        std::fs::remove_dir_all(&path).unwrap();
    }
}
