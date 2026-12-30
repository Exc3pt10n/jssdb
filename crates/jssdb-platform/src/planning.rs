//! Planning: what was planned is a journal of differences, so nothing is ever overwritten and
//! every entry says who made it and when.

use crate::access::{Gate, Reach};
use crate::check::{texts, view_sql};
use crate::csv::{self, Format};
use crate::database::{ident, query};
use crate::model::{Journal, Planning, Project, Type};
use crate::runs::now;
use crate::report::{compare, today, show_measure};
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{Field, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

/// More would fit neither a screen nor a browser.
const MAX_ROWS: usize = 2000;
const MAX_ACROSS: usize = 200;

/// Values of the `Merkmale`, ordered as they are shown.
#[derive(Clone, Debug, PartialEq)]
struct Key(Vec<Value>);
impl Eq for Key {}
impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        let each = self.0.iter().zip(&other.0).map(|(a, b)| compare(a, b));
        each.fold(Ordering::Equal, Ordering::then)
    }
}

/// `ist` and one version of a plan. Both are missing where nobody said anything.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub actual: Option<i64>,
    pub plan: Option<i64>,
}

impl Cell {
    fn add(&mut self, other: Cell) -> Result<(), String> {
        let sum = |a: Option<i64>, b: Option<i64>| match (a, b) {
            (Some(a), Some(b)) => a.checked_add(b).map(Some).ok_or("eine Summe wird zu groß".to_string()),
            (a, b) => Ok(a.or(b)),
        };
        *self = Cell { actual: sum(self.actual, other.actual)?, plan: sum(self.plan, other.plan)? };
        Ok(())
    }
}

/// What a planning form shows. The last `Merkmal` runs across, unless it is the only one.
#[derive(Clone, Debug)]
pub struct Mask {
    pub rows: Vec<Field>,
    pub column: Option<Field>,
    pub measure: Field,
    /// Texts for the values of `rows` and at the end of `column`.
    pub texts: Vec<HashMap<String, String>>,
    pub across: Vec<Value>,
    /// The `Merkmale` of a row, a cell for each value of `across`, and their sum.
    pub lines: Vec<(Vec<Value>, Vec<Cell>, Cell)>,
    /// Sums below the columns, and of everything.
    pub totals: (Vec<Cell>, Cell),
}

/// Why an entry was not made.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// The value has changed since it was shown.
    Changed(String),
    Wrong(String),
}

impl From<String> for Refused {
    fn from(s: String) -> Self {
        Refused::Wrong(s)
    }
}

pub fn planning<'a>(p: &'a Project, name: &str, version: &str) -> Result<&'a Planning, String> {
    let plan = p.plannings.get(name).ok_or_else(|| format!("die Planung '{name}' gibt es nicht"))?;
    if !plan.versions.iter().any(|(v, _)| v == version) {
        return Err(format!("die Planung '{name}' hat keine Version '{version}', in die man schreiben kann"));
    }
    Ok(plan)
}

/// Sums by `Merkmale` that are not NULL.
fn sums(plan: &Planning, measure: &str, from: &str, db: &Database) -> Result<(Vec<Field>, BTreeMap<Key, i64>), String> {
    let traits: Vec<_> = plan.traits.iter().map(|(t, _)| ident(t)).collect();
    let traits = traits.join(", ");
    let result = query(&format!("SELECT {traits}, SUM({}) AS summe FROM {from} GROUP BY {traits}", ident(measure)), db)?;
    let mut out = BTreeMap::new();
    for mut row in result.rows {
        if let Some(Value::Int64(sum)) = row.pop() {
            out.insert(Key(row), sum);
        }
    }
    Ok((result.schema.fields, out))
}

fn planned(name: &str, plan: &Planning, version: &str, db: &Database) -> Result<(Vec<Field>, BTreeMap<Key, i64>), String> {
    let table = Journal::table(name);
    if db.table(&table).is_none() {
        return Err("für diese Planung gibt es noch keine Daten. Zuerst: jssdb app ausfuehren".into());
    }
    // Names of versions contain nothing to escape.
    let from = format!("{} WHERE {} = '{version}'", ident(&table), ident(Journal::VERSION));
    sums(plan, Journal::DIFFERENCE, &from, db)
}

/// The sums of `ist` for one planning. They stay right until the next run.
#[derive(Debug)]
pub struct Actual {
    sums: BTreeMap<Key, i64>,
    texts: Vec<HashMap<String, String>>,
    /// The day of the `Stammdaten`. On another one both may differ.
    pub day: i64,
}

pub fn actual(p: &Project, name: &str, db: &Database) -> Result<Actual, String> {
    let plan = p.plannings.get(name).ok_or_else(|| format!("die Planung '{name}' gibt es nicht"))?;
    let (day, needed) = (today(), plan.traits.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>());
    let from = format!("{} AS sicht", view_sql(p, &plan.view.0, &needed, day));
    let texts = needed.iter().map(|t| texts(p, t, day, db)).collect::<Result<_, _>>()?;
    Ok(Actual { sums: sums(plan, &plan.measure.0, &from, db)?.1, texts, day })
}

fn gate<'a>(p: &Project, plan: &Planning, reach: &'a Reach, db: &Database) -> Result<Gate<'a>, String> {
    let traits: Vec<_> = plan.traits.iter().map(|(t, _)| t.as_str()).collect();
    Gate::new(reach, p, &traits, today(), db)
}

/// The form, with only the cells within `reach`.
pub fn mask(p: &Project, name: &str, version: &str, actual: &Actual, reach: &Reach, db: &Database) -> Result<Mask, String> {
    let plan = planning(p, name, version)?;
    let gate = gate(p, plan, reach, db)?;
    let (mut fields, planned) = planned(name, plan, version, db)?;
    let mut cells: BTreeMap<Key, Cell> = BTreeMap::new();
    for (key, v) in &actual.sums {
        cells.entry(key.clone()).or_default().actual = Some(*v);
    }
    for (key, v) in planned {
        cells.entry(key).or_default().plan = Some(v);
    }
    cells.retain(|key, _| gate.admits(&key.0));
    let measure = Field { name: plan.measure.0.clone(), ..fields.pop().ok_or("die Kennzahl fehlt")? };
    let column = if fields.len() > 1 { fields.pop() } else { None };
    let rows = fields.len();
    let mut across: Vec<Value> = cells.keys().map(|k| k.0.get(rows).cloned().unwrap_or(Value::Null)).collect();
    across.sort_by(compare);
    across.dedup();
    if across.is_empty() && column.is_none() {
        across.push(Value::Null);
    }
    if across.len() > MAX_ACROSS {
        return Err(format!("das letzte Merkmal hat {} Werte, zu viele für Spalten. Setze ein anderes ans Ende", across.len()));
    }
    let mut lines: Vec<(Vec<Value>, Vec<Cell>, Cell)> = Vec::new();
    let mut totals = (vec![Cell::default(); across.len()], Cell::default());
    for (Key(key), cell) in cells {
        if lines.last().is_none_or(|l| l.0[..] != key[..rows]) {
            if lines.len() == MAX_ROWS {
                return Err(format!("die Planung hat mehr als {MAX_ROWS} Zeilen. Plane auf gröberen Merkmalen"));
            }
            lines.push((key[..rows].to_vec(), vec![Cell::default(); across.len()], Cell::default()));
        }
        let value = key.get(rows).unwrap_or(&Value::Null);
        let at = across.binary_search_by(|a| compare(a, value)).map_err(|_| "ein Wert fehlt in den Spalten")?;
        if let Some(line) = lines.last_mut() {
            line.1[at] = cell;
            line.2.add(cell)?;
        }
        totals.0[at].add(cell)?;
        totals.1.add(cell)?;
    }
    Ok(Mask { texts: actual.texts.clone(), rows: fields, column, measure, across, lines, totals })
}

/// One new value in a form.
#[derive(Clone, Debug)]
pub struct Entry<'a> {
    pub planning: &'a str,
    pub version: &'a str,
    /// Values of the `Merkmale` as `Field::show` writes them.
    pub key: Vec<Option<String>>,
    /// What the form showed, and what was typed. Empty means nothing, which counts as 0.
    pub seen: &'a str,
    pub new: &'a str,
    pub user: &'a str,
}

fn number(text: &str, f: &Field) -> Result<i64, String> {
    let format = Format { decimal: ',', ..Format::default() };
    let ty = Type { ty: f.ty, meaning: f.meaning };
    match csv::value(text, ty, &format) {
        Some(Value::Int64(v)) => Ok(v),
        Some(Value::Null) => Ok(0),
        _ => Err(format!("'{text}' ist kein Wert vom Typ {}. Dezimalzeichen ist das Komma", ty.name())),
    }
}

/// Write the difference to what is planned now. Durable when it returns.
pub fn enter(p: &Project, e: &Entry, reach: &Reach, store: &mut Store) -> Result<(), Refused> {
    let plan = planning(p, e.planning, e.version)?;
    let gate = gate(p, plan, reach, store.database())?;
    let (fields, planned) = planned(e.planning, plan, e.version, store.database())?;
    let (measure, traits) = fields.split_last().ok_or("die Kennzahl fehlt".to_string())?;
    if traits.len() != e.key.len() {
        return Err(Refused::Wrong("die Merkmale der Planung haben sich geändert. Lade die Seite neu".into()));
    }
    let mut key = Vec::new();
    for (f, text) in traits.iter().zip(&e.key) {
        let ty = Type { ty: f.ty, meaning: f.meaning };
        key.push(match text.as_deref().map(|t| (t, csv::value(t, ty, &Format::default()))) {
            None => Value::Null,
            Some((t, None | Some(Value::Null))) => {
                return Err(Refused::Wrong(format!("'{t}' ist kein Wert vom Typ {} für '{}'", ty.name(), f.name)));
            }
            Some((_, Some(v))) => v,
        });
    }
    // Before anything is said about the value.
    if !gate.admits(&key) {
        return Err(Refused::Wrong("für diese Merkmale hast du keine Rechte".into()));
    }
    let current = planned.get(&Key(key.clone())).copied().unwrap_or(0);
    if number(e.seen, measure)? != current {
        let now = show_measure(measure, &Value::Int64(current));
        return Err(Refused::Changed(format!("jemand hat den Wert inzwischen auf {now} geändert. Deine Eingabe wurde nicht gespeichert")));
    }
    let difference = number(e.new, measure)?.checked_sub(current).ok_or("der Wert ist zu groß".to_string())?;
    if difference != 0 {
        append(e.planning, e.version, vec![(key, difference)], e.user, store)?;
    }
    Ok(())
}

fn append(name: &str, version: &str, entries: Vec<(Vec<Value>, i64)>, user: &str, store: &mut Store) -> Result<(), String> {
    let time = Value::Int64(now());
    let text = |s: &str| Value::Utf8(s.into());
    let row = |(key, difference): (Vec<Value>, i64)| {
        let end = [Value::Int64(difference), text(user), time.clone()];
        std::iter::once(text(version)).chain(key).chain(end).collect::<Vec<_>>()
    };
    let rows: Vec<_> = entries.into_iter().map(row).collect();
    store.append_rows(&Journal::table(name), &rows).map_err(|e| format!("nicht gespeichert: {e}"))
}

/// Start a version with the values of `ist`. Only an untouched version, so that no entry is lost.
pub fn copy_actual(p: &Project, name: &str, version: &str, user: &str, store: &mut Store) -> Result<(), String> {
    let plan = planning(p, name, version)?;
    if !planned(name, plan, version, store.database())?.1.is_empty() {
        return Err(format!("in '{version}' steht schon etwas. Die Ist-Werte lassen sich nur in eine leere Version übernehmen"));
    }
    let entries: Vec<_> = actual(p, name, store.database())?.sums.into_iter().map(|(k, v)| (k.0, v)).collect();
    if entries.is_empty() {
        return Err("es gibt keine Ist-Werte".into());
    }
    append(name, version, entries, user, store)
}
