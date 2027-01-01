//! `Kennzahlen` that do not simply add up: a peak load, a temperature, a stock. While lines of a
//! report are put together, a cell of such a `Kennzahl` holds the number of a set of rows of the
//! query. Its value is computed at the end from all these rows, because no value of a sum line
//! follows from the values above it.

use crate::database::{ident, query};
use crate::model::{Fold, Total, Type};
use crate::planning::Key;
use crate::report::{Line, add, compare};
use jssdb_storage::Database;
use jssdb_types::{Field, Meaning, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;

const TOO_LARGE: &str = "eine Summe wird zu groß";
/// More rows would take seconds and gigabytes.
const MAX_PARTS: usize = 10_000_000;

/// A `Kennzahl` that is more than a sum.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    pub name: String,
    pub total: Total,
    /// The `Merkmal` with its unit.
    pub unit: Option<String>,
}

/// The unit of a cell.
#[derive(Clone, Debug, PartialEq)]
pub enum Unit {
    /// Without a value.
    Nothing,
    /// NULL if nobody knows it.
    One(Value),
    Several,
}

/// Units for lines by their number, then by the values across.
pub type Units = Vec<(String, Vec<Vec<Unit>>)>;

impl Unit {
    /// What people read where nobody knows it.
    pub const UNKNOWN: &str = "(ohne Einheit)";

    pub fn with(self, other: Unit) -> Unit {
        match (self, other) {
            (Unit::Nothing, u) | (u, Unit::Nothing) => u,
            (a, b) if a == b => a,
            _ => Unit::Several,
        }
    }
}

/// What is known about a `Kennzahl` for each row of the query.
struct Parts {
    name: String,
    /// Its column in the rows of the query.
    column: usize,
    fold: Fold,
    /// Whether it goes over all rows, not over a `Merkmal`.
    counted: bool,
    /// With a `Merkmal` that it goes over, the sum for each of its values, by their order. Without
    /// one a single value, and before it the number of rows that it stands for.
    rows: Vec<Vec<(u32, Value)>>,
    /// Instead of `rows` what the database computed for lines with so many keys, by these and the
    /// value across. An average is its count and its sum.
    levels: BTreeMap<usize, BTreeMap<Key, Vec<Value>>>,
    /// The units, in the same ways.
    has_unit: bool,
    unit_rows: Vec<Unit>,
    unit_levels: BTreeMap<usize, BTreeMap<Key, Unit>>,
}

/// The unit for each combination of the `keys`.
fn units(name: &str, unit: &str, keys: &[String], from: &str, db: &Database) -> Result<BTreeMap<Key, Unit>, String> {
    let (list, by) = grouped(keys);
    let u = ident(unit);
    let sql = format!(
        "SELECT {list}COUNT(DISTINCT {u}) AS jssdb_anzahl, MIN({u}) AS jssdb_einheit, MAX(CASE WHEN {u} IS NULL THEN 1 ELSE 0 END) AS jssdb_leer \
         FROM {from} AND {} IS NOT NULL{by}", ident(name));
    Ok(query(&sql, db)?.rows.into_iter().map(|mut r| {
        let found = r.split_off(keys.len());
        let unit = match found[..] {
            [Value::Int64(0), _, Value::Null] => Unit::Nothing,
            [Value::Int64(0), ..] | [Value::Int64(1), _, Value::Int64(0)] => Unit::One(found[1].clone()),
            _ => Unit::Several,
        };
        (Key(r), unit)
    }).collect())
}

/// The keys for the beginning of a `SELECT`, and to group by them.
fn grouped(keys: &[String]) -> (String, String) {
    let list = keys.join(", ");
    if keys.is_empty() { (String::new(), String::new()) } else { (format!("{list}, "), format!(" GROUP BY {list}")) }
}

/// The value for each line that has only the first `keep` of the `down` keys.
fn level(name: &str, total: &Total, traits: &[String], keep: usize, down: usize, from: &str, db: &Database) -> Result<BTreeMap<Key, Vec<Value>>, String> {
    let keys: Vec<String> = traits[..keep].iter().chain(&traits[down..]).cloned().collect();
    let m = ident(name);
    let (list, by) = grouped(&keys);
    let (from, m) = match &total.over {
        None => (from.to_string(), m),
        Some((over, _)) if total.fold == Fold::Distinct => (format!("{from} AND {m} IS NOT NULL"), ident(over)),
        Some((over, _)) => {
            let over = ident(over);
            let mut fine = keys.clone();
            fine.extend((!keys.contains(&over)).then(|| over.clone()));
            let fine = fine.join(", ");
            let sums = format!("(SELECT {fine}, SUM({m}) AS jssdb_wert FROM {from} GROUP BY {fine}) AS summen WHERE jssdb_wert IS NOT NULL");
            if total.fold == Fold::Last {
                let part = if keys.is_empty() { String::new() } else { format!("PARTITION BY {} ", keys.join(", ")) };
                let ranked = format!("(SELECT {list}jssdb_wert, ROW_NUMBER() OVER ({part}ORDER BY {over} DESC NULLS LAST) AS jssdb_rang FROM {sums}) AS rang");
                (format!("{ranked} WHERE jssdb_rang = 1"), "jssdb_wert".into())
            } else {
                (sums, "jssdb_wert".into())
            }
        }
    };
    let figure = match total.fold {
        Fold::Average => format!("COUNT({m}) AS jssdb_anzahl, SUM({m}) AS jssdb_ergebnis"),
        Fold::Min => format!("MIN({m}) AS jssdb_ergebnis"),
        Fold::Sum => format!("SUM({m}) AS jssdb_ergebnis"),
        Fold::Distinct => format!("COUNT(DISTINCT {m}) AS jssdb_ergebnis"),
        Fold::Max | Fold::Last => format!("MAX({m}) AS jssdb_ergebnis"),
    };
    let found = query(&format!("SELECT {list}{figure} FROM {from}{by}"), db)?;
    Ok(found.rows.into_iter().map(|mut r| {
        let values = r.split_off(keys.len());
        (Key(r), values)
    }).collect())
}

/// For each of the `rows` what is behind it.
fn behind(name: &str, total: &Total, traits: &[String], rows: &[Vec<Value>], from: &str, db: &Database) -> Result<Vec<Vec<(u32, Value)>>, String> {
    let keys: BTreeMap<Key, usize> = rows.iter().enumerate().map(|(i, r)| (Key(r[..traits.len()].to_vec()), i)).collect();
    let over = total.over.as_ref().map(|(t, _)| ident(t));
    let m = ident(name);
    let mut by = traits.to_vec();
    by.extend(over.iter().filter(|o| !traits.contains(o)).cloned());
    let place = over.as_ref().and_then(|o| by.iter().position(|b| b == o));
    let figures = match (&over, total.fold) {
        (None, Fold::Average) => format!("COUNT({m}) AS jssdb_anzahl, SUM({m}) AS jssdb_wert"),
        (None, Fold::Max) => format!("COUNT({m}) AS jssdb_anzahl, MAX({m}) AS jssdb_wert"),
        (None, Fold::Min) => format!("COUNT({m}) AS jssdb_anzahl, MIN({m}) AS jssdb_wert"),
        (None, Fold::Sum) => format!("COUNT({m}) AS jssdb_anzahl, SUM({m}) AS jssdb_wert"),
        _ => format!("SUM({m}) AS jssdb_wert"),
    };
    let by = by.join(", ");
    let found = query(&format!("SELECT {by}, {figures} FROM {from} GROUP BY {by}"), db)?.rows;
    if found.len() > MAX_PARTS {
        return Err(format!("für '{name}' müssten {} einzelne Summen verglichen werden. Filtere den Bericht oder nimm weniger Merkmale", found.len()));
    }
    // Comparing places in the order is faster than comparing texts.
    let mut order: Vec<Value> = place.map_or(Vec::new(), |at| found.iter().map(|r| r[at].clone()).collect());
    order.sort_by(before);
    order.dedup();
    let mut out = vec![Vec::new(); rows.len()];
    for mut r in found {
        let Some(v) = r.pop().filter(|v| *v != Value::Null) else { continue };
        let n = match place {
            // Nobody can say whether it is one more.
            Some(at) if total.fold == Fold::Distinct && r[at] == Value::Null => continue,
            Some(at) => order.partition_point(|o| before(o, &r[at]).is_lt()) as u32,
            None => if let Some(Value::Int64(n)) = r.pop() { u32::try_from(n).map_err(|_| TOO_LARGE)? } else { 0 },
        };
        r.truncate(traits.len());
        if let Some(at) = keys.get(&Key(r)) {
            out[*at].push((n, v));
        }
    }
    Ok(out)
}

/// The sums of a report, and what stands behind those that are none.
#[derive(Default)]
pub struct Totals {
    parts: Vec<Parts>,
    /// For each column of a line the place in `parts`.
    columns: Vec<Option<usize>>,
    /// The columns that count something, each with those that come from the same rows.
    counts: Vec<(usize, Vec<usize>)>,
    sets: RefCell<Vec<Vec<u32>>>,
}

impl Totals {
    /// `wanted` are `Kennzahlen` with columns of `rows` behind the `traits`. Their cells become
    /// numbers of sets. `from` is the view with the condition, as it stands behind `FROM`. The first
    /// `down` of the `traits` make a line. If lines are only put together to sums over its last ones,
    /// `prefixes` says how many are left in each: the database computes these much faster.
    #[allow(clippy::too_many_arguments)]
    pub fn read(traits: &[String], down: usize, prefixes: Option<&[usize]>, wanted: &[Figure], rows: &mut [Vec<Value>], fields: &[Field], from: &str, db: &Database) -> Result<Totals, String> {
        let mut parts: Vec<Parts> = Vec::new();
        let across = &traits[down..];
        for Figure { name, total, unit } in wanted {
            let (levels, found) = match prefixes {
                Some(lengths) => (lengths.iter().map(|n| Ok((*n, level(name, total, traits, *n, down, from, db)?))).collect::<Result<_, String>>()?, Vec::new()),
                None => (BTreeMap::new(), behind(name, total, traits, rows, from, db)?),
            };
            let (mut unit_rows, mut unit_levels) = (Vec::new(), BTreeMap::new());
            if let Some(unit) = unit {
                if let Some(lengths) = prefixes {
                    for n in lengths {
                        unit_levels.insert(*n, units(name, unit, &[&traits[..*n], across].concat(), from, db)?);
                    }
                } else {
                    let found = units(name, unit, traits, from, db)?;
                    unit_rows = rows.iter().map(|r| found.get(&Key(r[..traits.len()].to_vec())).cloned().unwrap_or(Unit::Nothing)).collect();
                }
            }
            let column = fields.iter().position(|f| f.name == *name).ok_or_else(|| format!("'{name}' fehlt"))?;
            for (i, r) in rows.iter_mut().enumerate() {
                if r[column] != Value::Null {
                    r[column] = Value::Int64(i as i64);
                }
            }
            parts.push(Parts { name: name.to_string(), column, fold: total.fold, counted: total.over.is_none(), rows: found, levels, has_unit: unit.is_some(), unit_rows, unit_levels });
        }
        let sets = if parts.is_empty() { Vec::new() } else { (0..rows.len() as u32).map(|i| vec![i]).collect() };
        Ok(Totals { parts, columns: Vec::new(), counts: Vec::new(), sets: RefCell::new(sets) })
    }

    /// Values with units that somebody planned, beside a figure with the unit of each row. There are
    /// `count` lines so far, and `values` are for some of them. The cells of the new column `name`
    /// are the numbers of their lines. To be called before anything is summed.
    pub fn beside(&mut self, name: String, count: usize, values: BTreeMap<usize, (Vec<Value>, Unit)>) {
        let sets = self.sets.get_mut();
        sets.extend((sets.len()..count).map(|i| vec![i as u32]));
        let (mut rows, mut unit_rows) = (vec![Vec::new(); count], vec![Unit::Nothing; count]);
        for (i, (all, unit)) in values {
            rows[i] = all.into_iter().map(|v| (1, v)).collect();
            unit_rows[i] = unit;
        }
        self.parts.push(Parts { name, fold: Fold::Sum, counted: true, rows, levels: BTreeMap::new(), has_unit: true, unit_rows, unit_levels: BTreeMap::new(), column: 0 });
    }

    /// The sum and the unit of a cell that is still the number of a row. `key` is all of its line.
    pub fn one(&self, name: &str, key: &Key, down: usize, cell: &Value) -> (Value, Unit) {
        let Some(p) = self.parts.iter().find(|p| p.name == name) else { return (cell.clone(), Unit::Nothing) };
        let Value::Int64(row) = cell else { return (Value::Null, Unit::Nothing) };
        if p.levels.is_empty() {
            let row = *row as usize;
            return (p.rows[row].first().map_or(Value::Null, |r| r.1.clone()), p.unit_rows.get(row).cloned().unwrap_or(Unit::Nothing));
        }
        let value = p.levels.get(&down).and_then(|l| l.get(key)?.last().cloned()).unwrap_or(Value::Null);
        (value, p.unit_levels.get(&down).and_then(|l| l.get(key).cloned()).unwrap_or(Unit::Nothing))
    }

    /// Add what stands behind the `rows` of the same query for another day. Its day is the value across,
    /// so that sets of two days never come together.
    pub fn append(&mut self, other: Totals, day: i64, rows: &mut [Vec<Value>]) {
        let first = self.sets.get_mut().len();
        let count = other.sets.into_inner().len();
        self.sets.get_mut().extend((first..first + count).map(|i| vec![i as u32]));
        let with_day = |Key(mut k): Key| {
            k.push(Value::Int64(day));
            Key(k)
        };
        for (i, mut new) in other.parts.into_iter().enumerate() {
            new.levels = new.levels.into_iter().map(|(n, l)| (n, l.into_iter().map(|(k, v)| (with_day(k), v)).collect())).collect();
            new.unit_levels = new.unit_levels.into_iter().map(|(n, l)| (n, l.into_iter().map(|(k, v)| (with_day(k), v)).collect())).collect();
            for r in rows.iter_mut() {
                if let Value::Int64(id) = &mut r[new.column] {
                    *id += first as i64;
                }
            }
            let Some(all) = self.parts.get_mut(i) else {
                self.parts.push(new);
                continue;
            };
            all.rows.append(&mut new.rows);
            all.unit_rows.append(&mut new.unit_rows);
            new.levels.into_iter().for_each(|(n, l)| all.levels.entry(n).or_default().extend(l));
            new.unit_levels.into_iter().for_each(|(n, l)| all.unit_levels.entry(n).or_default().extend(l));
        }
    }

    /// Say which columns the cells of a line have, once these are known, and which `Kennzahlen` come
    /// from the same rows.
    pub fn columns(&mut self, fields: &[Field], together: impl Fn(&str, &str) -> bool) {
        self.columns = fields.iter().map(|f| self.parts.iter().position(|p| p.name == f.name)).collect();
        let counts = (0..fields.len()).filter(|i| self.at(*i).is_some_and(|p| p.fold == Fold::Distinct));
        self.counts = counts.map(|i| (i, (0..fields.len()).filter(|n| *n != i && together(&fields[i].name, &fields[*n].name)).collect())).collect();
    }

    fn at(&self, cell: usize) -> Option<&Parts> {
        self.columns.get(cell % self.columns.len().max(1)).copied().flatten().map(|i| &self.parts[i])
    }

    /// Several lines as one.
    pub fn sum<'a>(&self, mut all: impl Iterator<Item = &'a [Value]>) -> Result<Vec<Value>, String> {
        let mut out = all.next().map(<[_]>::to_vec).unwrap_or_default();
        let mut sets: BTreeMap<usize, Vec<i64>> = BTreeMap::new();
        for cells in all {
            for (i, (s, c)) in out.iter_mut().zip(cells).enumerate() {
                match (self.at(i), &*s, c) {
                    (None, ..) => *s = add(s, c).ok_or(TOO_LARGE)?,
                    (Some(_), Value::Int64(a), Value::Int64(b)) => sets.entry(i).or_insert_with(|| vec![*a]).push(*b),
                    (Some(_), Value::Null, _) => *s = c.clone(),
                    (Some(_), ..) => {}
                }
            }
        }
        let mut known = self.sets.borrow_mut();
        for (i, ids) in sets {
            let all = ids.iter().flat_map(|id| known[*id as usize].iter().copied()).collect();
            known.push(all);
            out[i] = Value::Int64(known.len() as i64 - 1);
        }
        Ok(out)
    }

    /// Put the values in place of the sets, also into `fields`, since an average has more places.
    pub fn finish(&self, lines: &mut [Line], across: Option<&[Value]>, fields: &mut [Field]) -> Result<Units, String> {
        let types: Vec<Field> = fields.to_vec();
        for (i, f) in fields.iter_mut().enumerate() {
            if self.at(i).is_some_and(|p| p.fold == Fold::Average) {
                f.meaning = average_type(Type { ty: f.ty, meaning: f.meaning }).meaning;
            }
        }
        let sets = self.sets.borrow();
        let mut out: Units = self.parts.iter().filter(|p| p.has_unit).map(|p| (p.name.clone(), Vec::new())).collect();
        for (keys, cells) in lines {
            out.iter_mut().for_each(|u| u.1.push(vec![Unit::Nothing; cells.len() / types.len()]));
            // Where there are rows but none that counts, the count is 0 and not unknown.
            let count = types.len();
            let none: Vec<usize> = cells.chunks(count).enumerate().flat_map(|(n, c)| {
                let none = self.counts.iter().filter(|(i, others)| c[*i] == Value::Null && others.iter().any(|o| c[*o] != Value::Null));
                none.map(move |(i, _)| n * count + i)
            }).collect();
            for (i, cell) in cells.iter_mut().enumerate() {
                let (Some(p), Value::Int64(id)) = (self.at(i), &*cell) else { continue };
                let more = places(fields[i % types.len()].meaning) - places(types[i % types.len()].meaning);
                let key = || Key(keys.iter().cloned().chain(across.map(|a| a[i / types.len()].clone())).collect());
                if p.has_unit {
                    let unit = if p.levels.is_empty() {
                        sets[*id as usize].iter().map(|r| p.unit_rows[*r as usize].clone()).fold(Unit::Nothing, Unit::with)
                    } else {
                        p.unit_levels.get(&keys.len()).and_then(|l| l.get(&key())).cloned().unwrap_or(Unit::Nothing)
                    };
                    let several = unit == Unit::Several;
                    if let Some((_, lines)) = out.iter_mut().find(|u| u.0 == p.name) && let Some(line) = lines.last_mut() {
                        line[i / types.len()] = unit;
                    }
                    if several {
                        *cell = Value::Null;
                        continue;
                    }
                }
                if p.levels.is_empty() {
                    *cell = p.value(&sets[*id as usize], more)?;
                    continue;
                }
                let key = key();
                let found = p.levels.get(&keys.len()).and_then(|l| l.get(&key));
                *cell = match found.map_or(&[][..], |f| f) {
                    [v] => v.clone(),
                    [Value::Int64(n), v] => mean(std::iter::once(v), *n, more)?,
                    _ => return Err(format!("für '{}' fehlt ein Wert", p.name)),
                };
            }
            none.into_iter().for_each(|i| cells[i] = Value::Int64(0));
        }
        Ok(out)
    }
}

/// A missing value comes first, so that it is never the last one.
fn before(a: &Value, b: &Value) -> std::cmp::Ordering {
    (*b == Value::Null).cmp(&(*a == Value::Null)).then_with(|| compare(a, b))
}

fn places(m: Meaning) -> u32 {
    if let Meaning::Decimal(s) = m { s.into() } else { 0 }
}

/// An average of whole numbers is rarely one.
fn average_type(t: Type) -> Type {
    match t.meaning {
        Meaning::Plain if t.ty == jssdb_types::DataType::Int64 => Type { meaning: Meaning::Decimal(2), ..t },
        Meaning::Decimal(s) if s < 2 => Type { meaning: Meaning::Decimal(2), ..t },
        _ => t,
    }
}

impl Parts {
    /// `more` are the decimal places that an average has beyond those of its values.
    fn value(&self, set: &[u32], more: u32) -> Result<Value, String> {
        let mut all: Vec<(u32, &Value)> = set.iter().flat_map(|r| &self.rows[*r as usize]).map(|(n, v)| (*n, v)).collect();
        let largest = |all: &[(u32, Value)], max: bool| {
            let in_order = |a: &&(u32, Value), b: &&(u32, Value)| compare(&a.1, &b.1);
            let v = if max { all.iter().max_by(in_order) } else { all.iter().min_by(in_order) };
            v.map_or(Value::Null, |v| v.1.clone())
        };
        if self.counted {
            let rows: i64 = all.iter().map(|(n, _)| i64::from(*n)).sum();
            let all: Vec<_> = all.into_iter().map(|(n, v)| (n, v.clone())).collect();
            if self.fold == Fold::Sum {
                return all.iter().try_fold(Value::Null, |sum, a| add(&sum, &a.1)).ok_or(TOO_LARGE.into());
            }
            return match self.fold {
                Fold::Max => Ok(largest(&all, true)),
                Fold::Min => Ok(largest(&all, false)),
                _ => mean(all.iter().map(|a| &a.1), rows, more),
            };
        }
        // Sums for the same value of the `Merkmal` belong together before they are compared.
        all.sort_by_key(|a| a.0);
        let mut sums: Vec<(u32, Value)> = Vec::new();
        for (n, v) in all {
            match sums.last_mut() {
                Some((of, sum)) if *of == n => *sum = add(sum, v).ok_or(TOO_LARGE)?,
                _ => sums.push((n, v.clone())),
            }
        }
        match self.fold {
            Fold::Max => Ok(largest(&sums, true)),
            Fold::Min => Ok(largest(&sums, false)),
            Fold::Distinct => Ok(Value::Int64(sums.len() as i64)),
            Fold::Last => Ok(sums.pop().map_or(Value::Null, |s| s.1)),
            _ => mean(sums.iter().map(|s| &s.1), sums.len() as i64, more),
        }
    }
}

fn mean<'a>(all: impl Iterator<Item = &'a Value>, count: i64, more: u32) -> Result<Value, String> {
    let (mut whole, mut float, mut floats) = (0i128, 0f64, false);
    for v in all {
        match v {
            Value::Int64(v) => whole += i128::from(*v),
            Value::Float64(v) => (float, floats) = (float + v, true),
            _ => {}
        }
    }
    if count == 0 {
        return Ok(Value::Null);
    }
    if floats {
        return Ok(Value::Float64(float / count as f64));
    }
    // Rounded half away from zero.
    let (sum, count) = (whole * 10i128.pow(more), i128::from(count));
    let rounded = (2 * sum.abs() + count) / (2 * count) * sum.signum();
    i64::try_from(rounded).map(Value::Int64).map_err(|_| TOO_LARGE.into())
}
