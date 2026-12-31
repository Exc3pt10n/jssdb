//! Which values a `Merkmal` may have, so that a typing error does not become a new month or region.

use crate::database::{ident, query};
use crate::model::{Kind, Project, Table, Trait, hint};
use crate::planning::Key;
use crate::report::compare;
use jssdb_storage::Database;
use jssdb_types::Value;
use std::cmp::Ordering;
use std::collections::BTreeSet;

/// From one value to another one, both included. A missing end is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub from: Option<Value>,
    pub to: Option<Value>,
}

impl Span {
    /// Nothing is outside of a span that is open at both ends, but a missing value is in no other.
    pub fn has(&self, v: &Value) -> bool {
        let known = *v != Value::Null || (self.from.is_none() && self.to.is_none());
        let after = self.from.as_ref().is_none_or(|f| compare(f, v) != Ordering::Greater);
        known && after && self.to.as_ref().is_none_or(|t| compare(v, t) != Ordering::Greater)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Domain {
    /// What the table with the `Stammdaten` contains.
    Master,
    /// Whole numbers like 202701.
    Months,
    /// Whole numbers like 20271.
    Quarters,
    Values(Vec<Value>),
    Range(Span),
}

fn is_month(v: i64) -> bool {
    (100_001..=999_912).contains(&v) && (1..=12).contains(&(v % 100))
}

fn is_quarter(v: i64) -> bool {
    (10_001..=99_994).contains(&v) && (1..=4).contains(&(v % 10))
}

impl Domain {
    /// All values within a span, in order. `None` if they are not known, or more than `most`.
    pub fn within(&self, span: &Span, most: usize) -> Option<Vec<Value>> {
        if let Domain::Values(values) = self {
            let mut found: Vec<_> = values.iter().filter(|v| span.has(v)).cloned().collect();
            found.sort_by(compare);
            found.dedup();
            return (found.len() <= most).then_some(found);
        }
        let (Some(Value::Int64(from)), Some(Value::Int64(to))) = (&span.from, &span.to) else { return None };
        let step = |v: &i64| match self {
            Domain::Quarters if v % 10 >= 4 => (v / 10 + 1).checked_mul(10)?.checked_add(1),
            Domain::Months if v % 100 >= 12 => (v / 100 + 1).checked_mul(100)?.checked_add(1),
            _ => v.checked_add(1),
        };
        let fits = |v: &i64| match self {
            Domain::Months => is_month(*v),
            Domain::Quarters => is_quarter(*v),
            Domain::Range(all) => all.has(&Value::Int64(*v)),
            _ => false,
        };
        if !fits(from) || !fits(to) {
            return None;
        }
        let found: Vec<_> = std::iter::successors(Some(*from), step).take_while(|v| v <= to).take(most + 1).map(Value::Int64).collect();
        (found.len() <= most).then_some(found)
    }
}

/// Those of `values` that the `Merkmal` must not have, each once. A missing value is always allowed.
pub fn refused(p: &Project, name: &str, values: impl IntoIterator<Item = Value>, db: &Database) -> Result<Vec<Value>, String> {
    let Some(t) = p.traits.get(name) else { return Ok(Vec::new()) };
    let mut open: BTreeSet<Key> = values.into_iter().filter(|v| *v != Value::Null).map(|v| Key(vec![v])).collect();
    match &t.allowed {
        None => open.clear(),
        Some(Domain::Months) => open.retain(|k| !matches!(k.0[..], [Value::Int64(v)] if is_month(v))),
        Some(Domain::Quarters) => open.retain(|k| !matches!(k.0[..], [Value::Int64(v)] if is_quarter(v))),
        Some(Domain::Values(all)) => open.retain(|k| !all.contains(&k.0[0])),
        Some(Domain::Range(span)) => open.retain(|k| !span.has(&k.0[0])),
        Some(Domain::Master) => {
            // Without the table nothing is known, which is no reason to refuse.
            if without_master(t, name, &mut open, db)?.is_none() {
                return Ok(Vec::new());
            }
        }
    }
    Ok(open.into_iter().flat_map(|k| k.0).collect())
}

/// Keep only the values that the `Stammdaten` lack, and return those they have. `None` without such a table.
fn without_master(t: &Trait, name: &str, open: &mut BTreeSet<Key>, db: &Database) -> Result<Option<Vec<Value>>, String> {
    let table = t.master.as_ref().and_then(|(m, _)| db.table(m));
    let column = table.and_then(|t| Some((t.rows(), &t.columns()[t.schema().index_of(name)?])));
    let Some((rows, column)) = column else { return Ok(None) };
    column.load().map_err(|e| e.message)?;
    let all: Vec<Value> = (0..rows).map(|r| column.get(r)).collect();
    for v in &all {
        open.remove(&Key(vec![v.clone()]));
    }
    Ok(Some(all))
}

/// Says if hardly any value stands in the `Stammdaten`, as when one system writes 1101 and another one 00001101.
/// Then names, units and rights are missing in every report, without a mistake anywhere.
fn unknown(t: &Trait, name: &str, table: &str, values: &[Vec<Value>], db: &Database) -> Result<Option<String>, String> {
    let given: BTreeSet<Key> = values.iter().filter(|r| r[0] != Value::Null).map(|r| Key(vec![r[0].clone()])).collect();
    let mut open = given.clone();
    let Some(master) = without_master(t, name, &mut open, db)?.filter(|m| !m.is_empty()) else { return Ok(None) };
    let Some(first) = open.first().filter(|_| open.len() * 2 > given.len()) else { return Ok(None) };
    let of = t.master.as_ref().map_or("", |m| m.0.as_str());
    let shown = t.ty.field(name, true).show(&first.0[0]);
    let bare = |v: &Value| if let Value::Utf8(v) = v { Some(v.trim_start_matches('0').to_string()) } else { None };
    let widths: BTreeSet<usize> = master.iter().filter_map(|v| if let Value::Utf8(v) = v { Some(v.chars().count()) } else { None }).collect();
    let known: BTreeSet<_> = master.iter().filter_map(bare).collect();
    let zeros = open.iter().filter_map(|k| bare(&k.0[0])).filter(|v| known.contains(v)).count() * 2 > open.len();
    let fix = match widths.first() {
        Some(width) if zeros && widths.len() == 1 => format!(" Sie unterscheiden sich nur durch Nullen am Anfang. In der Umrechnung hilft LPAD({name}, {width}, '0')."),
        _ if zeros => " Sie unterscheiden sich nur durch Nullen am Anfang.".into(),
        _ => " Sind die Werte in beiden gleich geschrieben?".into(),
    };
    Ok(Some(format!("{}: {} von {} Werten in '{table}' stehen nicht in den Stammdaten '{of}', etwa '{shown}'. Berichte zeigen dazu \
                     keine Namen und Gruppen.{fix}", t.label, open.len(), given.len())))
}

/// Says to a person why a value is refused. With `typed`, also what they may have meant.
pub fn reason(p: &Project, name: &str, v: &Value, typed: bool, db: &Database) -> String {
    let Some(t) = p.traits.get(name) else { return String::new() };
    let field = t.ty.field(name, true);
    let shown = field.show(v);
    let near = |all: Vec<String>| if typed { hint(&shown, all.iter().map(String::as_str)) } else { ".".into() };
    let why = match &t.allowed {
        Some(Domain::Master) => {
            let master = t.master.as_ref().map_or("", |m| m.0.as_str());
            let column = db.table(master).and_then(|t| Some((t.rows(), &t.columns()[t.schema().index_of(name)?])));
            // `refused` has just read the column. If that fails now, there is no hint.
            let all = column.filter(|(_, c)| c.load().is_ok()).map_or(Vec::new(), |(rows, c)| (0..rows).map(|r| field.show(&c.get(r))).collect());
            format!("steht nicht in den Stammdaten '{master}'{}", near(all))
        }
        Some(Domain::Months) => "ist kein Monat. Monate stehen als JJJJMM, etwa 202701.".into(),
        Some(Domain::Quarters) => "ist kein Quartal. Quartale stehen als JJJJQ, etwa 20271.".into(),
        _ => format!("ist nicht erlaubt{}", near(match &t.allowed {
            Some(Domain::Values(all)) => all.iter().map(|v| field.show(v)).collect(),
            _ => Vec::new(),
        })),
    };
    format!("{}: '{shown}' {why}", t.label)
}

/// Warnings about values in a table that its `Merkmale` must not have. The data stay, because
/// wrong values may come from another system, and the sums would be wrong without them.
pub fn warnings(p: &Project, name: &str, t: &Table, db: &Database) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    if t.kind == Kind::Raw {
        return Ok(out);
    }
    for (of, _) in t.key.iter().chain(&t.attributes) {
        let Some(known) = p.traits.get(of).filter(|t| t.allowed.is_some() || t.master.is_some()) else { continue };
        let of_itself = known.master.as_ref().is_some_and(|m| m.0 == name);
        if of_itself && known.allowed.as_ref().is_none_or(|a| *a == Domain::Master) {
            continue;
        }
        let found = query(&format!("SELECT {0}, COUNT(*) AS anzahl FROM {1} GROUP BY {0}", ident(of), ident(name)), db)?;
        if known.allowed != Some(Domain::Master) && !of_itself {
            out.extend(unknown(known, of, name, &found.rows, db)?);
        }
        let wrong = refused(p, of, found.rows.iter().map(|r| r[0].clone()), db)?;
        let Some(first) = wrong.first() else { continue };
        let rows: i64 = found.rows.iter().filter(|r| wrong.contains(&r[0])).map(|r| if let Value::Int64(n) = r[1] { n } else { 0 }).sum();
        let more = if wrong.len() > 1 { format!(" So ist es bei {} verschiedenen Werten.", wrong.len()) } else { String::new() };
        out.push(format!("{} Betroffene Zeilen in '{name}': {rows}.{more}", reason(p, of, first, false, db)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_go_over_the_end_of_a_year() {
        let span = |from, to| Span { from: Some(Value::Int64(from)), to: Some(Value::Int64(to)) };
        let months = |from, to| Domain::Months.within(&span(from, to), 13).map(|v| v.len());
        assert_eq!((months(202611, 202702), months(202701, 202712), months(202701, 202802)), (Some(4), Some(12), None));
        assert_eq!((months(202600, 202702), months(202702, 202701)), (None, Some(0)));
        let quarters = Domain::Quarters.within(&span(20263, 20272), 13).map(|v| v.len());
        assert_eq!(quarters, Some(4));
        let years = Domain::Range(Span { from: Some(Value::Int64(2020)), to: None });
        assert_eq!(years.within(&span(2027, 2029), 13).map(|v| v.len()), Some(3));
        assert_eq!(years.within(&span(2019, 2029), 13), None);
    }

    #[test]
    fn a_missing_value_is_only_in_an_open_span() {
        assert!(Span::default().has(&Value::Null));
        assert!(!Span { from: Some(Value::Int64(1)), to: None }.has(&Value::Null));
    }
}
