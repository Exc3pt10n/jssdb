//! Workbooks with several sheets: which of them belong together, and whether their periods overlap, so
//! that rows would count twice.

use crate::csv::{Format, Record, value};
use crate::database::ident;
use crate::extend;
use crate::model::{Kind, Project, Table, Type};
use crate::source::{Kind as FileKind, Look, Part, SHEET, fits, kind};
use crate::suggest::{Addition, Suggestion, are_years, date_type, name_of, names_year};
use crate::yaml::quote;
use jssdb_types::time::format_date;
use jssdb_types::{Meaning, Value};
use std::collections::{BTreeSet, HashMap};

/// Fewer equal rows can be chance.
const ENOUGH: usize = 3;
/// So many pairs of sheets are said something about.
const MOST: usize = 3;

pub fn names(all: &[impl AsRef<str>]) -> String {
    let all: Vec<String> = all.iter().map(|n| format!("'{}'", n.as_ref())).collect();
    match all.split_last() {
        Some((last, before)) if !before.is_empty() => format!("{} und {last}", before.join(", ")),
        _ => all.concat(),
    }
}

/// The value of `blatt`.
pub fn written(first: &str, more: &[String]) -> String {
    if more.is_empty() {
        return quote(first);
    }
    let all: Vec<String> = std::iter::once(first).chain(more.iter().map(String::as_str)).map(quote).collect();
    format!("[{}]", all.join(", "))
}

/// The line with the headings as `kopfzeile` says it, and the headings, if a sheet looks like a table.
fn head(rows: &[Record]) -> Option<(usize, BTreeSet<&str>)> {
    let filled = |r: &Record| r.values.iter().filter(|v| !v.trim().is_empty()).count();
    let most = rows.iter().take(20).map(filled).max()?;
    let at = rows.iter().position(|r| filled(r) == most)?;
    let (head, rest) = rows[at..].split_first()?;
    let used = (0..head.values.len()).filter(|i| !head.values[*i].trim().is_empty() || rest.iter().any(|r| r.values.get(*i).is_some_and(|v| !v.trim().is_empty())));
    let all: Vec<&str> = used.map(|i| head.values[i].trim()).collect();
    let set: BTreeSet<&str> = all.iter().copied().collect();
    let good = !rest.is_empty() && all.len() > 1 && set.len() == all.len() && !set.contains("") && all[0].parse::<f64>().is_err();
    good.then_some((if at == 0 { 0 } else { head.line }, set))
}

/// The sheets of a workbook that become one table, and the others.
#[derive(Debug)]
pub struct Group {
    /// `None` is the first one.
    pub sheet: Option<String>,
    pub more: Vec<String>,
    /// Tables with other columns.
    others: Vec<String>,
    /// Without a table, such as notes.
    empty: Vec<String>,
}

impl Group {
    /// Only `sheet`, or without one all that are like the first table.
    pub fn of(sheet: Option<&str>, look: &Look) -> Result<Group, String> {
        let all = look.sheets()?;
        let mut out = Group { sheet: sheet.map(String::from), more: Vec::new(), others: Vec::new(), empty: Vec::new() };
        if sheet.is_some() || all.len() < 2 {
            return Ok(out);
        }
        let heads: Vec<_> = all.iter().map(|(n, rows)| (n, rows.as_ref().ok().and_then(|r| head(r)))).collect();
        let Some((first, like)) = heads.iter().find(|h| h.1.is_some()) else { return Ok(out) };
        for (n, h) in heads.iter().filter(|h| h.0 != *first) {
            let list = match h {
                None => &mut out.empty,
                h if h == like => &mut out.more,
                Some(_) => &mut out.others,
            };
            list.push(n.to_string());
        }
        out.sheet = (!out.more.is_empty() || *first != &all[0].0).then(|| first.to_string());
        Ok(out)
    }

    pub fn all(&self) -> Vec<&str> {
        self.sheet.iter().chain(&self.more).map(String::as_str).collect()
    }

    /// Says what else the workbook has.
    pub fn warn(&self, file: &str, questions: &mut Vec<String>) {
        if let Some(one) = self.others.first() {
            questions.push(format!("Die Arbeitsmappe hat weitere Blätter mit anderen Spalten: {}. Sie sind noch nicht im Modell. Sollen sie dazu? Dann je Blatt: \
                                    jssdb app vorschlag PROJEKT PROJEKT/{file} --blatt \"{one}\"", names(&self.others)));
        }
        if !self.empty.is_empty() {
            questions.push(format!("In {} finde ich keine Tabelle mit Überschriften, deshalb wird dort nichts gelesen. Stimmt das?", names(&self.empty)));
        }
    }

    /// The rows of all its sheets. `part` says from now on where they are.
    pub fn read(&self, file: &str, look: &Look, part: &mut Part) -> Result<Rows, String> {
        part.more.clone_from(&self.more);
        part.told = true;
        Rows::read(file, look, part)
    }
}

/// The rows of several sheets. The last column says from which one they are.
pub struct Rows(pub Vec<Record>);

/// The column with the time.
#[derive(Clone, Copy)]
pub struct Time {
    at: usize,
    ty: Type,
}

impl Time {
    /// The day, or for numbers the month or year.
    fn of(self, r: &Record) -> Option<i64> {
        match value(r.values.get(self.at)?, self.ty, &Format::default())? {
            Value::Int64(v) if self.ty.meaning == Meaning::Timestamp => Some(v.div_euclid(86_400_000_000)),
            Value::Int64(v) => Some(v),
            _ => None,
        }
    }

    fn sql(self, v: i64) -> String {
        if self.ty == Type::INTEGER { v.to_string() } else { format!("DATE '{}'", format_date(v)) }
    }

    fn show(self, v: i64) -> String {
        if self.ty == Type::INTEGER {
            return v.to_string();
        }
        let day = format_date(v);
        let parts: Vec<&str> = day.split('-').rev().collect();
        parts.join(".")
    }
}

/// Which rows do not count, because another sheet has them, too.
pub struct Only {
    pub sql: String,
    time: Time,
    /// Sheets, and the day from which on their rows are left out.
    from: Vec<(String, i64)>,
}

struct Period<'a> {
    sheet: &'a str,
    from: i64,
    to: i64,
    rows: Vec<(i64, &'a Record)>,
}

impl Rows {
    fn read(file: &str, look: &Look, part: &Part) -> Result<Rows, String> {
        let (mut all, _) = look.lines(file, part, &Format::default())?;
        let width = all.first().map_or(0, |r| r.values.len());
        // As for a single sheet: columns without any content are only formatted.
        let used: Vec<bool> = (0..width).map(|i| all.iter().any(|r| r.values.get(i).is_some_and(|v| !v.trim().is_empty()))).collect();
        if used.contains(&false) {
            for r in &mut all {
                let mut used = used.iter();
                r.values.retain(|_| used.next().is_some_and(|u| *u));
            }
        }
        Ok(Rows(all))
    }

    pub fn head(&self) -> &[String] {
        self.0.first().map_or(&[], |r| &r.values)
    }

    pub fn time(&self) -> Option<Time> {
        let values = |i: usize| self.0[1..].iter().filter_map(|r| r.values.get(i)).map(|v| v.trim()).filter(|v| !v.is_empty()).collect::<Vec<_>>();
        let columns = || 0..self.head().len().saturating_sub(1);
        let date = |i: usize| {
            // Most columns show with their first values that they have no dates.
            let all = values(i);
            date_type(&all[..all.len().min(100)], &Format::default())?;
            date_type(&all, &Format::default()).filter(|_| !all.is_empty()).map(|ty| Time { at: i, ty })
        };
        let number = |i: usize| {
            let name = name_of(&self.head()[i]);
            let all = values(i);
            let months = || all.iter().all(|v| v.parse().is_ok_and(|m: i64| (190_001..=210_012).contains(&m) && (1..=12).contains(&(m % 100))));
            let fits = ["monat", "month"].contains(&name.as_str()) && months() || names_year(&name) && are_years(&all);
            (fits && !all.is_empty()).then_some(Time { at: i, ty: Type::INTEGER })
        };
        columns().find_map(date).or_else(|| columns().find_map(number))
    }

    fn periods(&self, time: Time) -> Vec<Period<'_>> {
        let mut out: Vec<Period> = Vec::new();
        for r in &self.0[1..] {
            let (Some(day), Some(sheet)) = (time.of(r), r.values.last()) else { continue };
            // They come one after the other.
            match out.last_mut().filter(|p| p.sheet == sheet) {
                Some(p) => {
                    (p.from, p.to) = (p.from.min(day), p.to.max(day));
                    p.rows.push((day, r));
                }
                None => out.push(Period { sheet, from: day, to: day, rows: vec![(day, r)] }),
            }
        }
        out.sort_by_key(|p| (p.from, p.to));
        out
    }

    /// Asks about rows of the same time in two sheets. Those that are the same are left out of the first one, if
    /// nothing is lost by it. `column` has the time and `field` the sheet.
    pub fn overlaps(&self, time: Time, (column, field): (&str, &str), questions: &mut Vec<String>) -> Option<Only> {
        let all = self.periods(time);
        let mut only = Only { sql: String::new(), time, from: Vec::new() };
        let mut said = Vec::new();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                let (from, to) = (b.from, a.to.min(b.to));
                if from > to || only.from.iter().any(|(s, cut)| s == a.sheet && *cut <= from) {
                    continue;
                }
                let within = |p: &Period<'_>| p.rows.iter().filter(|r| (from..=to).contains(&r.0)).count();
                let (own, other) = (within(a), within(b));
                if own == 0 || other == 0 {
                    continue;
                }
                let same = same(a, b, (from, to));
                let period = if from == to { format!("für {}", time.show(from)) } else { format!("von {} bis {}", time.show(from), time.show(to)) };
                let both = format!("Die Blätter '{}' und '{}' haben beide Zeilen {period}", a.sheet, b.sheet);
                if same == own && same >= ENOUGH && a.from < from && a.to <= b.to {
                    only.from.push((a.sheet.into(), from));
                    said.push(format!("{both}, und {} sind gleich. Damit sie nicht doppelt zählen, kommen sie nur aus '{}'. Stimmt das?", count(same as i64), b.sheet));
                } else if same >= ENOUGH && same * 2 >= own.min(other) {
                    said.push(format!(
                        "{both}, {} und {}, und {} sind gleich. So zählen sie doppelt. Welches Blatt gilt für diese Zeit? Das andere lässt in der Umrechnung eine Bedingung wie \
                         diese weg: WHERE {}", thousands(own as i64), thousands(other as i64), count(same as i64), before(&ident(field), a.sheet, &ident(column), &time.sql(from))));
                } else {
                    said.push(format!("{both}, {} und {}, davon {}. Alle zählen. Stimmt das, oder hat ein Blatt für diese Zeit einen neueren Stand?",
                        thousands(own as i64), thousands(other as i64), if same == 0 { "keine gleich".into() } else { format!("nur {} gleich", thousands(same as i64)) }));
                }
            }
        }
        let more = said.len().saturating_sub(MOST);
        questions.extend(said.into_iter().take(MOST));
        if more > 0 {
            questions.push(format!("Noch {more} weitere Paare von Blättern haben Zeilen aus derselben Zeit. Gehört das so?"));
        }
        let parts: Vec<String> = only.from.iter().map(|(sheet, cut)| before(&ident(field), sheet, &ident(column), &time.sql(*cut))).collect();
        only.sql = if let [one] = &parts[..] { one.clone() } else { parts.iter().map(|p| format!("({p})")).collect::<Vec<_>>().join(" AND ") };
        (!parts.is_empty()).then_some(only)
    }

    /// Only the rows that count, without the column with the sheet.
    pub fn without(mut self, only: Option<&Only>) -> Vec<Record> {
        let mut first = true;
        self.0.retain_mut(|r| {
            let sheet = r.values.pop();
            let head = std::mem::take(&mut first);
            head || !only.is_some_and(|o| o.from.iter().any(|(s, cut)| Some(s) == sheet.as_ref() && o.time.of(r).is_some_and(|d| d >= *cut)))
        });
        self.0
    }

    /// The heading of the time.
    pub fn heading(&self, time: Time) -> &str {
        &self.head()[time.at]
    }
}

/// Rows as people read them: 22.523 Zeilen.
pub fn count(n: i64) -> String {
    if n == 1 { "eine Zeile".into() } else { format!("{} Zeilen", thousands(n)) }
}

fn thousands(n: i64) -> String {
    let digits = n.to_string();
    let first = digits.len() % 3;
    let parts = [&digits[..first]].into_iter().filter(|p| !p.is_empty()).chain((first..digits.len()).step_by(3).map(|i| &digits[i..i + 3]));
    parts.collect::<Vec<_>>().join(".")
}

/// Rows of other sheets, and those of this one before the day.
pub fn before(field: &str, sheet: &str, column: &str, day: &str) -> String {
    format!("{field} <> '{}' OR {column} IS NULL OR {column} < {day}", sheet.replace('\'', "''"))
}

/// How many rows of this time are in both, where two equal ones need two others.
fn same(a: &Period, b: &Period, (from, to): (i64, i64)) -> usize {
    let values = |r: &'_ Record| -> u128 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        // Two sums, because many rows are compared.
        let sum = |seed: u8| {
            let mut h = DefaultHasher::new();
            seed.hash(&mut h);
            r.values[..r.values.len() - 1].hash(&mut h);
            u128::from(h.finish())
        };
        sum(1) << 64 | sum(2)
    };
    let within = |p: &Period| p.rows.iter().filter(|r| (from..=to).contains(&r.0)).map(|r| values(r.1)).collect::<Vec<_>>();
    let mut left: HashMap<u128, usize> = HashMap::new();
    within(a).into_iter().for_each(|r| *left.entry(r).or_default() += 1);
    within(b).into_iter().filter(|r| left.get_mut(r).filter(|n| **n > 0).map(|n| *n -= 1).is_some()).count()
}

/// If a table reads other sheets of this workbook with the same columns already, it gets these, too.
pub fn join(p: &Project, file: &str, look: &Look, group: &Group) -> Result<Option<Suggestion>, String> {
    let sheets = look.sheets()?;
    let Some(first) = sheets.first().map(|s| s.0.as_str()) else { return Ok(None) };
    let reads = |t: &Table| t.kind == Kind::Raw && t.origin.is_none() && kind(&t.file) == FileKind::Excel && (t.file == file || fits(&t.file, file).is_some());
    let known: BTreeSet<&str> = p.tables.values().filter(|t| reads(t)).flat_map(|t| t.part.sheets().map(|s| s.unwrap_or(first))).collect();
    let wanted = if group.sheet.is_some() { group.all() } else { vec![first] };
    let new: Vec<String> = wanted.iter().filter(|s| !known.contains(*s)).map(ToString::to_string).collect();
    if new.is_empty() && group.sheet.is_some() {
        let raw = p.tables.iter().find(|(_, t)| reads(t) && t.part.sheets().any(|s| wanted.contains(&s.unwrap_or(first)))).map_or("", |t| t.0);
        return Err(format!("{} schon die Tabelle '{raw}'. Ist die Datei neuer, dann lege sie als {file} ab und führe das Projekt aus. Für ein eigenes Modell gib mit --name einen anderen Namen an",
            if let [one] = wanted[..] { format!("das Blatt '{one}' liest") } else { format!("die Blätter {} liest", names(&wanted)) }));
    }
    let of = |name: &str| sheets.iter().find(|s| s.0 == name).and_then(|s| s.1.as_ref().ok()).and_then(|r| head(r));
    let (Some(one), false) = (new.first().and_then(|n| of(n)), known.is_empty()) else { return Ok(None) };
    let like = |t: &Table| of(t.part.sheet.as_deref().unwrap_or(first)).is_some_and(|h| h == one);
    let Some((raw, t)) = p.tables.iter().find(|(_, t)| reads(t) && like(t)) else { return Ok(None) };

    let path = format!("tabellen/{raw}.yaml");
    let old = std::fs::read_to_string(p.root.join(&path)).map_err(|e| format!("{path}: {e}"))?;
    let mut part = t.part.clone();
    part.sheet.get_or_insert_with(|| first.into());
    part.more.extend(new.iter().cloned());
    part.told = true;
    let all = written(part.sheet.as_deref().unwrap_or(first), &part.more);
    let known_field = t.fields.iter().find(|f| f.heading == SHEET).map(|f| f.name.clone());
    let field = known_field.clone().unwrap_or_else(|| if t.fields.iter().any(|f| f.name == "blatt") { "blatt_name".into() } else { "blatt".into() });
    let line = format!("{field}: {{typ: text, aus_blatt: ja}}");
    let text = with_sheets(&old, &all).and_then(|text| if known_field.is_some() { Some(text) } else { extend::add(&text, "felder", std::slice::from_ref(&line), true) });
    let Some(text) = text else {
        return Err(format!("{} dieselben Spalten wie die Tabelle '{raw}', die schon andere Blätter dieser Datei liest. Schreib in {path}: blatt: {all}, und unter 'felder': {line}. \
                            Für ein eigenes Modell gib mit --name einen anderen Namen an", have(&new)));
    };
    let mut s = Suggestion::default();
    s.questions.push(format!("{} dieselben Spalten wie die Tabelle '{raw}', die schon {} liest. Ich habe {} dort ergänzt, statt ein zweites Modell anzulegen. Der nächste Lauf liest die Datei \
                              neu. Stimmt das? Für ein eigenes Modell gib mit --name einen anderen Namen an",
        have(&new), names(&t.part.sheets().map(|s| s.unwrap_or(first)).collect::<Vec<_>>()), if new.len() == 1 { "es" } else { "sie" }));
    s.changes.push(Addition { file: path, old, new: text });
    let rows = Rows::read(file, look, &part)?;
    let time = rows.time().and_then(|time| Some((time, t.fields.iter().find(|f| f.heading.trim() == rows.heading(time).trim())?)));
    if let Some((time, column)) = time && let Some(only) = rows.overlaps(time, (&column.name, &field), &mut s.questions) {
        let filled = extend::filled_by(p, raw);
        for (name, d) in filled {
            let (file, sql) = &d.sql;
            if extend::rest(sql) == ["from", raw.as_str()] {
                let new = format!("{}\nWHERE {}\n", sql.trim_end().trim_end_matches(';').trim_end(), only.sql);
                s.changes.push(Addition { file: file.clone(), old: sql.clone(), new });
            } else {
                s.questions.push(format!("Ergänze dafür in {file} selbst die Bedingung, sonst zählt '{name}' diese Zeilen doppelt: {}", only.sql));
            }
        }
    }
    Ok(Some(s))
}

fn have(sheets: &[String]) -> String {
    if sheets.len() == 1 { format!("Das Blatt {} hat", names(sheets)) } else { format!("Die Blätter {} haben", names(sheets)) }
}

/// The text of a table that reads these sheets. `None` if `blatt` takes more than one line.
fn with_sheets(text: &str, all: &str) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    if let Some(at) = lines.iter().position(|l| l.starts_with("blatt:")) {
        let more = lines.get(at + 1).is_some_and(|l| l.starts_with([' ', '-', '\t']));
        if more || lines[at].trim_end().ends_with(':') {
            return None;
        }
        lines[at] = format!("blatt: {all}");
    } else {
        let at = lines.iter().position(|l| l.starts_with("datei:"))?;
        lines.insert(at + 1, format!("blatt: {all}"));
    }
    Some(lines.join("\n") + "\n")
}
