//! Finds rows that two tables of a view, or two sheets of a workbook, both have for the same time. Each
//! of them looks right, and only the sums of both are too high.

use crate::database::{ident, query};
use crate::model::{Kind, Project, Table, Type};
use crate::sheets::{before, count};
use crate::source::SHEET;
use crate::twice::names;
use jssdb_storage::Database;
use jssdb_types::{Meaning, Value};
use std::collections::BTreeSet;

/// Fewer equal rows can be chance.
const ENOUGH: i64 = 3;
/// More rows than this are not compared. Then only a part of the time is looked at.
const ROWS: i64 = 1 << 19;
/// A workbook can have a sheet for each day.
const SHEETS: usize = 16;

/// The rows of a table, or some of them.
struct Side<'a> {
    table: &'a str,
    only: Option<String>,
}

/// What two sides have in common.
struct Found {
    from: Value,
    to: Value,
    rows: i64,
    /// Sums over these rows.
    sums: Vec<Value>,
}

fn int(v: &Value) -> i64 {
    if let Value::Int64(v) = v { *v } else { 0 }
}

/// `columns` tell rows apart, `time` is one of them. `None` if the rows that are the same can be chance.
fn compare(sides: &[Side; 2], columns: &[&str], time: (&str, Type), figures: &[&str], db: &Database) -> Result<Option<Found>, String> {
    let at = ident(time.0);
    let literal = |v: &Value| match time.1.meaning {
        Meaning::Plain => v.to_string(),
        Meaning::Date => format!("DATE '{}'", time.1.field("", true).show(v)),
        _ => format!("TIMESTAMP '{}'", time.1.field("", true).show(v)),
    };
    let only = |s: &Side| s.only.as_ref().map_or(String::new(), |o| format!(" AND {o}"));
    let mut ends = Vec::new();
    for s in sides {
        let r = query(&format!("SELECT MIN({at}), MAX({at}) FROM {} WHERE {at} IS NOT NULL{}", ident(s.table), only(s)), db)?;
        ends.push(r.rows.into_iter().next().unwrap_or_default());
    }
    let [Some([a, b]), Some([c, d])] = [0, 1].map(|i| ends[i].first_chunk::<2>()) else { return Ok(None) };
    if [a, b, c, d].iter().any(|v| **v == Value::Null) {
        return Ok(None);
    }
    let from = if int(a) > int(c) { a } else { c };
    let mut to = if int(b) < int(d) { b.clone() } else { d.clone() };
    if int(from) > int(&to) {
        return Ok(None);
    }
    let rows_to = |to: &Value| -> Result<[i64; 2], String> {
        let mut n = [0; 2];
        for (n, s) in n.iter_mut().zip(sides) {
            let r = query(&format!("SELECT COUNT(*) FROM {} WHERE {at} BETWEEN {} AND {}{}", ident(s.table), literal(from), literal(to), only(s)), db)?;
            *n = r.rows.first().and_then(|r| r.first()).map_or(0, int);
        }
        Ok(n)
    };
    let mut n = rows_to(&to)?;
    for _ in 0..4 {
        if n[0] + n[1] <= ROWS {
            break;
        }
        let part = (i128::from(int(&to) - int(from)) * i128::from(ROWS) / i128::from(n[0] + n[1])) as i64;
        to = Value::Int64(int(from) + part);
        n = rows_to(&to)?;
    }
    if n.contains(&0) || n[0] + n[1] > 2 * ROWS {
        return Ok(None);
    }
    let list = columns.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ");
    let rows = |s: &Side, i: u8| format!("SELECT {list}, {i} AS \"_s\" FROM {} WHERE {at} BETWEEN {} AND {}{}", ident(s.table), literal(from), literal(&to), only(s));
    let fewer = "CASE WHEN \"_a\" < \"_b\" THEN \"_a\" ELSE \"_b\" END";
    let sums: String = figures.iter().map(|f| format!(", SUM(({fewer}) * {})", ident(f))).collect();
    let sql = format!(
        "SELECT SUM({fewer}), SUM(CASE WHEN \"_a\" > 0 THEN 1 ELSE 0 END), SUM(CASE WHEN \"_b\" > 0 THEN 1 ELSE 0 END), SUM(CASE WHEN \"_a\" > 0 AND \"_b\" > 0 THEN 1 ELSE 0 END){sums} \
         FROM (SELECT {list}, SUM(CASE WHEN \"_s\" = 1 THEN 1 ELSE 0 END) AS \"_a\", SUM(CASE WHEN \"_s\" = 2 THEN 1 ELSE 0 END) AS \"_b\" \
         FROM ({} UNION ALL {}) AS \"_u\" GROUP BY {list}) AS \"_g\"", rows(&sides[0], 1), rows(&sides[1], 2));
    let r = query(&sql, db)?;
    let Some(r) = r.rows.into_iter().next().filter(|r| r.len() == 4 + figures.len()) else { return Ok(None) };
    let [same, a, b, both] = [0, 1, 2, 3].map(|i| int(&r[i]));
    // Where all that is possible occurs again and again, rows are equal by chance.
    let chance = n[0].min(n[1]) > 2 * a.min(b);
    let found = same >= ENOUGH && both * 2 >= a.min(b) && !chance;
    Ok(found.then(|| Found { from: from.clone(), to, rows: same, sums: r[4..].to_vec() }))
}

/// A key column with the time, the finest first.
fn time_of<'a>(p: &Project, t: &'a Table) -> Option<&'a str> {
    let rank = |n: &str| match p.traits.get(n).map(|t| t.ty)? {
        ty if ty.meaning == Meaning::Timestamp => Some(0),
        ty if ty.meaning == Meaning::Date => Some(1),
        ty if ty == Type::INTEGER && p.traits[n].allowed == Some(crate::allowed::Domain::Months) => Some(2),
        _ => None,
    };
    t.key.iter().chain(&t.attributes).filter_map(|(n, _)| Some((rank(n)?, n.as_str()))).min_by_key(|r| r.0).map(|r| r.1)
}

/// What to say about tables and the rows they share with others. Only those in `changed` are looked at.
pub fn warnings(p: &Project, changed: &BTreeSet<String>, db: &Database) -> Vec<(String, String)> {
    let mut out = tables(p, changed, db);
    out.extend(sheets(p, changed, db));
    out
}

fn tables(p: &Project, changed: &BTreeSet<String>, db: &Database) -> Vec<(String, String)> {
    let (mut out, mut seen) = (Vec::new(), BTreeSet::new());
    for (view, v) in p.views.iter().filter(|(_, v)| v.query.is_none()) {
        let all: Vec<(&String, &Table)> = v.tables.iter().filter_map(|(n, _)| p.tables.get_key_value(n)).collect();
        for (i, (a, x)) in all.iter().enumerate() {
            for (b, y) in &all[i + 1..] {
                let traits = |t: &Table| t.key.iter().chain(&t.attributes).map(|c| c.0.clone()).collect::<BTreeSet<_>>();
                let shared: Vec<_> = x.fields.iter().filter(|f| y.fields.iter().any(|g| g.name == f.name && g.ty == f.ty)).collect();
                // Tables that say other things have other columns, and whoever names the other one knows of it.
                let skip = !changed.contains(*a) && !changed.contains(*b) || shared.is_empty() || traits(x) != traits(y) || names(&x.about, b) || names(&y.about, a);
                let Some(time) = time_of(p, x).filter(|_| !skip && seen.insert((*a, *b))) else { continue };
                let own = traits(x);
                let columns: Vec<&str> = own.iter().map(String::as_str).chain(shared.iter().map(|f| f.name.as_str())).collect();
                let summed: Vec<_> = shared.iter().filter(|f| f.total.is_none() && f.unit_of.is_none() && f.ty != Type::FLOAT).take(3).collect();
                let figures: Vec<&str> = summed.iter().map(|f| f.name.as_str()).collect();
                let sides = [Side { table: a, only: None }, Side { table: b, only: None }];
                let of = &p.traits[time];
                // A run must not fail because of a hint.
                let Ok(Some(f)) = compare(&sides, &columns, (time, of.ty), &figures, db) else { continue };
                let show = |v: &Value| of.ty.field("", true).show(v);
                let sums: Vec<String> = summed.iter().zip(&f.sums).filter(|(_, v)| **v != Value::Null).map(|(m, v)| format!("{} {}", m.name, m.ty.field("", true).show(v))).collect();
                let sums = if sums.is_empty() { String::new() } else { format!(": {}", sums.join(", ")) };
                out.push((b.to_string(), format!(
                    "'{a}' und '{b}' haben {} gemeinsam, von {} bis {}. Berichte auf der Sicht '{view}' zählen sie doppelt{sums}. Lass sie in einer der beiden Umrechnungen weg, \
                     etwa mit WHERE und '{time}' in {} oder {}. Ist es so gewollt, dann nenne '{b}' in der 'beschreibung' von '{a}'",
                    count(f.rows), show(&f.from), show(&f.to), x.sql.0, y.sql.0)));
            }
        }
    }
    out
}

/// The same for the sheets of one table, unless the query looks at the sheet, so that somebody has thought of it.
fn sheets(p: &Project, changed: &BTreeSet<String>, db: &Database) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, t) in p.tables.iter().filter(|(n, t)| t.kind == Kind::Raw && !t.part.more.is_empty() && changed.contains(*n)) {
        let Some(field) = t.fields.iter().find(|f| f.heading == SHEET) else { continue };
        let Some(target) = crate::build::adds_up(p, name) else { continue };
        if names(&p.tables[target].sql.1, &field.name) {
            continue;
        }
        let turned = |n: &str| t.turn.as_ref().is_some_and(|turn| turn.field == n);
        let Some(time) = t.fields.iter().find(|f| matches!(f.ty.meaning, Meaning::Date | Meaning::Timestamp) && !turned(&f.name)) else { continue };
        let columns: Vec<&str> = t.fields.iter().filter(|f| f.name != field.name).map(|f| f.name.as_str()).collect();
        let all: Vec<&str> = t.part.sheets().flatten().take(SHEETS).collect();
        let is = |s: &str| format!("{} = '{}'", ident(&field.name), s.replace('\'', "''"));
        'pairs: for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                let sides = [a, b].map(|s| Side { table: name, only: Some(is(s)) });
                let Ok(Some(f)) = compare(&sides, &columns, (&time.name, time.ty), &[], db) else { continue };
                let show = |v: &Value| time.ty.field("", true).show(v);
                let day = if time.ty.meaning == Meaning::Timestamp { jssdb_types::time::format_date(int(&f.from).div_euclid(86_400_000_000)) } else { show(&f.from) };
                out.push((target.to_string(), format!(
                    "Die Blätter '{a}' und '{b}' haben {} gemeinsam, von {} bis {}, und '{target}' zählt sie doppelt. Ergänze in {}, wenn '{b}' gilt: WHERE {}",
                    count(f.rows), show(&f.from), show(&f.to), p.tables[target].sql.0, before(&ident(&field.name), a, &ident(&time.name), &format!("DATE '{day}'")))));
                // One is enough to look at all of them.
                break 'pairs;
            }
        }
    }
    out
}
