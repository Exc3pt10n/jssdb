//! Runs a report: rows and columns of `Merkmale`, with sums of `Kennzahlen`.

use crate::access::Reach;
use crate::check::{texts, view_sql};
use crate::database::{ident, query};
use crate::model::{Project, Report};
use crate::planning::{Key, planned_by};
use jssdb_execution::QueryResult;
use jssdb_storage::Database;
use jssdb_types::{Field, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// `Merkmale` and `Kennzahlen` of a line.
pub type Line = (Vec<Value>, Vec<Value>);

/// The result, laid out as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Pivot {
    /// The `Merkmale` of the rows.
    pub rows: Vec<Field>,
    /// The `Merkmal` of the columns with its values. Without one, a single value that is NULL.
    pub column: Option<Field>,
    pub across: Vec<Value>,
    pub measures: Vec<Field>,
    /// Values of the `Merkmale`, then the `Kennzahlen` for each value of `across` in turn. A sum
    /// has only the outer `Merkmale` that it is for.
    pub lines: Vec<Line>,
    /// Texts for the values of `rows` and at the end of `column`.
    texts: Vec<HashMap<String, String>>,
}

/// Today in UTC, in days since 1970-01-01.
pub fn today() -> i64 {
    crate::runs::now().div_euclid(86_400_000_000)
}

/// More would fit neither a screen nor a reader.
const MAX_ACROSS: usize = 500;

/// Only the rows within `reach` are read, so that no sum contains more.
pub fn report(p: &Project, name: &str, reach: &Reach, db: &Database) -> Result<Pivot, String> {
    let r = p.reports.get(name).ok_or_else(|| {
        let names: Vec<_> = p.reports.keys().map(String::as_str).collect();
        format!("den Bericht '{name}' gibt es nicht. Vorhanden sind: {}", names.join(", "))
    })?;
    let traits: Vec<_> = r.rows.iter().chain(&r.column).map(|(t, _)| ident(t)).collect();
    let sums = r.measures.iter().map(|(m, _)| format!("SUM({0}) AS {0}", ident(m)));
    let select: Vec<_> = traits.iter().cloned().chain(sums).collect();
    let (select, by) = (select.join(", "), traits.join(", "));
    let day = r.day.unwrap_or_else(today);
    let needed: Vec<_> = r.rows.iter().chain(&r.column).map(|(t, _)| t.as_str()).collect();
    let read: Vec<_> = needed.iter().copied().chain(reach.traits()).collect();
    let within = if *reach == Reach::All { String::new() } else { format!(" WHERE {}", reach.condition(p)) };
    let sql = format!("SELECT {select} FROM {} AS sicht{within} GROUP BY {by} ORDER BY {by}", view_sql(p, &r.view.0, &read, day));
    let mut result = query(&sql, db)?;
    if !r.plans.is_empty() {
        beside(p, r, &needed, reach, day, &mut result, db)?;
    }

    let (rows, all) = (r.rows.len(), traits.len());
    let fields = &result.schema.fields;
    let mut across: Vec<Value> = Vec::new();
    if r.column.is_some() {
        let mut order: Vec<Value> = result.rows.iter().map(|l| l[rows].clone()).collect();
        order.sort_by(compare);
        order.dedup();
        across = order;
        if across.len() > MAX_ACROSS {
            return Err(format!("'{}' hat {} Werte, zu viele für Spalten. Nimm es in die Zeilen", fields[rows].name, across.len()));
        }
    } else {
        across.push(Value::Null);
    }
    let count = fields.len() - all;
    let mut lines: Vec<Line> = Vec::new();
    for l in &result.rows {
        if lines.last().is_none_or(|(k, _)| k[..] != l[..rows]) {
            lines.push((l[..rows].to_vec(), vec![Value::Null; across.len() * count]));
        }
        let at = if all > rows { across.iter().position(|a| *a == l[rows]).unwrap_or(0) } else { 0 };
        if let Some((_, cells)) = lines.last_mut() {
            cells[at * count..][..count].clone_from_slice(&l[all..]);
        }
    }
    if r.subtotals {
        lines = with_sums(lines, rows)?;
    }
    let texts = needed.iter().map(|t| texts(p, t, day, db)).collect::<Result<_, _>>()?;
    Ok(Pivot {
        texts,
        rows: fields[..rows].to_vec(),
        column: r.column.as_ref().map(|_| fields[rows].clone()),
        across,
        measures: fields[all..].to_vec(),
        lines,
    })
}

/// Put what is planned behind the `Kennzahl` that it is for. Lines that only a plan has are added.
fn beside(p: &Project, r: &Report, needed: &[&str], reach: &Reach, day: i64, to: &mut QueryResult, db: &Database) -> Result<(), String> {
    let all = needed.len();
    let actual: BTreeMap<Key, Vec<Value>> = to.rows.drain(..).map(|mut l| {
        let sums = l.split_off(all);
        (Key(l), sums)
    }).collect();
    let mut plans = Vec::new();
    for (name, _, versions) in &r.plans {
        for (v, _) in versions {
            plans.push((&p.plannings[name].measure.0, v, planned_by(p, name, v, needed, reach, day, db)?));
        }
    }
    let mut keys: BTreeSet<&Key> = actual.keys().collect();
    plans.iter().for_each(|(_, _, sums)| keys.extend(sums.keys()));
    let of = |f: &Field| plans.iter().filter(|(of, _, _)| **of == f.name).collect::<Vec<_>>();
    let measures = to.schema.fields.split_off(all);
    for f in &measures {
        let named = |name| Field { name, ..f.clone() };
        to.schema.fields.push(f.clone());
        for (_, v, _) in of(f) {
            to.schema.fields.push(named(format!("{} {v}", f.name)));
            if r.deviation {
                to.schema.fields.push(named(format!("{} Abweichung zu {v}", f.name)));
            }
        }
    }
    let whole = |v: &Value| if let Value::Int64(v) = v { *v } else { 0 };
    for key in keys {
        let mut line = key.0.clone();
        for (i, f) in measures.iter().enumerate() {
            let is = actual.get(key).map_or(Value::Null, |l| l[i].clone());
            line.push(is.clone());
            for (_, _, sums) in of(f) {
                let plan = sums.get(key).map_or(Value::Null, |v| Value::Int64(*v));
                line.push(plan.clone());
                // What is missing counts as 0, so that deviations add up like everything else.
                if r.deviation {
                    let nothing = is == Value::Null && plan == Value::Null;
                    let difference = whole(&is).checked_sub(whole(&plan)).ok_or("eine Abweichung wird zu groß")?;
                    line.push(if nothing { Value::Null } else { Value::Int64(difference) });
                }
            }
        }
        to.rows.push(line);
    }
    Ok(())
}

/// Behind each group of lines that agree in the outer `Merkmale` their sum, and one at the end.
fn with_sums(lines: Vec<Line>, rows: usize) -> Result<Vec<Line>, String> {
    let mut out: Vec<Line> = Vec::new();
    // The open sum of everything, of the first Merkmal, and so on.
    let mut open: Vec<Line> = Vec::new();
    for (key, cells) in lines {
        while open.last().is_some_and(|(k, _)| k[..] != key[..k.len()]) {
            out.extend(open.pop());
        }
        while open.len() < rows {
            open.push((key[..open.len()].to_vec(), vec![Value::Null; cells.len()]));
        }
        for (_, sums) in &mut open {
            for (s, c) in sums.iter_mut().zip(&cells) {
                *s = add(s, c).ok_or("eine Summe wird zu groß")?;
            }
        }
        out.push((key, cells));
    }
    out.extend(open.into_iter().rev());
    Ok(out)
}

/// NULL counts as nothing. `None` on overflow.
pub fn add(a: &Value, b: &Value) -> Option<Value> {
    Some(match (a, b) {
        (Value::Null, v) | (v, Value::Null) => v.clone(),
        (Value::Int64(a), Value::Int64(b)) => Value::Int64(a.checked_add(*b)?),
        (Value::Float64(a), Value::Float64(b)) => Value::Float64(a + b),
        _ => return None,
    })
}

/// A value of a `Merkmal` for people, with its text if it has one.
pub fn show_with(f: &Field, v: &Value, texts: &HashMap<String, String>) -> String {
    if *v == Value::Null {
        return "(leer)".into();
    }
    match texts.get(&f.show(v)) {
        Some(t) => format!("{} {t}", show(f, v)),
        None => show(f, v),
    }
}

/// NULL last. A column holds values of one type.
pub fn compare(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
        (Value::Utf8(a), Value::Utf8(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (a, b) => (*a == Value::Null).cmp(&(*b == Value::Null)),
    }
}

/// A value as a German reader expects it.
pub fn show(f: &Field, v: &Value) -> String {
    let text = f.show(v);
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "ja" } else { "nein" }.into(),
        Value::Int64(_) if matches!(f.meaning, jssdb_types::Meaning::Decimal(_)) => german(&text),
        Value::Float64(_) => text.replace('.', ","),
        _ => text,
    }
}

/// A `Kennzahl`, with separators of thousands.
pub fn show_measure(f: &Field, v: &Value) -> String {
    match v {
        Value::Int64(_) => german(&f.show(v)),
        _ => show(f, v),
    }
}

fn german(number: &str) -> String {
    let (sign, digits) = number.strip_prefix('-').map_or(("", number), |d| ("-", d));
    let (whole, part) = digits.split_once('.').map_or((digits, String::new()), |(w, p)| (w, format!(",{p}")));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    format!("{sign}{out}{part}")
}

impl Pivot {
    /// One text for each `Merkmal` of the rows. A sum says so in the first one that it lacks.
    pub fn head(&self, keys: &[Value]) -> Vec<String> {
        let cell = |(i, f): (usize, &Field)| match keys.get(i) {
            Some(v) => show_with(f, v, &self.texts[i]),
            None if i == keys.len() => "Summe".into(),
            None => String::new(),
        };
        self.rows.iter().enumerate().map(cell).collect()
    }

    /// The heading for a value of `across`.
    pub fn over(&self, v: &Value) -> String {
        self.column.as_ref().map_or(String::new(), |c| show_with(c, v, &self.texts[self.rows.len()]))
    }

    /// As a table of characters.
    pub fn to_text(&self) -> String {
        let mut head: Vec<String> = self.rows.iter().map(|f| f.name.clone()).collect();
        for a in &self.across {
            for m in &self.measures {
                head.push(match &self.column {
                    None => m.name.clone(),
                    Some(_) => {
                        let value = self.over(a);
                        if self.measures.len() == 1 { value } else { format!("{value} {}", m.name) }
                    }
                });
            }
        }
        let mut table = vec![head];
        for (keys, cells) in &self.lines {
            table.push(self.head(keys).into_iter().chain(self.measures.iter().cycle().zip(cells).map(|(f, v)| show_measure(f, v))).collect());
        }
        let width = |i: usize| table.iter().map(|l: &Vec<String>| l[i].chars().count()).max().unwrap_or(0);
        let widths: Vec<_> = (0..table[0].len()).map(width).collect();
        let mut out = String::new();
        for l in &table {
            let cell = |(i, (c, w)): (usize, (&String, &usize))| if i < self.rows.len() { format!("{c:<w$}") } else { format!("{c:>w$}") };
            let line: Vec<_> = l.iter().zip(&widths).enumerate().map(cell).collect();
            out.push_str(line.join("  ").trim_end());
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_are_german() {
        for (n, want) in [("0", "0"), ("-123", "-123"), ("1234", "1.234"), ("-1234567.50", "-1.234.567,50")] {
            assert_eq!(super::german(n), want);
        }
    }
}
