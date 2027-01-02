//! Functions of a planning: a query of the model computes new values, such as those of last year
//! with some percent more.

use crate::access::{Reach, literal};
use crate::csv::{self, Format};
use crate::database::{output, query};
use crate::model::{Function, Journal, Planning, Project};
use crate::planning::{self, Actual, Done, Key, Refused};
use jssdb_persist::Store;
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Meaning, Value};
use std::collections::BTreeMap;

/// The values of `ist`, a table in the query of a function.
const ACTUAL: &str = "ist";
/// The version that the function changes, whichever that is. The others go by their names.
pub const CURRENT: &str = "aktuell";

/// Put something in the place of every `:name`. `Err` has the line of a name without a value.
pub fn fill(sql: &str, value: impl Fn(&str) -> Option<String>) -> Result<String, (usize, String)> {
    let mut out = String::new();
    let mut rest = sql;
    while let Some(c) = rest.chars().next() {
        // Texts, names in quotes, comments and casts stay as they are.
        let until = |end: &str, from: usize| rest[from..].find(end).map_or(rest.len(), |at| from + at + end.len());
        let same = match c {
            '\'' => until("'", 1),
            '"' => until("\"", 1),
            '-' if rest.starts_with("--") => until("\n", 2),
            '/' if rest.starts_with("/*") => until("*/", 2),
            ':' if rest.starts_with("::") => 2,
            ':' => {
                let end = rest[1..].find(|c: char| !c.is_ascii_alphanumeric() && c != '_').map_or(rest.len(), |at| at + 1);
                let name = &rest[1..end];
                if !name.is_empty() {
                    let line = 1 + sql[..sql.len() - rest.len()].matches('\n').count();
                    // In parentheses, because `--5` would begin a comment.
                    out.push_str(&format!("({})", value(name).ok_or_else(|| (line, name.to_string()))?));
                    rest = &rest[end..];
                    continue;
                }
                1
            }
            c => c.len_utf8(),
        };
        out.push_str(&rest[..same]);
        rest = &rest[same..];
    }
    Ok(out)
}

/// The query of a function with an example in the place of each input, and the tables that it can
/// read, all empty. `Err` has the line and the name of something that is no input.
pub fn example(f: &Function, plan: &Planning, fields: &[Field], mut db: Database) -> Result<(String, Database), (usize, String)> {
    for name in [ACTUAL, CURRENT].into_iter().chain(plan.writable()) {
        if let Ok(t) = Table::from_rows(fields.to_vec(), &[]) {
            db.insert(name, t);
        }
    }
    let example = |name: &str| {
        let input = f.inputs.iter().find(|i| i.name == name)?;
        let any = match input.ty.ty {
            DataType::Int64 => Value::Int64(1),
            DataType::Float64 => Value::Float64(1.0),
            DataType::Bool => Value::Bool(true),
            DataType::Utf8 => Value::Utf8("a".into()),
        };
        Some(literal(input.default.as_ref().map_or(&any, |d| &d.1), input.ty))
    };
    Ok((fill(&f.sql.1, example)?, db))
}

/// Mistakes in the query of a function, with their lines. `fields` are the `Merkmale` of the
/// planning and its `Kennzahl`, `db` has the tables of the model.
pub fn problems(f: &Function, plan: &Planning, fields: &[Field], db: Database) -> Vec<(usize, String)> {
    let (sql, db) = match example(f, plan, fields, db) {
        Ok(all) => all,
        Err((line, name)) => {
            let hint = crate::model::hint(&name, f.inputs.iter().map(|i| i.name.as_str()));
            return vec![(line, format!("':{name}' steht nicht in 'eingaben'{hint}"))];
        }
    };
    match output(&sql, &db) {
        Ok(found) => misfits(&found, fields).into_iter().map(|m| (1, m)).collect(),
        Err((line, m)) => vec![(line, format!("SQL: {m}"))],
    }
}

/// What is wrong with the columns of a query, compared with what the planning needs.
fn misfits(found: &[Field], wanted: &[Field]) -> Vec<String> {
    let mut out = Vec::new();
    let Some((measure, traits)) = wanted.split_last() else { return out };
    for f in found {
        match wanted.iter().filter(|w| w.name == f.name).count() {
            0 => {
                let hint = crate::model::hint(&f.name, wanted.iter().map(|w| w.name.as_str()));
                out.push(format!("die Funktion liefert '{}', das die Planung nicht hat{hint}", f.name));
            }
            _ if found.iter().filter(|o| o.name == f.name).count() > 1 => out.push(format!("die Funktion liefert '{}' mehrfach", f.name)),
            _ => {}
        }
    }
    let ty = |f: &Field| crate::model::Type { ty: f.ty, meaning: f.meaning };
    for w in wanted {
        match found.iter().find(|f| f.name == w.name) {
            None => out.push(format!("die Funktion liefert '{}' nicht, das die Planung braucht", w.name)),
            Some(f) if w.name == measure.name && !ty(f).is_number() => out.push(format!("'{}' muss eine Zahl sein, nicht {}", w.name, ty(f).name())),
            Some(f) if traits.contains(w) && ty(f) != ty(w) => {
                out.push(format!("'{}' muss vom Typ {} sein, nicht {}", w.name, ty(w).name(), ty(f).name()));
            }
            Some(_) => {}
        }
    }
    out.dedup();
    out
}

/// A number with the decimal places of `measure`, rounded half away from zero.
pub fn rounded(v: &Value, from: &Field, measure: &Field) -> Option<i64> {
    let places = |f: &Field| if let Meaning::Decimal(s) = f.meaning { u32::from(s) } else { 0 };
    let (from, to) = (places(from), places(measure));
    match v {
        Value::Int64(v) if from <= to => v.checked_mul(10i64.checked_pow(to - from)?),
        Value::Int64(v) => {
            let unit = 10i128.checked_pow(from - to)?;
            let v = i128::from(*v);
            i64::try_from((v + v.signum() * unit / 2) / unit).ok()
        }
        Value::Float64(v) => {
            let v = v * 10f64.powi(to.cast_signed());
            // What is a half in decimals lies a little below it in binary: 33.33 % of 50 is 16.665.
            // With more digits the nudge would change others, and nobody can tell a half any more.
            let v = if v.abs() < 1e12 { v + v * 4.0 * f64::EPSILON } else { v }.round();
            // The first number above all i64.
            const END: f64 = 9_223_372_036_854_775_808.0;
            #[allow(clippy::cast_possible_truncation, reason = "checked")]
            (-END..END).contains(&v).then_some(v as i64)
        }
        _ => None,
    }
}

/// What to run, and with what.
#[derive(Clone, Debug)]
pub struct Call<'a> {
    pub function: &'a str,
    pub version: &'a str,
    /// One text for each input of the function, as typed.
    pub inputs: &'a [String],
    pub user: &'a str,
}

/// Compute new values and enter them, all or nothing. The query sees only what `reach` allows of
/// `ist` and the versions. Rows that it does not yield, or with NULL, stay as they are.
pub fn run(p: &Project, call: &Call, actual: &Actual, reach: &Reach, store: &mut Store) -> Result<Done, Refused> {
    let f = p.functions.get(call.function).ok_or_else(|| format!("die Funktion '{}' gibt es nicht", call.function))?;
    let (name, db) = (&f.planning.0, store.database());
    let plan = planning::planning(p, name, call.version)?;
    let gate = planning::gate(p, plan, reach, db)?;
    let (mut fields, planned) = planning::planned(name, plan, call.version, db)?;
    let measure = fields.last_mut().ok_or("die Kennzahl fehlt".to_string())?;
    measure.name.clone_from(&plan.measure.0);
    fields.iter_mut().for_each(|f| f.nullable = true);
    let (measure, traits) = fields.split_last().ok_or("die Kennzahl fehlt".to_string())?;

    if f.inputs.len() != call.inputs.len() {
        return Err(Refused::Wrong("die Eingaben der Funktion haben sich geändert. Lade die Seite neu".into()));
    }
    let mut values = BTreeMap::new();
    for (input, text) in f.inputs.iter().zip(call.inputs) {
        let format = Format { decimal: ',', ..Format::default() };
        match csv::value(text.trim(), input.ty, &format) {
            Some(Value::Null) => return Err(Refused::Wrong(format!("die Eingabe '{}' fehlt", input.label))),
            Some(v) => drop(values.insert(input.name.as_str(), literal(&v, input.ty))),
            None => return Err(Refused::Wrong(format!("'{text}' ist für '{}' kein Wert vom Typ {}", input.label, input.ty.name()))),
        }
    }
    let sql = fill(&f.sql.1, |n| values.get(n).cloned()).map_err(|(_, n)| format!("die Eingabe '{n}' gibt es nicht"))?;

    let mut tables = db.clone();
    let mut add = |name: &str, sums: &BTreeMap<Key, i64>| {
        let row = |(k, v): (&Key, &i64)| k.0.iter().cloned().chain([Value::Int64(*v)]).collect::<Vec<_>>();
        let rows: Vec<_> = sums.iter().filter(|(k, _)| gate.admits(&k.0)).map(row).collect();
        let table = Table::from_rows(fields.clone(), &rows).map_err(|e| e.to_string())?;
        tables.insert(name, table);
        Ok::<_, String>(())
    };
    add(ACTUAL, &actual.sums)?;
    add(CURRENT, &planned)?;
    let text = sql.to_lowercase();
    for v in plan.writable().filter(|v| text.contains(v)) {
        add(v, &planning::planned(name, plan, v, db)?.1)?;
    }
    let r = query(&sql, &tables)?;
    if let Some(m) = misfits(&r.schema.fields, &fields).into_iter().next() {
        return Err(Refused::Wrong(m));
    }
    let at = |name: &str| r.schema.fields.iter().position(|f| f.name == name).ok_or_else(|| format!("'{name}' fehlt"));
    let places = traits.iter().map(|t| at(&t.name)).collect::<Result<Vec<_>, _>>()?;
    let number = at(&measure.name)?;
    let show = |key: &Key| traits.iter().zip(&key.0).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join(", ");

    let mut new = BTreeMap::new();
    for row in &r.rows {
        if row[number] == Value::Null {
            continue;
        }
        let key = Key(places.iter().map(|i| row[*i].clone()).collect());
        // Other tables than those of the planning do not know the rights, and what is beyond them
        // must not be told.
        let v = rounded(&row[number], &r.schema.fields[number], measure);
        let v = if gate.admits(&key.0) { v.ok_or_else(|| format!("der Wert für {} ist zu groß", show(&key)))? } else { 0 };
        if new.contains_key(&key) && gate.admits(&key.0) {
            return Err(Refused::Wrong(format!("die Funktion liefert für {} mehrere Werte. Sie muss sie mit GROUP BY zusammenfassen", show(&key))));
        }
        new.insert(key, v);
    }
    let mut done = planning::set(p, (name, call.version), &new, (&planned, actual), (&gate, false), call.user, store)?;
    done.message.insert_str(0, &format!("{}: ", f.label));
    Ok(done)
}

/// The columns that the query of a function works with: the `Merkmale` and the `Kennzahl`.
pub fn fields(p: &Project, plan: &Planning) -> Option<Vec<Field>> {
    let all = crate::build::journal_schema(p, plan)?;
    let mut fields: Vec<_> = all.into_iter().filter(|f| ![Journal::VERSION, Journal::USER, Journal::TIME].contains(&f.name.as_str())).collect();
    fields.last_mut()?.name.clone_from(&plan.measure.0);
    fields.iter_mut().for_each(|f| f.nullable = true);
    Some(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_are_found_outside_of_texts_and_comments() {
        let put = |sql| fill(sql, |n| (n == "p").then(|| "-5".to_string()));
        assert_eq!(put("a-:p+':p'||\":p\" --:x ü\n/*:x*/ b::text :p").unwrap(), "a-(-5)+':p'||\":p\" --:x ü\n/*:x*/ b::text (-5)");
        assert_eq!(put("a\n'\n' :q"), Err((3, "q".into())));
        assert_eq!(put("'offen :p").unwrap(), "'offen :p");
    }

    #[test]
    fn numbers_are_rounded_to_the_places_of_the_measure() {
        let field = |scale: Option<u8>| {
            let f = Field::new("x", DataType::Int64, true);
            scale.map_or(f.clone(), |s| f.meaning(Meaning::Decimal(s)))
        };
        let int = |v, from, to| rounded(&Value::Int64(v), &field(from), &field(to));
        assert_eq!([int(125, Some(2), Some(1)), int(-125, Some(2), Some(1)), int(124, Some(2), Some(1))], [Some(13), Some(-13), Some(12)]);
        assert_eq!([int(7, None, Some(2)), int(149, Some(2), None), int(i64::MAX, None, Some(1))], [Some(700), Some(1), None]);
        let float = |v, to| rounded(&Value::Float64(v), &field(None), &field(to));
        for (v, want) in [(50.0 * 0.3333, 1667), (1.005, 101), (-1.005, -101), (2.675, 268), (1.004_999_999, 100), (0.0, 0), (1_234_567_890.125, 123_456_789_013), (1_234_567_890.124, 123_456_789_012)] {
            assert_eq!(float(v, Some(2)), Some(want), "{v}");
        }
        assert_eq!([float(2.5, None), float(-2.5, None), float(1.234, Some(2))], [Some(3), Some(-3), Some(123)]);
        assert_eq!([float(f64::NAN, None), float(1e19, None), float(f64::INFINITY, None)], [None; 3]);
    }
}
