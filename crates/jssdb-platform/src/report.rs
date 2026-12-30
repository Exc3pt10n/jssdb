//! Runs a report: rows and columns of `Merkmale`, with sums of `Kennzahlen`.

use crate::check::view_sql;
use crate::database::{ident, query};
use crate::model::Project;
use jssdb_storage::Database;
use jssdb_types::{Field, Value};

/// The result, laid out as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Pivot {
    /// The `Merkmale` of the rows.
    pub rows: Vec<Field>,
    /// The `Merkmal` of the columns with its values. Without one, a single value that is NULL.
    pub column: Option<Field>,
    pub across: Vec<Value>,
    pub measures: Vec<Field>,
    /// Values of the `Merkmale`, then the `Kennzahlen` for each value of `across` in turn.
    pub lines: Vec<(Vec<Value>, Vec<Value>)>,
}

/// More would fit neither a screen nor a reader.
const MAX_ACROSS: usize = 500;

pub fn report(p: &Project, name: &str, db: &Database) -> Result<Pivot, String> {
    let r = p.reports.get(name).ok_or_else(|| {
        let names: Vec<_> = p.reports.keys().map(String::as_str).collect();
        format!("den Bericht '{name}' gibt es nicht. Vorhanden sind: {}", names.join(", "))
    })?;
    let traits: Vec<_> = r.rows.iter().chain(&r.column).map(|(t, _)| ident(t)).collect();
    let sums = r.measures.iter().map(|(m, _)| format!("SUM({0}) AS {0}", ident(m)));
    let select: Vec<_> = traits.iter().cloned().chain(sums).collect();
    let (select, by) = (select.join(", "), traits.join(", "));
    let sql = format!("SELECT {select} FROM {} AS sicht GROUP BY {by} ORDER BY {by}", view_sql(p, &r.view.0));
    let result = query(&sql, db)?;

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
    let count = r.measures.len();
    let mut lines: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
    for l in &result.rows {
        if lines.last().is_none_or(|(k, _)| k[..] != l[..rows]) {
            lines.push((l[..rows].to_vec(), vec![Value::Null; across.len() * count]));
        }
        let at = if all > rows { across.iter().position(|a| *a == l[rows]).unwrap_or(0) } else { 0 };
        if let Some((_, cells)) = lines.last_mut() {
            cells[at * count..][..count].clone_from_slice(&l[all..]);
        }
    }
    Ok(Pivot {
        rows: fields[..rows].to_vec(),
        column: r.column.as_ref().map(|_| fields[rows].clone()),
        across,
        measures: fields[all..].to_vec(),
        lines,
    })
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
    /// As a table of characters.
    pub fn to_text(&self) -> String {
        let mut head: Vec<String> = self.rows.iter().map(|f| f.name.clone()).collect();
        for a in &self.across {
            for m in &self.measures {
                head.push(match &self.column {
                    None => m.name.clone(),
                    Some(c) => {
                        let value = if *a == Value::Null { "(leer)".into() } else { show(c, a) };
                        if self.measures.len() == 1 { value } else { format!("{value} {}", m.name) }
                    }
                });
            }
        }
        let mut table = vec![head];
        for (keys, cells) in &self.lines {
            let keys = self.rows.iter().zip(keys).map(|(f, v)| if *v == Value::Null { "(leer)".into() } else { show(f, v) });
            table.push(keys.chain(self.measures.iter().cycle().zip(cells).map(|(f, v)| show_measure(f, v))).collect());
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
