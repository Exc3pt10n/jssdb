//! Functions of a planning: a query of the model computes new values, such as those of last year
//! with some percent more.

use crate::access::{Reach, literal};
use crate::allowed;
use crate::csv::{self, Format};
use crate::database::{output, query};
use crate::model::{Function, Journal, Planning, Project};
use crate::planning::{self, Actual, Done, Key, Refused};
use jssdb_persist::Store;
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Meaning, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The values of `ist`, a table in the query of a function.
const ACTUAL: &str = "ist";
/// The version that the function changes, whichever that is. The others go by their names.
pub const CURRENT: &str = "aktuell";

/// Put something in the place of every `:name`. `Err` has the line of a name without a value.
fn fill(sql: &str, value: impl Fn(&str) -> Option<String>) -> Result<String, (usize, String)> {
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

/// Mistakes in the query of a function, with their lines. `fields` are the `Merkmale` of the
/// planning and its `Kennzahl`, `db` has the tables of the model.
pub fn problems(f: &Function, plan: &Planning, fields: &[Field], mut db: Database) -> Vec<(usize, String)> {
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
    let sql = match fill(&f.sql.1, example) {
        Ok(sql) => sql,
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
            let v = (v * 10f64.powi(to.cast_signed())).round();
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

    let locks = crate::locks::Locks::read(name, plan, call.version, db);
    let mut new = BTreeMap::new();
    let (mut locked, mut beyond) = (Vec::new(), 0);
    for row in &r.rows {
        if row[number] == Value::Null {
            continue;
        }
        let key = Key(places.iter().map(|i| row[*i].clone()).collect());
        // Other tables than those of the planning do not know the rights.
        if !gate.admits(&key.0) {
            beyond += 1;
            continue;
        }
        let v = rounded(&row[number], &r.schema.fields[number], measure).ok_or_else(|| format!("der Wert für {} ist zu groß", show(&key)))?;
        if new.contains_key(&key) {
            return Err(Refused::Wrong(format!("die Funktion liefert für {} mehrere Werte. Sie muss sie mit GROUP BY zusammenfassen", show(&key))));
        }
        new.insert(key, v);
    }
    let mut entries = Vec::new();
    for (key, v) in &new {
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
    for (i, f) in traits.iter().enumerate() {
        let known: BTreeSet<Key> = actual.sums.keys().chain(planned.keys()).map(|k| Key(vec![k.0[i].clone()])).collect();
        let values: BTreeSet<Key> = entries.iter().map(|e| Key(vec![e.0[i].clone()])).filter(|v| !known.contains(v)).collect();
        if let Some(v) = allowed::refused(p, &f.name, values.into_iter().flat_map(|k| k.0), db).first() {
            return Err(Refused::Wrong(allowed::reason(p, &f.name, v, false, db)));
        }
    }
    // With more, the form could not be shown any longer, and nobody could take it back.
    planning::fits_form(actual.sums.keys().chain(planned.keys()).map(|k| &k.0).filter(|k| plan.shows(k.as_slice())).chain(entries.iter().map(|e| &e.0)), traits.len())?;
    if !entries.is_empty() {
        planning::append(name, call.version, &entries, call.user, store)?;
    }
    let mut message = format!("{}: geänderte Werte: {}.", f.label, entries.len());
    // The form shows which columns the model closes, but a lock may surprise.
    let locked = locked.iter().filter(|k| locks.by_hand(&k.0)).count();
    if locked > 0 {
        message.push_str(&format!(" Gesperrt und deshalb geblieben: {locked}."));
    }
    if beyond > 0 {
        message.push_str(" Werte außerhalb deiner Rechte sind geblieben.");
    }
    Ok(Done { message, entries })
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
        assert_eq!([float(2.5, None), float(-2.5, None), float(1.234, Some(2))], [Some(3), Some(-3), Some(123)]);
        assert_eq!([float(f64::NAN, None), float(1e19, None), float(f64::INFINITY, None)], [None; 3]);
    }
}
