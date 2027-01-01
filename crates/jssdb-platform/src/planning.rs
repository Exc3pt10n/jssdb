//! Planning: what was planned is a journal of differences, so nothing is ever overwritten and
//! every entry says who made it and when.

use crate::disk::not_stored;
use crate::access::{Gate, Reach};
use crate::allowed;
use crate::carry;
use crate::check::{Attributes, plan_sql, texts, view_sql};
use crate::convert::{UNIT, decimals};
use crate::csv::{self, Format};
use crate::database::{ident, query};
use crate::hierarchy::Tree;
use crate::locks::Locks;
use crate::model::{Convert, Journal, Planning, Project, Type};
use crate::runs::now;
use crate::report::{compare, today, show_measure};
use crate::spread::{Basis, Grid, Question};
use crate::structure::{Form, Look, conditions};
use crate::total::Unit;
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{Field, Meaning, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

/// More would fit neither a screen nor a browser.
const MAX_ROWS: usize = 2000;
const MAX_ACROSS: usize = 200;

/// Values of the `Merkmale`, ordered as they are shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Key(pub Vec<Value>);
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
    /// Whether the shown draft changes it. Sums do not say.
    pub draft: bool,
    /// Whether the user may only look at it, or at a part of the sum.
    pub fixed: bool,
    pub unit: CellUnit,
}

/// The unit of a cell in a form.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CellUnit {
    /// All have the same, which stands in the title.
    #[default]
    Same,
    /// One of `Mask::units`.
    One(usize),
    /// There is no sum of different units.
    Several,
}

impl Cell {
    /// Show it with the opposite sign.
    pub fn turn(&mut self) -> Result<(), String> {
        for v in [&mut self.actual, &mut self.plan].into_iter().flatten() {
            *v = v.checked_neg().ok_or("ein Wert ist zu groß")?;
        }
        Ok(())
    }

    fn add(&mut self, other: Cell) -> Result<(), String> {
        let sum = |a: Option<i64>, b: Option<i64>| match (a, b) {
            (Some(a), Some(b)) => a.checked_add(b).map(Some).ok_or("eine Summe wird zu groß".to_string()),
            (a, b) => Ok(a.or(b)),
        };
        let fixed = self.fixed || other.fixed;
        let says = |c: &Cell| c.unit != CellUnit::Same && (c.unit == CellUnit::Several || c.actual.is_some_and(|v| v != 0) || c.plan.is_some_and(|v| v != 0));
        let unit = match (says(self), says(&other)) {
            (true, true) if self.unit != other.unit => {
                *self = Cell { fixed: true, unit: CellUnit::Several, ..Cell::default() };
                return Ok(());
            }
            (false, true) => other.unit,
            (true, _) => self.unit,
            (false, false) => if self.unit == CellUnit::Same { other.unit } else { self.unit },
        };
        if unit == CellUnit::Several {
            return Ok(());
        }
        *self = Cell { actual: sum(self.actual, other.actual)?, plan: sum(self.plan, other.plan)?, draft: false, fixed, unit };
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
    pub lines: Vec<FormLine>,
    /// Sums below the columns, and of everything.
    pub totals: (Vec<Cell>, Cell),
    /// Whether these are the lines of a structure, which has no sum over everything.
    pub structured: bool,
    /// With a hierarchy or a structure: which of `rows` it is, and the order of the lines with its nodes.
    pub hierarchy: Option<(usize, Vec<Place>)>,
    /// Tells whether anything planned has changed since.
    pub state: String,
    /// Whether all columns that can be planned are there, so that nobody has to add one.
    pub complete: bool,
    /// The units of cells, if they are not all the same.
    pub units: Vec<String>,
}

/// The `Merkmale`, a cell for each value across, and their sum.
pub type FormLine = (Vec<Value>, Vec<Cell>, Cell);

/// A line of a form with a hierarchy, with its depth in that.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// One of `Mask::lines`.
    Line(usize, usize),
    Node(NodeLine),
}

/// The sums of a node over everything that comes after the hierarchy in the rows, or a line of a
/// structure.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeLine {
    /// The `Merkmale` before the hierarchy.
    pub before: Vec<Value>,
    pub name: String,
    pub label: String,
    pub level: usize,
    pub cells: Vec<Cell>,
    pub total: Cell,
    /// How a computed line shows its numbers.
    pub look: Option<Look>,
    /// Whether it is made of other lines, so that nobody can enter it.
    pub computed: bool,
}

impl NodeLine {
    pub fn add(&mut self, line: &FormLine) -> Result<(), String> {
        self.cells.iter_mut().zip(&line.1).try_for_each(|(sum, c)| sum.add(*c))?;
        self.total.add(line.2)
    }
}

/// Why an entry was not made.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// The value has changed since it was shown.
    Changed(String),
    Wrong(String),
    /// A sum can be spread, but by what has to be said first.
    Basis(Question),
}

impl From<String> for Refused {
    fn from(s: String) -> Self {
        Refused::Wrong(s)
    }
}

/// The name under which the journal keeps what `user` has changed in a version for themselves. It
/// stands for the version with these changes wherever a version is asked for.
pub fn draft(version: &str, user: &str) -> String {
    format!("{version}/{user}")
}

/// The version that everybody sees.
pub fn base(version: &str) -> &str {
    version.split_once('/').map_or(version, |(v, _)| v)
}

pub fn planning<'a>(p: &'a Project, name: &str, version: &str) -> Result<&'a Planning, String> {
    let plan = p.plannings.get(name).ok_or_else(|| format!("die Planung '{name}' gibt es nicht"))?;
    if !plan.writable().any(|v| v == base(version)) {
        return Err(format!("die Planung '{name}' hat keine Version '{version}', in die man schreiben kann"));
    }
    Ok(plan)
}

/// Refuses a planning whose `Merkmale` have changed since the last run.
fn current(name: &str, plan: &Planning, db: &Database) -> Result<(), String> {
    carry::is_current(name, plan.traits.iter().map(|t| t.0.as_str()), db)
}

/// Sums by `Merkmale` that are not NULL.
fn sums(plan: &Planning, measure: &str, from: &str, db: &Database) -> Result<(Vec<Field>, BTreeMap<Key, i64>), String> {
    let traits: Vec<_> = plan.traits.iter().map(|(t, _)| t.as_str()).collect();
    grouped(&traits, measure, from, db)
}

fn grouped(traits: &[&str], measure: &str, from: &str, db: &Database) -> Result<(Vec<Field>, BTreeMap<Key, i64>), String> {
    let traits: Vec<_> = traits.iter().map(|t| ident(t)).collect();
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

pub fn planned(name: &str, plan: &Planning, version: &str, db: &Database) -> Result<(Vec<Field>, BTreeMap<Key, i64>), String> {
    let table = Journal::table(name);
    if db.table(&table).is_none() {
        return Err("für diese Planung gibt es noch keine Daten. Zuerst: jssdb app ausfuehren".into());
    }
    current(name, plan, db)?;
    let mut layers = plan.layers(base(version));
    if version != base(version) {
        layers.push(version);
    }
    layer_sums(name, plan, &layers, db)
}

/// The sums of only these layers.
fn layer_sums(name: &str, plan: &Planning, layers: &[&str], db: &Database) -> Result<(Vec<Field>, BTreeMap<Key, i64>), String> {
    let table = Journal::table(name);
    let layers: Vec<_> = layers.iter().map(|v| format!("'{}'", v.replace('\'', "''"))).collect();
    let from = format!("{} WHERE {} IN ({})", ident(&table), ident(Journal::VERSION), layers.join(", "));
    sums(plan, Journal::DIFFERENCE, &from, db)
}

/// What a version plans, by `Merkmale` that need not be those of the planning. Only the rows that
/// meet the SQL condition `within` count, which reads the `Merkmale` in `more`.
pub fn planned_by(p: &Project, name: &str, version: &str, by: &[&str], (within, more): (&str, &[&str]), (day, reach): (i64, &Reach), db: &Database) -> Result<BTreeMap<Key, i64>, String> {
    let plan = planning(p, name, version)?;
    current(name, plan, db)?;
    let needed: Vec<_> = by.iter().chain(more).copied().collect();
    let from = plan_sql(p, name, plan, &plan.layers(version), &needed, day, reach);
    grouped(by, Journal::DIFFERENCE, &format!("{from} AS sicht WHERE {within}"), &reach.with_lists(p, db)?).map(|r| r.1)
}

/// The same with the unit of each sum, which `unit` says for every row.
pub fn planned_with_unit(p: &Project, name: &str, version: &str, (by, unit, convert): (&[&str], &str, Option<&Convert>), (within, more): (&str, &[&str]), (day, reach): (i64, &Reach), db: &Database) -> Result<BTreeMap<Key, (i64, Unit)>, String> {
    let more: Vec<_> = more.iter().copied().chain((!by.contains(&unit)).then_some(unit)).collect();
    let split: Vec<_> = by.iter().copied().chain((!by.contains(&unit)).then_some(unit)).collect();
    let at = split.iter().position(|t| *t == unit).unwrap_or(0);
    let mut out: BTreeMap<Key, (i64, Unit)> = BTreeMap::new();
    let plan = planning(p, name, version)?;
    current(name, plan, db)?;
    let mut needed: Vec<_> = by.iter().chain(&more).copied().collect();
    let from = match convert {
        None => plan_sql(p, name, plan, &plan.layers(version), &needed, day, reach),
        Some(c) => {
            needed.retain(|n| *n != UNIT);
            needed.extend(c.needs(p));
            let places = p.measure(&plan.view.0, &plan.measure.0).and_then(|f| decimals(f.ty));
            c.sql(p, &plan_sql(p, name, plan, &plan.layers(version), &needed, day, reach), &needed, &[(Journal::DIFFERENCE, places)], day)?
        }
    };
    for (Key(mut key), v) in grouped(&split, Journal::DIFFERENCE, &format!("{from} AS sicht WHERE {within}"), &reach.with_lists(p, db)?)?.1 {
        let of = key[at].clone();
        key.truncate(by.len());
        let sum = out.entry(Key(key)).or_insert((0, Unit::Nothing));
        sum.0 = sum.0.checked_add(v).ok_or("eine Summe wird zu groß")?;
        // Nothing is left of an entry that was taken back.
        if v != 0 {
            sum.1 = std::mem::replace(&mut sum.1, Unit::Nothing).with(Unit::One(of));
        }
    }
    Ok(out)
}

/// The unit of planned values, if it is not the same for all.
pub struct PlanUnits {
    attributes: Attributes,
    name: String,
    field: Field,
}

impl PlanUnits {
    pub fn read(p: &Project, plan: &Planning, db: &Database) -> Result<Option<PlanUnits>, String> {
        let Some(name) = p.figure(&plan.view.0, &plan.measure.0).and_then(|f| f.unit) else { return Ok(None) };
        let traits: Vec<_> = plan.traits.iter().map(|(t, _)| t.as_str()).collect();
        let field = p.traits.get(&name).map_or(Type::TEXT, |t| t.ty).field("einheit", true);
        Ok(Some(PlanUnits { attributes: Attributes::read(p, &traits, today(), db)?, name, field }))
    }

    pub fn of(&self, key: &[Value]) -> String {
        self.attributes.of(key).get(self.name.as_str()).map_or_else(|| Unit::UNKNOWN.into(), |v| self.field.show(v))
    }

    /// Whether these are not all the same.
    fn differ<'a>(&self, mut keys: impl Iterator<Item = &'a Key>) -> bool {
        let first = keys.next().map(|k| self.of(&k.0));
        first.is_some_and(|f| keys.any(|k| self.of(&k.0) != f))
    }
}

const MIXED: &str = "in dieser Summe stecken verschiedene Einheiten, deshalb lässt sie sich nicht verteilen. Ändere die Werte darunter";

const BESIDE: &str = "diese Werte gehören nicht zu der Planung, sie ist auf andere begrenzt";

/// What a draft changes.
fn drafted(name: &str, plan: &Planning, version: &str, db: &Database) -> Result<BTreeMap<Key, i64>, String> {
    if version == base(version) {
        return Ok(BTreeMap::new());
    }
    let mut out = layer_sums(name, plan, &[version], db)?.1;
    out.retain(|_, v| *v != 0);
    Ok(out)
}

/// A short name for what is planned in the cells that somebody sees.
fn state<'a>(planned: impl Iterator<Item = (&'a Key, &'a i64)>) -> String {
    let mut hash = DefaultHasher::new();
    // Something that adds up to 0 looks different from nothing, but reads the same.
    for (key, v) in planned.filter(|(_, v)| **v != 0) {
        format!("{key:?}{v}").hash(&mut hash);
    }
    format!("{:016x}", hash.finish())
}

/// The sums of `ist` for one planning. They stay right until the next run.
#[derive(Debug)]
pub struct Actual {
    pub sums: BTreeMap<Key, i64>,
    pub(crate) texts: Vec<HashMap<String, String>>,
    /// The day of the `Stammdaten`. On another one both may differ.
    pub day: i64,
    /// From when to when values were booked, for a planning with a forecast.
    pub(crate) booked: crate::outlook::Booked,
}

pub fn actual(p: &Project, name: &str, db: &Database) -> Result<Actual, String> {
    let plan = p.plannings.get(name).ok_or_else(|| format!("die Planung '{name}' gibt es nicht"))?;
    current(name, plan, db)?;
    read_actual(p, plan, db)
}

/// The same for a planning whose journal may not be there yet.
pub fn read_actual(p: &Project, plan: &Planning, db: &Database) -> Result<Actual, String> {
    let (day, needed) = (today(), plan.traits.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>());
    let read: Vec<_> = needed.iter().copied().chain(plan.filters.iter().map(|f| f.0.as_str())).collect();
    let limits = conditions(p, &plan.filters, day)?.into_iter().map(|c| format!(" AND {c}")).collect::<String>();
    let from = format!("{} AS sicht WHERE 1 = 1{limits}", view_sql(p, &plan.view.0, &read, day, &Reach::All));
    let texts = needed.iter().map(|t| texts(p, t, day, db)).collect::<Result<_, _>>()?;
    let sums = sums(plan, &plan.measure.0, &from, db)?.1;
    let booked = plan.foresight.as_ref().map_or_else(Default::default, |_| crate::outlook::booked(p, plan, &sums, db));
    Ok(Actual { sums, texts, day, booked })
}

pub fn gate<'a>(p: &Project, plan: &'a Planning, reach: &'a Reach, db: &Database) -> Result<Gate<'a>, String> {
    let traits: Vec<_> = plan.traits.iter().map(|(t, _)| t.as_str()).collect();
    Gate::new(reach, &plan.filters, p, &traits, today(), db)
}

/// Whether a form with these keys can be shown, where the first `traits` values make a row.
pub fn fits_form<'a>(keys: impl Iterator<Item = &'a Vec<Value>>, traits: usize) -> Result<(), String> {
    let down = traits.saturating_sub(1).max(1);
    let (mut rows, mut across) = (BTreeSet::new(), BTreeSet::new());
    for key in keys {
        rows.insert(Key(key[..down].to_vec()));
        across.insert(Key(key[down..].to_vec()));
    }
    if rows.len() > MAX_ROWS || across.len() > MAX_ACROSS {
        return Err(format!(
            "danach hätte die Planung {} Zeilen und {} Spalten. Höchstens {MAX_ROWS} und {MAX_ACROSS} lassen sich anzeigen", rows.len(), across.len()));
    }
    Ok(())
}

/// The values of the last `Merkmal` that can be planned, if the model names them all.
fn all_open(p: &Project, plan: &Planning) -> Option<Vec<Value>> {
    let last = p.traits.get(&plan.traits.last()?.0)?;
    last.allowed.as_ref()?.within(plan.open()?, MAX_ACROSS)
}

/// The form, with only the cells within `reach`, for somebody who may change them all.
pub fn mask(p: &Project, name: &str, version: &str, actual: &Actual, reach: &Reach, db: &Database) -> Result<Mask, String> {
    mask_of(p, name, version, actual, (reach, reach), db)
}

/// The form, with only the cells within `reach`. Those beyond `change` are fixed.
pub fn mask_of(p: &Project, name: &str, version: &str, actual: &Actual, (reach, change): (&Reach, &Reach), db: &Database) -> Result<Mask, String> {
    let plan = planning(p, name, version)?;
    let open = if change == reach && plan.filters.is_empty() { None } else { Some(self::gate(p, plan, change, db)?) };
    let gate = gate(p, plan, reach, db)?;
    let (mut fields, planned) = planned(name, plan, version, db)?;
    let mut cells: BTreeMap<Key, Cell> = BTreeMap::new();
    for (key, v) in &actual.sums {
        cells.entry(key.clone()).or_default().actual = Some(*v);
    }
    let state = state(planned.iter().filter(|(k, _)| gate.admits(&k.0)));
    for (key, v) in planned {
        cells.entry(key).or_default().plan = Some(v);
    }
    for key in drafted(name, plan, version, db)?.into_keys() {
        cells.entry(key).or_default().draft = true;
    }
    cells.retain(|key, _| gate.admits(&key.0) && plan.shows(&key.0));
    // Rows and columns with nothing but zeros are left over from entries that were taken back.
    let last = fields.len().saturating_sub(2);
    let says = |c: &Cell| c.actual.is_some() || c.draft || c.plan.is_some_and(|v| v != 0);
    let (mut full_rows, mut full_columns) = (BTreeSet::new(), BTreeSet::new());
    for (Key(key), _) in cells.iter().filter(|(_, c)| says(c)) {
        full_rows.insert(Key(key[..last.max(1)].to_vec()));
        full_columns.insert(Key(key[last..].to_vec()));
    }
    cells.retain(|Key(k), _| full_rows.contains(&Key(k[..last.max(1)].to_vec())) && full_columns.contains(&Key(k[last..].to_vec())));
    let measure = Field { name: plan.measure.0.clone(), ..fields.pop().ok_or("die Kennzahl fehlt")? };
    let column = if fields.len() > 1 { fields.pop() } else { None };
    let rows = fields.len();
    let mut across: Vec<Value> = cells.keys().map(|k| k.0.get(rows).cloned().unwrap_or(Value::Null)).collect();
    let planned = if column.is_some() { all_open(p, plan) } else { None };
    let complete = planned.is_some();
    across.extend(planned.unwrap_or_default());
    across.sort_by(compare);
    across.dedup();
    if across.is_empty() && column.is_none() {
        across.push(Value::Null);
    }
    if across.len() > MAX_ACROSS {
        return Err(format!("das letzte Merkmal hat {} Werte, zu viele für Spalten. Setze ein anderes ans Ende", across.len()));
    }
    if let Some(open) = &open {
        cells.iter_mut().for_each(|(k, c)| c.fixed = !open.admits(&k.0));
    }
    let of_plan = PlanUnits::read(p, plan, db)?;
    let mut units: Vec<String> = Vec::new();
    let mut unit = |key: &[Value]| of_plan.as_ref().map_or(CellUnit::Same, |u| {
        let shown = u.of(key);
        CellUnit::One(units.iter().position(|o| *o == shown).unwrap_or_else(|| {
            units.push(shown);
            units.len() - 1
        }))
    });
    cells.iter_mut().for_each(|(k, c)| c.unit = unit(&k.0));
    let mut lines: Vec<FormLine> = Vec::new();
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
    let hierarchy = match &plan.hierarchy {
        Some((h, _)) => {
            let at = plan.traits.iter().position(|(t, _)| t == p.base(h)).filter(|at| *at < rows).ok_or("die Hierarchie passt nicht zu den Zeilen")?;
            Some((at, places(&lines, at, &Tree::read(p, h, today(), db)?)?))
        }
        None => None,
    };
    let form = Form::read(p, plan, db)?;
    let hierarchy = match &form {
        Some(f) => Some((f.at, f.places(&mut lines, &measure)?)),
        None => hierarchy,
    };
    // Nothing is there yet, so it does not count for the sums, but nobody may enter it either.
    if open.is_some() || of_plan.is_some() {
        for (key, cells, _) in &mut lines {
            for (c, v) in cells.iter_mut().zip(&across) {
                let key: Vec<_> = key.iter().chain(column.is_some().then_some(v)).cloned().collect();
                c.fixed = open.as_ref().is_some_and(|o| !o.admits(&key));
                c.unit = unit(&key);
            }
        }
    }
    Ok(Mask { structured: form.is_some(), hierarchy, texts: actual.texts.clone(), rows: fields, column, measure, across, lines, totals, state, complete, units })
}

/// The lines in the order of a hierarchy, below each value of the `Merkmale` before it.
fn places(lines: &[FormLine], at: usize, tree: &Tree) -> Result<Vec<Place>, String> {
    let mut out = Vec::new();
    let mut from = 0;
    while from < lines.len() {
        let before = &lines[from].0[..at];
        let count = lines[from..].iter().take_while(|l| l.0[..at] == *before).count();
        let group = from..from + count;
        let mut present: Vec<Value> = lines[group.clone()].iter().map(|l| l.0[at].clone()).collect();
        present.dedup();
        for step in tree.steps(&present) {
            let inside = group.clone().filter(|i| step.values.contains(&lines[*i].0[at]));
            let Some((name, label)) = step.node else {
                out.extend(inside.map(|i| Place::Line(i, step.level)));
                continue;
            };
            let mut node = NodeLine { before: before.to_vec(), name, label, level: step.level, cells: vec![Cell::default(); lines[from].1.len()], total: Cell::default(), look: None, computed: false };
            for i in inside {
                node.add(&lines[i])?;
            }
            out.push(Place::Node(node));
        }
        from += count;
    }
    Ok(out)
}

/// One line of the journal: the `Merkmale`, the difference, and the value after it.
pub type Written = (Vec<Value>, i64, i64);

/// What an entry did.
#[derive(Clone, Debug)]
pub struct Done {
    pub message: String,
    pub entries: Vec<Written>,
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
        _ => {
            let places = text.trim().rsplit_once(',').map_or(0, |(_, p)| p.len());
            let hint = match f.meaning {
                Meaning::Decimal(most) if places > most as usize => format!(". Erlaubt sind höchstens {most} Nachkommastellen"),
                _ if text.contains('.') => ". Dezimalzeichen ist das Komma".into(),
                _ => String::new(),
            };
            Err(format!("'{text}' ist kein Wert vom Typ {}{hint}", ty.name()))
        }
    }
}

/// The value of one `Merkmal` of a planning, as somebody typed it.
pub fn trait_value(p: &Project, name: &str, text: &str) -> Result<Value, String> {
    let ty = p.traits.get(name).ok_or_else(|| format!("das Merkmal '{name}' gibt es nicht"))?.ty;
    csv::value(text, ty, &Format::default()).ok_or_else(|| format!("'{text}' ist kein Wert vom Typ {} für '{name}'", ty.name()))
}

/// The values of an entry. Where `all` is true there is none.
fn values(traits: &[Field], key: &[Option<String>], all: &[bool]) -> Result<Vec<Option<Value>>, String> {
    if traits.len() != key.len() || traits.len() != all.len() {
        return Err("die Merkmale der Planung haben sich geändert. Lade die Seite neu".into());
    }
    let mut out = Vec::new();
    for ((f, text), all) in traits.iter().zip(key).zip(all) {
        let ty = Type { ty: f.ty, meaning: f.meaning };
        out.push(match text.as_deref().map(|t| (t, csv::value(t, ty, &Format::default()))) {
            _ if *all => None,
            None => Some(Value::Null),
            Some((t, None | Some(Value::Null))) => return Err(format!("'{t}' ist kein Wert vom Typ {} für '{}'", ty.name(), f.name)),
            Some((_, v)) => v,
        });
    }
    Ok(out)
}

/// What somebody typed or read, with the sign that it has in the journal.
fn signed(text: &str, turned: bool, f: &Field) -> Result<i64, String> {
    let v = number(text, f)?;
    if turned { v.checked_neg().ok_or_else(|| "der Wert ist zu groß".into()) } else { Ok(v) }
}

/// Refuse an entry if the user has seen something else than `current`. `turned` tells whether the
/// form shows it with the opposite sign.
fn unchanged(seen: &str, measure: &Field, mut current: i64, turned: bool) -> Result<(), Refused> {
    if turned {
        current = current.checked_neg().ok_or("der Wert ist zu groß".to_string())?;
    }
    if number(seen, measure)? == current {
        return Ok(());
    }
    let now = show_measure(measure, &Value::Int64(current));
    Err(Refused::Changed(format!("jemand hat den Wert inzwischen auf {now} geändert. Deine Eingabe wurde nicht gespeichert")))
}

/// Split a total in proportion to weights, exactly to the last digit. `None` if they say nothing
/// about proportions: all are 0, or negative and positive ones cancel each other out so far that small
/// parts of a sum would become large. Some deductions beside revenue are no reason to refuse.
pub fn split(total: i64, weights: &[i64]) -> Option<Vec<i64>> {
    let sum: i128 = weights.iter().map(|w| i128::from(*w)).sum();
    let size: i128 = weights.iter().map(|w| i128::from(*w).abs()).sum();
    if sum == 0 || (sum.abs() != size && 2 * sum.abs() <= size) {
        return None;
    }
    // Each share is rounded down. What is left goes to those that lost most.
    let (sum, sign) = (sum.abs(), sum.signum());
    let exact = |w: &i64| i128::from(total) * i128::from(*w) * sign;
    let mut shares: Vec<i128> = weights.iter().map(|w| exact(w).div_euclid(sum)).collect();
    let left = i128::from(total) - shares.iter().sum::<i128>();
    let mut order: Vec<usize> = (0..weights.len()).filter(|i| weights[*i] != 0).collect();
    order.sort_by_key(|i| std::cmp::Reverse(exact(&weights[*i]).rem_euclid(sum)));
    for i in order.into_iter().take(usize::try_from(left).ok()?) {
        shares[i] += 1;
    }
    shares.into_iter().map(|s| i64::try_from(s).ok()).collect()
}

/// Tells which values of the `Merkmale` a sum contains.
type Holds<'a> = Box<dyn Fn(&[Value]) -> bool + 'a>;

/// Set a sum and spread it over the cells below, all or nothing. `all` tells over which `Merkmale`
/// the sum goes. The shares follow the plan, or `ist` where nothing is planned. If there are no
/// cells yet, as in a new month, they follow those of the other months. A key where `all` is true
/// is a node of the hierarchy: the sum goes only over the values below it. If the plan or `ist` lack
/// some of the months to fill, nothing is saved, and `Refused::Basis` says what there is to choose from.
pub fn spread(p: &Project, e: &Entry, all: &[bool], actual: &Actual, reach: &Reach, store: &mut Store) -> Result<Done, Refused> {
    spread_by(p, e, (all, None), actual, reach, store)
}

/// The same, by what somebody has chosen.
pub fn spread_by(p: &Project, e: &Entry, (all, chosen): (&[bool], Option<Basis>), actual: &Actual, reach: &Reach, store: &mut Store) -> Result<Done, Refused> {
    let plan = planning(p, e.planning, e.version)?;
    let gate = gate(p, plan, reach, store.database())?;
    let (fields, planned) = planned(e.planning, plan, e.version, store.database())?;
    let (measure, traits) = fields.split_last().ok_or("die Kennzahl fehlt".to_string())?;
    let wanted = values(traits, &e.key, all)?;
    let nodes: Vec<_> = e.key.iter().enumerate().filter_map(|(i, k)| Some((i, k.as_deref().filter(|_| all[i])?))).collect();
    let form = Form::read(p, plan, store.database())?;
    let tree = match (&plan.hierarchy, &nodes[..]) {
        (_, []) => None,
        _ if form.is_some() => None,
        (Some((h, _)), [(at, _)]) if plan.traits[*at].0 == p.base(h) => Some(Tree::read(p, h, today(), store.database())?),
        _ => return Err(Refused::Wrong("die Hierarchie der Planung hat sich geändert. Lade die Seite neu".into())),
    };
    let lost = |node: &str| format!("den Knoten '{node}' gibt es nicht mehr. Lade die Seite neu");
    let mut turned = false;
    let below_node: Option<Holds> = match (&tree, &form, nodes.first()) {
        (Some(tree), _, Some((at, node))) => {
            let (at, holds) = (*at, tree.below(node).ok_or_else(|| lost(node))?);
            Some(Box::new(move |key| holds(&key[at])))
        }
        (_, Some(form), Some((at, node))) => {
            let (holds, sign) = form.line(node).filter(|_| *at == form.at).ok_or_else(|| lost(node))?;
            turned = sign;
            Some(Box::new(holds))
        }
        // The sum of one row, or of all of them, which has the sign of the journal.
        (_, Some(form), None) => {
            let row: Option<Vec<Value>> = wanted[..plan.down()].iter().cloned().collect();
            turned = row.is_some_and(|r| form.turned(&r));
            None
        }
        _ => None,
    };
    let mut cells: BTreeMap<&Key, (i64, i64)> = BTreeMap::new();
    for (key, v) in &planned {
        cells.entry(key).or_default().0 = *v;
    }
    for (key, v) in &actual.sums {
        cells.entry(key).or_default().1 = *v;
    }
    cells.retain(|key, _| gate.admits(&key.0) && plan.shows(&key.0) && below_node.as_ref().is_none_or(|holds| holds(&key.0)));
    let fits = |key: &Key| key.0.iter().zip(&wanted).all(|(v, w)| w.as_ref().is_none_or(|w| w == v));
    let mut below: BTreeMap<Key, (i64, i64)> = cells.iter().filter(|(k, _)| fits(k)).map(|(k, c)| ((*k).clone(), *c)).collect();
    let units = PlanUnits::read(p, plan, store.database())?;
    let mixed = |below: &BTreeMap<Key, (i64, i64)>| units.as_ref().is_some_and(|u| u.differ(below.iter().filter(|(_, c)| **c != (0, 0)).map(|(k, _)| k)));
    if mixed(&below) {
        return Err(Refused::Wrong(MIXED.into()));
    }
    let current = below.keys().filter_map(|k| planned.get(k)).try_fold(0i64, |a, b| a.checked_add(*b)).ok_or("eine Summe wird zu groß".to_string())?;
    unchanged(e.seen, measure, current, turned)?;
    // What is locked stays, and the others make up the rest.
    let locks = Locks::read(e.planning, plan, e.version, store.database());
    let (found, first) = (below.len(), below.keys().next().cloned());
    let (mut fixed, mut kept) = (0i64, 0);
    below.retain(|key, _| {
        let locked = locks.holds(&key.0);
        if locked {
            fixed = fixed.saturating_add(planned.get(key).copied().unwrap_or(0));
            kept += usize::from(locks.by_hand(&key.0));
        }
        !locked
    });
    let kept = if kept > 0 { format!(" Gesperrt und deshalb geblieben: {kept}.") } else { String::new() };
    let total = signed(e.new, turned, measure)?.checked_sub(fixed).ok_or("der Wert ist zu groß".to_string())?;
    // The months to fill: the one that was asked for, or all that the model names.
    let months = match wanted.last() {
        Some(Some(v)) => Some(vec![v.clone()]),
        _ => all_open(p, plan),
    };
    let months: Vec<Value> = months.into_iter().flatten().filter(|v| !locks.holds(std::slice::from_ref(v))).collect();
    let seen = |sums: &'_ BTreeMap<Key, i64>| -> BTreeMap<Key, i64> { sums.iter().filter(|(k, _)| gate.admits(&k.0)).map(|(k, v)| (k.clone(), *v)).collect() };
    let grid = if months.is_empty() { None } else {
        let (plans, actuals) = (seen(&planned), seen(&actual.sums));
        let within = |key: &[Value]| key.iter().zip(&wanted).all(|(v, w)| w.as_ref().is_none_or(|w| w == v)) && below_node.as_ref().is_none_or(|holds| holds(key));
        let open = |key: &[Value]| gate.admits(key) && plan.shows(key) && !locks.holds(key);
        Grid::new(p, plan, &months, [&plans.iter().map(|(k, v)| (k, *v)).collect(), &actuals.iter().map(|(k, v)| (k, *v)).collect()], within, open)
    };
    // What has a value now counts too, or euros that were entered could become dollars.
    let valued: Vec<Key> = below.iter().filter(|(_, c)| **c != (0, 0)).map(|(k, _)| k.clone()).collect();
    let one_unit = |grid: &Grid, w: &[i64]| units.as_ref().is_none_or(|u| !u.differ(grid.cells.keys().zip(w).filter(|(_, w)| **w != 0).map(|(k, _)| k).chain(&valued)));
    let basis = match (&grid, chosen) {
        (Some(grid), None) => grid.choose(|w| split(total, w).is_some() && one_unit(grid, w)).map_err(Refused::Basis)?,
        (_, chosen) => chosen,
    };
    // Only what nobody has used yet can be a typing error of this moment.
    let typed = |db: &Database| -> Result<(), Refused> {
        for (i, v) in wanted.iter().enumerate() {
            if let Some(v) = v && !planned.keys().chain(actual.sums.keys()).any(|k| k.0[i] == *v) {
                check(p, &traits[i].name, v, reach, db)?;
            }
        }
        Ok(())
    };
    // The plan and `ist` go on below, unless they were chosen although they have gaps.
    if let (Some(grid), Some(basis)) = (grid, basis) && (chosen.is_some() || !matches!(basis, Basis::Plan | Basis::Actual)) {
        let weights = grid.weights(basis);
        let shares = split(total, &weights).ok_or("danach lässt sich die Summe nicht mehr verteilen. Gib sie noch einmal ein".to_string())?;
        if !one_unit(&grid, &weights) {
            return Err(Refused::Wrong(MIXED.into()));
        }
        typed(store.database())?;
        let mut to: BTreeMap<Key, i64> = below.into_keys().map(|k| (k, 0)).collect();
        to.extend(grid.cells.into_keys().zip(shares));
        return write(p, e, (basis.how(), ""), to, &planned, &kept, store);
    }
    if chosen.is_some() {
        return Err(Refused::Wrong("hier lässt sich nicht wählen, wonach verteilt wird".into()));
    }
    // Zeros are left of entries that were taken back. The form hides them, so they must not get all of a sum.
    let zeros = if below.iter().all(|(k, c)| *c == (0, 0) && !actual.sums.contains_key(k)) { std::mem::take(&mut below) } else { BTreeMap::new() };
    let new = below.is_empty();
    if new {
        // The columns to fill: the one that was asked for, or all that the model names.
        let columns = match wanted.last() {
            Some(Some(v)) if plan.traits.len() > 1 => {
                if locks.holds(std::slice::from_ref(v)) {
                    return Err(Refused::Wrong(locks.reason(Some(&Key(vec![v.clone()]))).into()));
                }
                Some(vec![v.clone()])
            }
            Some(None) if plan.traits.len() > 1 => {
                let open = all_open(p, plan).map(|all| all.into_iter().filter(|v| !locks.holds(std::slice::from_ref(v))).collect::<Vec<_>>());
                open.filter(|all| !all.is_empty())
            }
            _ => None,
        };
        if columns.is_none() && found > 0 && zeros.is_empty() {
            return Err(Refused::Wrong(locks.reason(first.as_ref()).into()));
        }
        typed(store.database())?;
        // The same rows in other columns say more than other rows.
        let down = if columns.is_some() { wanted.len() - 1 } else { 0 };
        let same = |key: &Key| key.0[..down].iter().zip(&wanted).all(|(v, w)| w.as_ref().is_none_or(|w| w == v));
        let any = cells.keys().any(|k| same(k));
        // Without columns to fill, the zeros say best where the values belong.
        let others = columns.is_some() || zeros.is_empty();
        for (key, c) in cells.into_iter().filter(|(k, _)| others && (!any || same(k))) {
            let mut moved: Vec<Value> = key.0.iter().zip(&wanted).map(|(v, w)| w.as_ref().unwrap_or(v).clone()).collect();
            for column in columns.iter().flatten().map(Some).chain(columns.is_none().then_some(None)) {
                if let (Some(to), Some(v)) = (moved.last_mut(), column) {
                    to.clone_from(v);
                }
                if gate.admits(&moved) && plan.shows(&moved) && !locks.holds(&moved) {
                    let sum = below.entry(Key(moved.clone())).or_default();
                    *sum = sum.0.checked_add(c.0).zip(sum.1.checked_add(c.1)).ok_or("eine Summe wird zu groß".to_string())?;
                }
            }
        }
        if below.is_empty() {
            below = zeros;
        }
    }
    if below.is_empty() {
        return Err(Refused::Wrong("hier gibt es keine Werte, auf die sich die Summe verteilen ließe".into()));
    }
    if units.as_ref().is_some_and(|u| u.differ(below.keys())) {
        // Zeros of another unit get nothing.
        below.retain(|_, c| *c != (0, 0));
        if below.is_empty() || mixed(&below) {
            return Err(Refused::Wrong(MIXED.into()));
        }
    }
    let (plans, actuals): (Vec<i64>, Vec<i64>) = below.values().copied().unzip();
    let ways = [(plans, "wie der bisherige Plan"), (actuals, "wie das Ist"), (vec![1; below.len()], "gleichmäßig")];
    let (shares, how) = ways.iter().find_map(|(w, how)| Some((split(total, w)?, how))).ok_or("der Wert ist zu groß".to_string())?;
    let other = if new { ", mit den Anteilen der übrigen Zeilen oder Spalten" } else { "" };
    write(p, e, (how, other), below.into_keys().zip(shares).collect(), &planned, &kept, store)
}

/// Save the shares of a sum.
fn write(p: &Project, e: &Entry, (how, other): (&str, &str), shares: BTreeMap<Key, i64>, planned: &BTreeMap<Key, i64>, kept: &str, store: &mut Store) -> Result<Done, Refused> {
    let mut entries = Vec::new();
    for (key, share) in shares {
        let before = planned.get(&key).copied().unwrap_or(0);
        let difference = share.checked_sub(before).ok_or("der Wert ist zu groß".to_string())?;
        if difference != 0 {
            entries.push((key.0, difference, share));
        }
    }
    let count = entries.len();
    if count > 0 {
        append(p, e.planning, e.version, &entries, e.user, store)?;
    }
    Ok(Done { message: format!("Verteilt {how}{other}. Geänderte Werte: {count}.{kept}"), entries })
}

/// Refuse a value that the `Merkmal` must not have.
fn check(p: &Project, name: &str, v: &Value, reach: &Reach, db: &Database) -> Result<(), Refused> {
    match allowed::refused(p, name, [v.clone()], db)?.first() {
        None => Ok(()),
        // What was probably meant may be a value that others must not know of.
        Some(v) => Err(Refused::Wrong(allowed::reason(p, name, v, *reach == Reach::All, db))),
    }
}

/// Write the difference to what is planned now. Durable when it returns.
pub fn enter(p: &Project, e: &Entry, reach: &Reach, store: &mut Store) -> Result<Done, Refused> {
    let plan = planning(p, e.planning, e.version)?;
    let gate = gate(p, plan, reach, store.database())?;
    let (fields, planned) = planned(e.planning, plan, e.version, store.database())?;
    let (measure, traits) = fields.split_last().ok_or("die Kennzahl fehlt".to_string())?;
    let key: Vec<Value> = values(traits, &e.key, &vec![false; e.key.len()])?.into_iter().flatten().collect();
    if !gate.holds(&key) {
        return Err(Refused::Wrong(BESIDE.into()));
    }
    // Before anything is said about the value.
    if !gate.admits(&key) {
        return Err(Refused::Wrong("für diese Merkmale hast du keine Rechte".into()));
    }
    let current = planned.get(&Key(key.clone())).copied().unwrap_or(0);
    let turned = Form::read(p, plan, store.database())?.is_some_and(|f| f.turned(&key));
    unchanged(e.seen, measure, current, turned)?;
    let new = signed(e.new, turned, measure)?;
    let difference = new.checked_sub(current).ok_or("der Wert ist zu groß".to_string())?;
    let locks = Locks::read(e.planning, plan, e.version, store.database());
    if locks.holds(&key) {
        return Err(Refused::Wrong(locks.reason(Some(&Key(key))).into()));
    }
    // What the plan or `ist` has already can be planned, whatever it is.
    for (i, v) in key.iter().enumerate() {
        let known = |sums: &BTreeMap<Key, i64>| sums.keys().any(|k| k.0[i] == *v);
        if known(&planned) {
            continue;
        }
        if let Err(refused) = check(p, &traits[i].name, v, reach, store.database()) && !known(&actual(p, e.planning, store.database())?.sums) {
            return Err(refused);
        }
    }
    let entries = if difference == 0 { Vec::new() } else { vec![(key, difference, new)] };
    if !entries.is_empty() {
        append(p, e.planning, e.version, &entries, e.user, store)?;
    }
    Ok(Done { message: "Gespeichert.".into(), entries })
}

/// Set many values at once, all or nothing. What is locked or beyond the rights stays, and the
/// message says so. Texts that were `typed` are compared with what they may have meant.
#[allow(clippy::too_many_arguments, reason = "all of it is known to the callers already")]
pub fn set(p: &Project, (name, version): (&str, &str), new: &BTreeMap<Key, i64>, old: (&BTreeMap<Key, i64>, &Actual), gate: (&Gate, bool), user: &str, store: &mut Store) -> Result<Done, Refused> {
    let (entries, notes) = weigh(p, (name, version), new, old, gate, store.database())?;
    if !entries.is_empty() {
        append(p, name, version, &entries, user, store)?;
    }
    Ok(Done { message: format!("geänderte Werte: {}.{notes}", entries.len()), entries })
}

/// What `set` would write, and what it says about the values that stay. Changes nothing.
pub fn weigh(p: &Project, (name, version): (&str, &str), new: &BTreeMap<Key, i64>, (planned, actual): (&BTreeMap<Key, i64>, &Actual), (gate, typed): (&Gate, bool), db: &Database) -> Result<(Vec<Written>, String), Refused> {
    let plan = planning(p, name, version)?;
    let locks = Locks::read(name, plan, version, db);
    let (mut entries, mut locked, mut beyond, mut beside) = (Vec::new(), Vec::new(), 0, 0);
    for (key, v) in new {
        if !gate.holds(&key.0) {
            beside += 1;
            continue;
        }
        if !gate.admits(&key.0) {
            beyond += 1;
            continue;
        }
        let difference = v.checked_sub(planned.get(key).copied().unwrap_or(0)).ok_or("ein Wert ist zu groß".to_string())?;
        if difference == 0 {
            continue;
        }
        if locks.holds(&key.0) {
            locked.push(key);
        } else {
            entries.push((key.0.clone(), difference, *v));
        }
    }
    if entries.is_empty() && let Some(key) = locked.first() {
        return Err(Refused::Wrong(locks.reason(Some(key)).into()));
    }
    // Only values that are new here, so that old ones can still be corrected.
    for (i, (of, _)) in plan.traits.iter().enumerate() {
        let known: BTreeSet<Key> = actual.sums.keys().chain(planned.keys()).map(|k| Key(vec![k.0[i].clone()])).collect();
        let values: BTreeSet<Key> = entries.iter().map(|e| Key(vec![e.0[i].clone()])).filter(|v| !known.contains(v)).collect();
        if let Some(v) = allowed::refused(p, of, values.into_iter().flat_map(|k| k.0), db)?.first() {
            return Err(Refused::Wrong(allowed::reason(p, of, v, typed, db)));
        }
    }
    // With more, the form could not be shown any longer, and nobody could take it back.
    fits_form(actual.sums.keys().chain(planned.keys()).map(|k| &k.0).filter(|k| plan.shows(k.as_slice()) && gate.holds(k.as_slice())).chain(entries.iter().map(|e| &e.0)), plan.traits.len())?;
    let mut notes = String::new();
    // The form shows which columns the model closes, but a lock may surprise.
    let locked = locked.iter().filter(|k| locks.by_hand(&k.0)).count();
    if locked > 0 {
        notes.push_str(&format!(" Gesperrt und deshalb geblieben: {locked}."));
    }
    if beside > 0 {
        notes.push_str(&format!(" Nicht Teil dieser Planung und deshalb ausgelassen: {beside}."));
    }
    if beyond > 0 {
        notes.push_str(" Werte außerhalb deiner Rechte sind geblieben.");
    }
    Ok((entries, notes))
}

/// Undo an entry with new differences, all or nothing. Refused if any of its values has changed since.
pub fn take_back(p: &Project, name: &str, version: &str, done: &Done, reach: &Reach, user: &str, store: &mut Store) -> Result<Done, Refused> {
    let plan = planning(p, name, version)?;
    let gate = gate(p, plan, reach, store.database())?;
    let (_, planned) = planned(name, plan, version, store.database())?;
    let locks = Locks::read(name, plan, version, store.database());
    let keys = || done.entries.iter().map(|e| &e.0);
    if keys().any(|k| k.len() != plan.traits.len()) {
        return Err(Refused::Wrong("die Merkmale der Planung haben sich geändert".into()));
    }
    if !keys().all(|k| gate.holds(k)) {
        return Err(Refused::Wrong(BESIDE.into()));
    }
    // Before anything is said about the values.
    if !keys().all(|k| gate.admits(k)) {
        return Err(Refused::Wrong("für diese Merkmale hast du keine Rechte".into()));
    }
    let mut entries = Vec::new();
    for (key, difference, after) in &done.entries {
        if locks.holds(key) {
            return Err(Refused::Wrong(locks.reason(Some(&Key(key.clone()))).into()));
        }
        if planned.get(&Key(key.clone())).copied().unwrap_or(0) != *after {
            return Err(Refused::Changed("seit deiner Eingabe hat sich ein Wert noch einmal geändert. Sie lässt sich nicht mehr zurücknehmen".into()));
        }
        let back = difference.checked_neg().ok_or("der Wert ist zu groß".to_string())?;
        entries.push((key.clone(), back, after.checked_add(back).ok_or("der Wert ist zu groß".to_string())?));
    }
    append(p, name, version, &entries, user, store)?;
    Ok(Done { message: format!("Zurückgenommen. Geänderte Werte: {}.", entries.len()), entries })
}

pub fn append(p: &Project, name: &str, version: &str, entries: &[Written], user: &str, store: &mut Store) -> Result<(), String> {
    append_to(p, name, &[(version, entries)], user, store)
}

/// Entries of several versions, all or nothing.
fn append_to(p: &Project, name: &str, all: &[(&str, &[Written])], user: &str, store: &mut Store) -> Result<(), String> {
    let plan = p.plannings.get(name).ok_or_else(|| format!("die Planung '{name}' gibt es nicht"))?;
    current(name, plan, store.database())?;
    let time = Value::Int64(now());
    let text = |s: &str| Value::Utf8(s.into());
    let row = |version: &str, (key, difference, _): &Written| {
        let end = [Value::Int64(*difference), text(user), time.clone()];
        // Behind them stand `Merkmale` that the planning had before.
        let width = store.database().table(&Journal::table(name)).map_or(0, |t| t.schema().fields.len());
        let mut row: Vec<_> = std::iter::once(text(version)).chain(key.iter().cloned()).chain(end).collect();
        row.resize(row.len().max(width), Value::Null);
        row
    };
    let rows: Vec<_> = all.iter().flat_map(|(v, entries)| entries.iter().map(|e| row(v, e))).collect();
    store.append_rows(&Journal::table(name), &rows).map_err(not_stored)
}

/// The entries that take everything out of a draft again, and what is planned then.
fn emptied(own: &BTreeMap<Key, i64>, planned: &BTreeMap<Key, i64>) -> Result<Vec<Written>, String> {
    let entry = |(key, v): (&Key, &i64)| {
        let back = v.checked_neg()?;
        Some((key.0.clone(), back, planned.get(key).copied().unwrap_or(0).checked_add(back)?))
    };
    own.iter().map(entry).collect::<Option<_>>().ok_or("der Wert ist zu groß".into())
}

/// Give what a draft changes to everybody, all or nothing. `seen` is the `state` of the form that
/// the user looked at: with other values below, they would publish sums that they never saw. What
/// is locked or beyond their rights by now stays in the draft. The entries are those of the
/// version that everybody sees.
pub fn publish(p: &Project, name: &str, version: &str, seen: &str, (reach, change): (&Reach, &Reach), user: &str, store: &mut Store) -> Result<Done, Refused> {
    let plan = planning(p, name, version)?;
    let (visible, gate) = (gate(p, plan, reach, store.database())?, gate(p, plan, change, store.database())?);
    let (_, planned) = planned(name, plan, version, store.database())?;
    let mut own = drafted(name, plan, version, store.database())?;
    if own.is_empty() {
        return Err(Refused::Wrong("dein Entwurf ändert nichts".into()));
    }
    if state(planned.iter().filter(|(k, _)| visible.admits(&k.0))) != seen {
        return Err(Refused::Changed("inzwischen hat sich etwas geändert. Sieh dir die Werte an und veröffentliche dann noch einmal".into()));
    }
    let locks = Locks::read(name, plan, version, store.database());
    let all = own.len();
    own.retain(|key, _| gate.admits(&key.0) && !locks.holds(&key.0));
    if own.is_empty() {
        return Err(Refused::Wrong("alles, was dein Entwurf ändert, ist gesperrt oder außerhalb der Planung oder deiner Rechte".into()));
    }
    let entries: Vec<_> = own.iter().map(|(k, v)| (k.0.clone(), *v, planned.get(k).copied().unwrap_or(0))).collect();
    append_to(p, name, &[(base(version), &entries), (version, &emptied(&own, &planned)?)], user, store)?;
    let kept = match all - own.len() {
        0 => String::new(),
        n => format!(" Im Entwurf geblieben, weil gesperrt oder außerhalb der Planung oder deiner Rechte: {n}."),
    };
    Ok(Done { message: format!("Veröffentlicht. Geänderte Werte: {}.{kept}", own.len()), entries })
}

/// Empty a draft.
pub fn discard(p: &Project, name: &str, version: &str, user: &str, store: &mut Store) -> Result<Done, Refused> {
    let plan = planning(p, name, version)?;
    let (_, planned) = planned(name, plan, version, store.database())?;
    let own = drafted(name, plan, version, store.database())?;
    if own.is_empty() {
        return Err(Refused::Wrong("dein Entwurf ändert nichts".into()));
    }
    let entries = emptied(&own, &planned)?;
    append(p, name, version, &entries, user, store)?;
    Ok(Done { message: format!("Entwurf verworfen. Zurückgesetzte Werte: {}.", entries.len()), entries })
}

/// Start a version with the values of `ist`. Only one without any value but 0, so that no entry is
/// lost, but the copy can be made again after it was taken back.
pub fn copy_actual(p: &Project, name: &str, version: &str, user: &str, store: &mut Store) -> Result<Done, String> {
    let plan = planning(p, name, version)?;
    let locks = Locks::read(name, plan, version, store.database());
    if locks.any() {
        return Err(format!("in '{}' ist etwas gesperrt. Die Ist-Werte lassen sich nur in eine offene Version übernehmen", base(version)));
    }
    let gate = gate(p, plan, &Reach::All, store.database())?;
    if !planned(name, plan, version, store.database())?.1.iter().all(|(k, v)| *v == 0 || !gate.holds(&k.0)) {
        return Err(format!("in '{}' steht schon etwas. Die Ist-Werte lassen sich nur in eine leere Version übernehmen", base(version)));
    }
    let entries: Vec<_> = actual(p, name, store.database())?.sums.into_iter().filter(|(k, _)| !locks.holds(&k.0)).map(|(k, v)| (k.0, v, v)).collect();
    if entries.is_empty() {
        return Err("es gibt keine Ist-Werte, die sich hier planen lassen".into());
    }
    append(p, name, version, &entries, user, store)?;
    Ok(Done { message: "Die Ist-Werte stehen jetzt im Plan.".into(), entries })
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn shares_add_up_to_the_total() {
        assert_eq!(split(100, &[1, 1, 1]).unwrap(), [34, 33, 33]);
        assert_eq!(split(100, &[-1, -3, 0]).unwrap(), [25, 75, 0]);
        assert_eq!(split(0, &[5, 7]).unwrap(), [0, 0]);
        assert_eq!((split(5, &[0, 0]), split(5, &[1, -1]), split(5, &[3, -1])), (None, None, None));
        assert_eq!(split(200, &[90, 20, -10]).unwrap(), [180, 40, -20]);
        assert_eq!(split(-10, &[-7, 1, 0]).unwrap(), [-12, 2, 0]);
        let mut seed = 7u64;
        let mut random = |limit: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % limit
        };
        for _ in 0..2000 {
            let weights: Vec<i64> = (0..=random(9)).map(|_| random(1000) as i64 - 150).collect();
            let total = random(1 << 30) as i64 - (1 << 29);
            let Some(shares) = split(total, &weights) else { continue };
            let sum: i64 = weights.iter().sum();
            assert_eq!(shares.iter().sum::<i64>(), total);
            for (s, w) in shares.iter().zip(&weights) {
                let exact = total as f64 * *w as f64 / sum as f64;
                assert!((*s as f64 - exact).abs() < 1.0 && (*w != 0 || *s == 0), "{total} {weights:?} {shares:?}");
            }
        }
        // Nothing overflows on the way.
        assert_eq!(split(i64::MAX, &[i64::MAX, i64::MAX]).unwrap().iter().map(|s| i128::from(*s)).sum::<i128>(), i128::from(i64::MAX));
    }
}
