//! `Belege`: the single rows of the view behind a number of a report.

use crate::access::{LISTED, LONG, Reach, list_table, literal};
use crate::check::{limit_sql, texts, view_sql};
use crate::database::{ident, query};
use crate::export::{filters_text, measure_label, trait_label};
use crate::formula;
use crate::model::{How, Project, Report, Selected, Structure, Type};
use crate::report::{Pivot, filtered, run, show_measure, today};
use crate::structure::{Origin, conditions, with_needs};
use crate::total::Unit;
use jssdb_storage::Database;
use jssdb_types::Value;
use std::collections::HashMap;

/// So many rows fit into a file that a spreadsheet opens in reasonable time.
pub const MOST_IN_FILE: usize = 100_000;

pub struct Documents {
    /// How the rows are labelled and limited.
    pub report: Report,
    /// A line for each row.
    pub rows: Pivot,
    /// How many there are, also those that are not in `rows`.
    pub count: i64,
    /// For each `Kennzahl` the sum over all of them as people read it, or nothing if it has none.
    pub sums: Vec<String>,
    /// Which number of the report it is.
    pub about: Vec<String>,
    /// What else people should know to compare them with that number.
    pub notes: Vec<String>,
}

/// The `Kennzahlen` of the rows behind a figure of the report. `None` if it is planned or depends on other lines, and for a
/// plain one the name alone.
fn booked<'a>(r: &'a Report, name: &'a str) -> Option<Vec<&'a str>> {
    let Some(c) = r.computed.iter().find(|c| c.name == name) else {
        // Behind a space or a point stands a version, and nobody booked what is planned.
        return (!name.contains([' ', '.'])).then(|| vec![name]);
    };
    if matches!(c.how, How::Running(_)) {
        return None;
    }
    let all: Vec<&str> = formula::names(c).into_iter().filter_map(|n| booked(r, n)).flatten().collect();
    (!all.is_empty()).then_some(all)
}

/// Whether `Belege` can be shown: for each cell of a line, and the lines that have none.
pub fn open(p: &Project, r: &Report, found: &Pivot) -> Option<(Vec<bool>, Vec<usize>)> {
    if r.documents.is_empty() {
        return None;
    }
    let lines = r.column.as_ref().and_then(|c| p.structures.get(&c.0)).map(|s| &s.lines);
    let figures: Vec<bool> = found.measures.iter().map(|f| booked(r, &f.name).is_some()).collect();
    let across = (0..found.across.len()).map(|a| lines.is_none_or(|l| matches!(l[a].what, Selected::Rows { .. })));
    let cells = across.flat_map(|a| figures.iter().map(move |f| a && *f)).collect();
    Some((cells, (0..found.lines.len()).filter(|n| found.origin(*n) == Some(&Origin::Formula)).collect()))
}

/// The condition for rows with one of these values, or with none of them.
struct Conditions<'a> {
    p: &'a Project,
    day: i64,
    db: Database,
    /// The tables of long lists, each row of the view at most once.
    joins: String,
    all: Vec<String>,
}

impl Conditions<'_> {
    fn values(&mut self, of: &str, values: &[Value], without: bool) -> Result<(), String> {
        let of = self.p.base(of);
        let (ty, column) = (self.p.traits.get(of).map_or(Type::TEXT, |t| t.ty), ident(of));
        let known: Vec<Value> = values.iter().filter(|v| **v != Value::Null).cloned().collect();
        let empty = known.len() < values.len();
        let list = if known.len() > LONG {
            let name = format!("jssdb_beleg_{}", self.all.len());
            self.db.insert(&name, list_table(&known, ty)?);
            self.joins += &format!(" LEFT JOIN {name} ON {name}.{LISTED} = sicht.{column}");
            Some(format!("{name}.{LISTED} IS {}", if without { "NULL" } else { "NOT NULL" }))
        } else if known.is_empty() {
            None
        } else {
            let one = |v: &Value| format!("{column} {} {}", if without { "<>" } else { "=" }, literal(v, ty));
            Some(known.iter().map(one).collect::<Vec<_>>().join(if without { " AND " } else { " OR " }))
        };
        self.all.push(match (list, empty, without) {
            (Some(l), false, false) => format!("({l})"),
            (Some(l), true, false) => format!("({column} IS NULL OR {l})"),
            (None, true, false) => format!("{column} IS NULL"),
            (None, false, false) => "1 = 0".into(),
            // A row without a value is none of them.
            (Some(l), false, true) => format!("({column} IS NULL OR ({l}))"),
            (Some(l), true, true) => format!("({column} IS NOT NULL AND {l})"),
            (None, true, true) => format!("{column} IS NOT NULL"),
            (None, false, true) => "1 = 1".into(),
        });
        Ok(())
    }

    /// The rows that a line of a structure selects, or with `None` those that no line does.
    fn line(&mut self, s: &Structure, line: Option<usize>) -> Result<(), String> {
        let selected = |i: usize| {
            let Selected::Rows { any, .. } = &s.lines[i].what else { return Ok(None) };
            let any = any.iter().map(|all| Ok(format!("({})", conditions(self.p, all, self.day)?.join(" AND ")))).collect::<Result<Vec<_>, String>>()?;
            Ok::<_, String>(Some(any.join(" OR ")))
        };
        let sql = match line {
            Some(i) => selected(i)?.map(|s| format!("({s})")).ok_or(NOT_BOOKED)?,
            None => {
                let all = (0..s.lines.len()).filter_map(|i| selected(i).transpose()).collect::<Result<Vec<_>, _>>()?;
                // A condition on a missing value is neither true nor false.
                format!("CASE WHEN {} THEN 1 ELSE 0 END = 0", all.join(" OR "))
            }
        };
        self.all.push(sql);
        Ok(())
    }
}

const NOT_BOOKED: &str = "zu dieser Zahl gibt es keine Belege, der Bericht berechnet sie aus anderen Zeilen oder Spalten";

/// The rows behind a cell of a report as it is `shown`, at most `most` of them.
pub fn documents(p: &Project, shown: &Report, (line, cell): (usize, usize), most: usize, reach: &Reach, db: &Database) -> Result<Documents, String> {
    if shown.documents.is_empty() {
        return Err("dieser Bericht zeigt keine Belege. Das Modell nennt sie mit 'belege'".into());
    }
    let found = run(p, shown, reach, db)?;
    let count = found.measures.len();
    let (keys, cells) = found.lines.get(line).ok_or("diese Zeile gibt es nicht mehr")?;
    if cell >= cells.len() {
        return Err("diese Spalte gibt es nicht mehr".into());
    }
    let (figure, a) = (&found.measures[cell % count], cell / count);
    let own = booked(shown, &figure.name).ok_or("zu Planwerten und laufenden Summen gibt es keine Belege")?;
    let day = match &found.across[a] {
        Value::Int64(d) if shown.course.is_some() => *d,
        _ => shown.day.unwrap_or_else(today),
    };
    let mut filters = shown.filters.clone();
    let mut needed: Vec<&str> = shown.documents.iter().map(|d| d.0.as_str()).collect();
    for (t, _) in shown.rows.iter().chain(shown.column.iter().filter(|_| shown.course.is_none())) {
        needed.push(p.base(t));
        filters.extend(p.structures.get(t).iter().flat_map(|s| s.scope.iter().cloned()));
    }
    needed.extend(filters.iter().map(|f| p.base(&f.0)));
    let (mut about, mut notes) = (Vec::new(), Vec::new());
    let mut lists = reach.with_lists(p, db)?;
    let limits = filtered(p, &filters, day, &mut lists)?;
    let mut all = Conditions { p, day, db: lists, joins: String::new(), all: vec![limits.0] };
    for (t, limit) in limits.1 {
        all.all.push(limit_sql(p, t, limit, day).map_err(|e| e.1)?);
    }
    let mut turned = false;
    for (i, (key, said)) in keys.iter().zip(found.head(keys)).enumerate() {
        let of = &shown.rows[i].0;
        about.push(format!("{}: {said}", trait_label(p, of)));
        match (p.structures.get(of), found.origin(line)) {
            (None, Some(Origin::Values(values))) if p.arranges(of) => all.values(of, values, false)?,
            (Some(s), Some(Origin::Line(n, value))) => {
                all.line(s, *n)?;
                if let (Some(v), Some((detail, _))) = (value, &s.detail) {
                    needed.push(detail);
                    all.values(detail, std::slice::from_ref(v), false)?;
                }
                turned ^= n.is_some_and(|n| matches!(s.lines[n].what, Selected::Rows { reversed: true, .. }));
            }
            _ if p.arranges(of) => return Err(NOT_BOOKED.into()),
            _ if i == 0 && !found.firsts().is_empty() => {
                let rest = found.rest_key() == Some(key);
                let values: Vec<Value> = found.firsts().iter().filter(|f| rest || f.1 == *key).map(|f| f.0.clone()).collect();
                all.values(of, &values, rest)?;
            }
            _ => all.values(of, std::slice::from_ref(key), false)?,
        }
    }
    if let Some((of, _)) = &shown.column {
        about.push(format!("{}: {}", trait_label(p, of), found.over(&found.across[a])));
        match p.structures.get(of) {
            Some(s) => {
                all.line(s, Some(a))?;
                turned ^= matches!(s.lines[a].what, Selected::Rows { reversed: true, .. });
            }
            None if shown.course.is_some() => {}
            None => all.values(of, std::slice::from_ref(&found.across[a]), false)?,
        }
    }
    let label = measure_label(p, &shown.view.0, &shown.computed, &figure.name);
    about.push(format!("{label}: {}", found.cell(line, cell)));
    if turned {
        notes.push("Der Bericht dreht hier das Vorzeichen um.".to_string());
    }
    if shown.computed.iter().any(|c| c.name == figure.name) {
        notes.push(format!("Der Bericht berechnet {label} aus diesen Zeilen."));
    }

    // Also those that only a formula needs, or nobody could follow it.
    let mut measures: Vec<&str> = shown.measures.iter().map(|m| m.0.as_str()).collect();
    for n in &own {
        if !measures.contains(n) {
            measures.push(n);
        }
    }
    all.all.push(format!("({})", own.iter().map(|m| format!("{} IS NOT NULL", ident(m))).collect::<Vec<_>>().join(" OR ")));
    let units: Vec<Option<String>> = measures.iter().map(|m| p.figure(&shown.view.0, m).and_then(|f| f.unit)).collect();
    needed.extend(units.iter().flatten().map(String::as_str));
    let Conditions { all: conditions, db, joins, .. } = all;
    let from = format!("{} AS sicht{joins} WHERE {}", view_sql(p, &shown.view.0, &with_needs(p, &needed), day, reach), conditions.join(" AND "));

    // The sums tell whether these are the rows of the number. What is an average or the last value has none.
    let adds = |m: &str| p.figure(&shown.view.0, m).is_none_or(|f| f.total.is_sum());
    // For each how many rows have it, the sum, and how many units these have, which one, and whether one lacks it.
    let sums: Vec<String> = measures.iter().zip(&units).enumerate().map(|(i, (m, unit))| {
        let (m, sum) = (ident(m), if adds(m) { "SUM" } else { "MAX" });
        let [different, one, with] = unit.as_ref().map_or([(); 3].map(|()| "0".into()), |u| {
            let u = format!("CASE WHEN {m} IS NOT NULL THEN {} END", ident(u));
            [format!("COUNT(DISTINCT {u})"), format!("MIN({u})"), format!("COUNT({u})")]
        });
        format!("COUNT({m}) AS jssdb_n{i}, {sum}({m}) AS jssdb_s{i}, {different} AS jssdb_d{i}, {one} AS jssdb_u{i}, {with} AS jssdb_w{i}")
    }).collect();
    let total = query(&format!("SELECT COUNT(*) AS jssdb_anzahl, {} FROM {from}", sums.join(", ")), &db)?;
    let (row, fields) = (total.rows.first().ok_or("die Summen fehlen")?, &total.schema.fields);
    let whole = |v: &Value| if let Value::Int64(n) = v { *n } else { 0 };
    // Columns without any value say nothing.
    let kept: Vec<usize> = (0..measures.len()).filter(|i| whole(&row[1 + 5 * i]) > 0).collect();
    let unit_type = |u: &str| p.traits.get(u).map_or(Type::TEXT, |t| t.ty).field("einheit", true);
    let sums = kept.iter().map(|&i| {
        let at = 1 + 5 * i;
        if !adds(measures[i]) {
            return String::new();
        }
        let sum = show_measure(&fields[at + 1], &row[at + 1]);
        match &units[i] {
            None => sum,
            Some(u) if whole(&row[at + 2]) == 1 && row[at + 4] == row[at] => format!("{sum} {}", unit_type(u).show(&row[at + 3])),
            Some(_) if whole(&row[at + 2]) == 0 => format!("{sum} {}", Unit::UNKNOWN),
            Some(_) => "*".into(),
        }
    }).collect();
    if shown.convert.is_some() && kept.iter().any(|&i| units[i].is_some()) {
        notes.push("Die Beträge stehen hier in ihrer eigenen Währung oder Einheit, der Bericht rechnet sie um.".into());
    }

    let traits: Vec<String> = shown.documents.iter().map(|d| ident(&d.0)).collect();
    let figures = kept.iter().map(|&i| ident(measures[i]));
    let beside = kept.iter().filter_map(|&i| units[i].as_ref().map(|u| format!("{} AS jssdb_einheit{i}", ident(u))));
    let select: Vec<String> = traits.iter().cloned().chain(figures).chain(beside).collect();
    let rows = query(&format!("SELECT {} FROM {from} ORDER BY {} LIMIT {most}", select.join(", "), traits.join(", ")), &db)?;
    let n = traits.len();
    let texts: Vec<HashMap<String, String>> = shown.documents.iter().map(|d| texts(p, &d.0, day, &db)).collect::<Result<_, _>>()?;
    let mut with_unit = n + kept.len();
    let units = kept.iter().filter_map(|&i| {
        let u = units[i].as_ref()?;
        let (at, own) = (with_unit, n + kept.iter().position(|k| *k == i)?);
        with_unit += 1;
        let one = |r: &Vec<Value>| vec![if r[own] == Value::Null { Unit::Nothing } else { Unit::One(r[at].clone()) }];
        Some((measures[i].to_string(), rows.rows.iter().map(one).collect(), unit_type(u)))
    }).collect();
    let lines = rows.rows.into_iter().map(|mut r| {
        r.truncate(n + kept.len());
        let cells = r.split_off(n);
        (r, cells)
    }).collect();
    let fields = rows.schema.fields;
    let pivot = Pivot::of_rows(fields[..n].to_vec(), fields[n..n + kept.len()].to_vec(), lines, texts, units);
    let report = Report {
        title: format!("Belege: {}", shown.title), rows: shown.documents.clone(), column: None, course: None, computed: Vec::new(), sort: None, convert: None, lights: Vec::new(), ..shown.clone()
    };
    Ok(Documents { rows: pivot, count: whole(&row[0]), sums, about, notes, report })
}

impl Documents {
    /// What a file says above its rows.
    pub fn told(&self, p: &Project) -> Vec<String> {
        let more = (self.count as usize > self.rows.lines.len()).then(|| format!("Nur die ersten {} von {} Belegen", self.rows.lines.len(), self.count));
        filters_text(p, &self.report, false).into_iter().chain(self.about.iter().cloned()).chain(self.notes.iter().cloned()).chain(more).collect()
    }
}
