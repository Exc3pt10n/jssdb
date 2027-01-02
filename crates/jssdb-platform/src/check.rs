//! Checks what the files of a project say about each other, without any data.

use crate::access::{EVERYTHING, Reach};
use crate::build::{ERRORS, STATE, journal_schema, table_schema};
use crate::database::{check_insert, describe, ident, output, query};
use crate::allowed::Domain;
use crate::total::Figure;
use crate::calendar::{Derived, Part};
use crate::formula;
use crate::functions;
use crate::hierarchy;
use crate::model::{Attribute, Chart, Computed, Course, Fold, Grant, Hierarchy, How, Journal, Kind, Limit, NOT_KNOWN, Planning, Problem, Project, Rates, Report, Role, Rule, Selected, Selection, Show, Source, Structure, Table, Total, Trait, Type, Update, Validity, ViewQuery, hint};
use crate::report::today;
use crate::structure::{with_columns, with_needs};
use jssdb_sql::SqlError;
use jssdb_storage::Database;
use jssdb_types::{DataType, Meaning, Value};
use jssdb_types::time::format_date;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The columns of a view: `Merkmale` and `Kennzahlen` of all its tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Columns {
    pub traits: Vec<String>,
    pub measures: Vec<String>,
}

/// Attributes of one `Merkmal`, kept in a table with that `Merkmal` as its key.
pub struct Master<'a> {
    pub of: String,
    pub table: &'a str,
    /// The first part of the key of the table.
    pub key: &'a str,
    /// The second part of the key, if values change over time: the day from which they hold.
    pub since: Option<&'a str>,
    /// The first and the last day on which a row holds, if the table says so.
    pub valid: Option<&'a Validity>,
    pub columns: Vec<String>,
    /// What the columns are called outside the table.
    pub attributes: Vec<String>,
}

impl Project {
    pub fn view_columns(&self, view: &str) -> Columns {
        let mut c = self.stored_columns(view);
        let more: Vec<_> = self.master_data(&c).into_iter().flat_map(|m| m.attributes).collect();
        c.traits.extend(more);
        let more: Vec<_> = self.derived(&c.traits).into_iter().map(|d| d.0.to_string()).filter(|d| !c.traits.contains(d)).collect();
        c.traits.extend(more);
        c
    }

    /// The `Merkmale` that follow from the `known` ones, each behind the one that it follows from.
    pub fn derived(&self, known: &[String]) -> Vec<(&str, &Derived)> {
        let mut out: Vec<(&str, &Derived)> = Vec::new();
        // From a time follows the day, from that the month, and from both all others.
        let step = |p: Part| match p { Part::Day => 0, Part::Month => 1, _ => 2 };
        for now in 0..3 {
            for (name, t) in &self.traits {
                let Some(d) = t.derived.as_ref().filter(|d| step(d.part) == now) else { continue };
                if known.contains(&d.of.0) || out.iter().any(|o| o.0 == d.of.0) {
                    out.push((name, d));
                }
            }
        }
        out
    }

    /// Whether a `Merkmal` holds days, not months like 202701.
    pub fn is_day(&self, name: &str) -> bool {
        self.traits.get(name).is_some_and(|t| matches!(t.ty.meaning, Meaning::Date | Meaning::Timestamp))
    }

    /// How a `Kennzahl` of a view becomes one value for several rows, if not simply by a sum.
    pub fn figure(&self, view: &str, measure: &str) -> Option<Figure> {
        let f = self.measure(view, measure)?;
        let sum = Total { fold: Fold::Sum, over: None };
        (f.total.is_some() || f.unit_of.is_some()).then(|| Figure {
            name: measure.into(),
            total: f.total.clone().unwrap_or(sum),
            unit: f.unit_of.as_ref().map(|u| u.0.clone()),
        })
    }

    pub fn measure(&self, view: &str, measure: &str) -> Option<&crate::model::Field> {
        self.view_measures(view).into_iter().find(|f| f.name == measure)
    }

    pub fn stored_columns(&self, view: &str) -> Columns {
        let mut c = Columns::default();
        if let Some(q) = self.views.get(view).and_then(|v| v.query.as_ref()) {
            c.traits.extend(q.traits.iter().map(|(t, _)| t.clone()));
            c.measures.extend(q.measures.iter().map(|m| m.name.clone()));
        }
        let tables = self.views.get(view).into_iter().flat_map(|v| &v.tables);
        for t in tables.filter_map(|(t, _)| self.tables.get(t)) {
            for (name, _) in t.key.iter().chain(&t.attributes) {
                if !c.traits.contains(name) {
                    c.traits.push(name.clone());
                }
            }
            for f in &t.fields {
                if !c.measures.contains(&f.name) {
                    c.measures.push(f.name.clone());
                }
            }
        }
        c
    }

    /// The `Merkmale` that say something about what is planned: its own, and their attributes unless
    /// the tables of the view have their own values for these.
    pub fn plan_traits(&self, plan: &Planning) -> Vec<String> {
        let (mut known, stored) = (Columns::default(), self.stored_columns(&plan.view.0).traits);
        known.traits = plan.traits.iter().map(|(t, _)| t.clone()).collect();
        let more: Vec<_> = self.master_data(&known).into_iter().flat_map(|m| m.attributes).filter(|a| !stored.contains(a)).collect();
        known.traits.extend(more);
        // These are computed the same way everywhere, so what the tables have does not matter.
        let more: Vec<_> = self.derived(&known.traits).into_iter().map(|d| d.0.to_string()).filter(|d| !known.traits.contains(d)).collect();
        known.traits.extend(more);
        known.traits
    }

    /// Where to find attributes of the `Merkmale` that the tables themselves lack, and attributes of these.
    pub fn master_data(&self, c: &Columns) -> Vec<Master<'_>> {
        let (mut known, mut out, mut at) = (c.traits.clone(), Vec::new(), 0);
        while let Some(name) = known.get(at).cloned() {
            at += 1;
            let Some(master) = self.traits.get(&name).and_then(|t| t.master.as_ref()) else { continue };
            let Some((table, t)) = self.tables.get_key_value(&master.0) else { continue };
            let until = t.valid.as_ref().map(|v| v.to.0.as_str());
            // The key as it lives in the model, not in `known`.
            let key = self.traits.get_key_value(self.refers(&name)).map_or("", |k| k.0);
            // With `attribut` the columns of the other table would say something else than elsewhere.
            let mut all: Vec<(String, String)> = Vec::new();
            if key == name {
                // How long a row holds says nothing about the value.
                all.extend(t.attributes.iter().filter(|(a, _)| !known.contains(a) && Some(a.as_str()) != until).map(|(a, _)| (a.clone(), a.clone())));
            }
            let own = self.traits.iter().filter_map(|(n, o)| Some((n, o.attribute.as_ref().filter(|a| a.of.0 == name)?)));
            all.extend(own.filter(|(n, _)| !known.contains(n)).map(|(n, a)| (a.field.0.clone(), n.clone())));
            all.retain(|(c, _)| t.attributes.iter().any(|(a, _)| a == c));
            if !all.is_empty() {
                let (columns, attributes): (Vec<_>, Vec<_>) = all.into_iter().unzip();
                known.extend(attributes.iter().cloned());
                out.push(Master { of: name, table, key, since: t.key.get(1).map(|k| k.0.as_str()), valid: t.valid.as_ref(), columns, attributes });
            }
        }
        out
    }

    /// Empty tables as the model describes them. Tables with unknown parts are left out.
    pub fn empty_database(&self) -> Database {
        let mut db = Database::default();
        for (name, t) in &self.tables {
            if let Some(Ok(table)) = table_schema(self, t).map(|f| jssdb_storage::Table::from_rows(f, &[])) {
                db.insert(name, table);
            }
        }
        db
    }

    /// The tables with a query, each behind those it reads. `Err` names tables that wait for each other.
    pub fn order(&self) -> Result<Vec<(&str, Vec<String>)>, Vec<String>> {
        let db = self.empty_database();
        let derived = self.tables.iter().filter(|(_, t)| t.kind != Kind::Raw);
        let mut open: BTreeMap<&str, Vec<String>> =
            derived.map(|(n, t)| (n.as_str(), describe(&t.sql.1, &db).map_or(Vec::new(), |d| d.tables))).collect();
        let mut out = Vec::new();
        while !open.is_empty() {
            let ready = open.iter().find(|(_, reads)| !reads.iter().any(|r| open.contains_key(r.as_str())));
            let Some(name) = ready.map(|(n, _)| *n) else {
                return Err(open.keys().map(|n| n.to_string()).collect());
            };
            let reads = open.remove(name).unwrap_or_default();
            out.push((name, reads));
        }
        Ok(out)
    }
}

/// What `Stammdaten` say about the values of some `Merkmale` on a day.
pub struct Attributes {
    traits: Vec<jssdb_types::Field>,
    masters: Vec<Lookup>,
    /// What follows from another `Merkmal`: both names, and the type of the other one.
    derived: Vec<(String, Derived, Meaning)>,
}

/// Rows of one table by the value of its `Merkmal`, as `Field::show` writes it.
struct Lookup {
    of: String,
    key: jssdb_types::Field,
    names: Vec<String>,
    rows: HashMap<String, Vec<Value>>,
}

impl Attributes {
    pub fn read(p: &Project, traits: &[&str], day: i64, db: &Database) -> Result<Attributes, String> {
        let columns = Columns { traits: traits.iter().map(|t| t.to_string()).collect(), measures: Vec::new() };
        let mut masters = Vec::new();
        let mut names = columns.traits.clone();
        for m in p.master_data(&columns) {
            names.extend(m.attributes.iter().cloned());
            let mut r = query(&format!("SELECT * FROM {} AS stamm", master_sql(m.table, m.key, (m.since, m.valid), &m.columns, &m.attributes, day)), db)?;
            let key = r.schema.fields.remove(0);
            let rows = r.rows.into_iter().map(|mut row| (key.show(&row.remove(0)), row)).collect();
            masters.push(Lookup { of: m.of, key, names: m.attributes, rows });
        }
        let meaning = |n: &str| p.traits.get(n).map_or(Meaning::Plain, |t| t.ty.meaning);
        let derived = p.derived(&names).into_iter().map(|(n, d)| (n.to_string(), d.clone(), meaning(&d.of.0))).collect();
        let field = |t: &&str| p.traits.get(*t).map(|m| m.ty.field(t, true)).ok_or(format!("das Merkmal '{t}' gibt es nicht"));
        Ok(Attributes { traits: traits.iter().map(field).collect::<Result<_, _>>()?, masters, derived })
    }

    /// Everything that `of` may say something about.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let masters = self.masters.iter().flat_map(|m| m.names.iter().map(String::as_str));
        self.traits.iter().map(|f| f.name.as_str()).chain(masters).chain(self.derived.iter().map(|d| d.0.as_str()))
    }

    /// All that is known about these values of the `Merkmale`, themselves included. Never NULL.
    pub fn of(&self, key: &[Value]) -> HashMap<&str, Value> {
        let mut known: HashMap<&str, Value> = self.traits.iter().map(|f| f.name.as_str()).zip(key.iter().cloned()).collect();
        known.retain(|_, v| *v != Value::Null);
        for m in &self.masters {
            let row = known.get(m.of.as_str()).and_then(|v| m.rows.get(&m.key.show(v)));
            for (name, v) in m.names.iter().zip(row.into_iter().flatten()) {
                if *v != Value::Null {
                    known.insert(name, v.clone());
                }
            }
        }
        for (name, d, meaning) in &self.derived {
            if let Some(v) = known.get(d.of.0.as_str()).and_then(|v| d.value(v, *meaning)) {
                known.insert(name, v);
            }
        }
        known
    }
}

/// What is allowed but perhaps not meant or hard to read. Not in the form of mistakes, which programs look for.
pub fn hints(p: &Project) -> Vec<String> {
    let mut all: Vec<Problem> = same_names(p).into_iter().chain(crowded_charts(p)).chain(hard_to_use(p)).chain(calendar_years(p)).chain(counted_twice(p)).chain(untold_sheets(p)).chain(crate::twice::find(p)).chain(left_out(p)).collect();
    // One hint for a file is enough to look at it, also if it stands at the other of two that are alike.
    let named = |h: &Problem, file: &str| file.rsplit('/').next().and_then(|f| f.strip_suffix(".yaml")).is_some_and(|n| h.message.contains(&format!("'{n}'")));
    let unused: Vec<_> = crate::unused::find(p).into_iter().filter(|u| !all.iter().any(|h| h.file == u.file || named(h, &u.file))).collect();
    all.extend(unused);
    all.into_iter().map(|h| format!("Hinweis: In {}, Zeile {}: {}", h.file, h.line, h.message)).collect()
}

/// Tables with several sheets and no column that tells them apart. Then no run can find rows that two sheets have.
fn untold_sheets(p: &Project) -> Vec<Problem> {
    let untold = |t: &Table| !t.part.more.is_empty() && !t.fields.iter().any(|f| f.heading == crate::source::SHEET);
    p.tables.iter().filter(|(_, t)| untold(t)).map(|(n, t)| Problem { file: format!("tabellen/{n}.yaml"), line: t.line, message: format!(
        "'{n}' liest mehrere Blätter, aber kein Feld sagt, aus welchem eine Zeile ist. Haben zwei Blätter dieselben Zeilen, fällt das dann nicht auf. Ergänze unter 'felder': \
         blatt: {{typ: text, aus_blatt: ja}}") }).collect()
}

/// Reports and plannings that a role with `alle` does not show.
fn left_out(p: &Project) -> Vec<Problem> {
    let of = |(name, r): (&String, &Role)| {
        let file = format!("rollen/{name}.yaml");
        let all: BTreeSet<_> = r.left_out.iter().map(|(what, _, of, line)| (*line, *what, of)).collect();
        all.into_iter().map(move |(line, what, of)| {
            let names: Vec<_> = r.left_out.iter().filter(|(w, _, o, l)| (*l, *w, o) == (line, what, of)).map(|l| format!("'{}'", l.1)).collect();
            Problem { file: file.clone(), line, message: format!(
                "'alle' zeigt hier {} nicht: {}. Dort fehlt '{of}' aus 'werte', also wäre offen, welche Zeilen erlaubt sind. Sollen \
                 Menschen mit dieser Rolle sie sehen, dann in einer zweiten Rolle", if what == "berichte" { "diese Berichte" } else { "diese Planungen" }, names.join(", ")) }
        }).collect::<Vec<_>>()
    };
    p.roles.iter().flat_map(of).collect()
}

/// Charts with a bar for each value of a column.
fn crowded_charts(p: &Project) -> Vec<Problem> {
    let bars = |file: String, line: usize, r: &Report| r.column.as_ref().map(|(column, _)| Problem {
        file,
        line,
        message: format!(
            "'balken' zeichnet einen Balken je '{column}', also viele nebeneinander. Für einen Vergleich über alles nimm einen \
             eigenen Bericht ohne 'spalten'"),
    });
    let reports = p.reports.iter().filter(|(_, r)| r.chart == Some(Chart::Bars));
    let tiles = p.overviews.iter().flat_map(|(name, o)| o.tiles.iter().map(move |t| (name, t))).filter(|(_, t)| t.show == Show::Chart(Chart::Bars));
    let of_reports = reports.filter_map(|(name, r)| bars(format!("berichte/{name}.yaml"), r.line, r));
    of_reports.chain(tiles.filter_map(|(name, t)| bars(format!("uebersichten/{name}.yaml"), t.report.1, p.reports.get(&t.report.0)?))).collect()
}

/// Formulas of structures that count the same rows in two of their lines.
fn counted_twice(p: &Project) -> Vec<Problem> {
    let of = |(name, s): (&String, &Structure)| {
        let file = format!("strukturen/{name}.yaml");
        s.doubled(p).into_iter().map(move |(line, message)| Problem { file: file.clone(), line, message })
    };
    p.structures.iter().flat_map(of).collect()
}

/// Years and quarters of the calendar where the model only knows those of a financial year.
fn calendar_years(p: &Project) -> Vec<Problem> {
    let mut out = Vec::new();
    let mut look = |file: String, all: &mut dyn Iterator<Item = &(String, usize, Limit)>| {
        for (_, line, limit) in all {
            if let Limit::Period(period) = limit && let Some(own) = period.financial(p) {
                let of = &period.of.0;
                out.push(Problem { file: file.clone(), line: *line, message: format!("'zeitraum: {of}' beginnt hier im Januar. Wie im Merkmal '{own}' beginnt es mit 'zeitraum: {own}'") });
            }
        }
    };
    for (name, r) in &p.reports {
        look(format!("berichte/{name}.yaml"), &mut r.filters.iter());
    }
    for (name, s) in &p.structures {
        look(format!("strukturen/{name}.yaml"), &mut s.limits());
    }
    for (name, o) in &p.overviews {
        look(format!("uebersichten/{name}.yaml"), &mut o.tiles.iter().flat_map(|t| &t.filters));
    }
    out
}

/// A filter that lists more is probably meant the other way round.
const MANY_VALUES: usize = 15;

/// Filters that list very many values, overviews whose readers cannot choose the day although every report allows it, and tiles with
/// tables that are far wider than the page.
fn hard_to_use(p: &Project) -> Vec<Problem> {
    let mut out = Vec::new();
    // Whoever lists nearly all of them will miss the next one.
    let of_reports = p.reports.iter().flat_map(|(n, r)| r.filters.iter().map(move |f| (format!("berichte/{n}.yaml"), f)));
    let of_tiles = p.overviews.iter().flat_map(|(n, o)| o.tiles.iter().flat_map(|t| &t.filters).map(move |f| (format!("uebersichten/{n}.yaml"), f)));
    for (file, (of, line, limit)) in of_reports.chain(of_tiles) {
        if let Limit::Values(all) = limit && all.len() > MANY_VALUES {
            let message = format!("der Filter zählt {} Werte von '{of}' auf. Sind das alle außer wenigen, dann nenne nur diese: {{ausser: [...]}}. Sonst fehlen neue Werte", all.len());
            out.push(Problem { file, line: *line, message });
        }
    }
    for (name, o) in &p.overviews {
        let file = format!("uebersichten/{name}.yaml");
        let reports: Vec<_> = o.tiles.iter().filter_map(|t| Some((t, p.reports.get(&t.report.0)?))).collect();
        if !o.any_day && !reports.is_empty() && reports.iter().all(|(_, r)| r.any_day) {
            let message = "jeder Bericht lässt den Tag wählen, die Übersicht nicht. Mit 'stichtag: waehlbar' auch hier wählt ihn der Leser \
                           für alle Kacheln zugleich".into();
            out.push(Problem { file: file.clone(), line: o.line, message });
        }
        for (t, r) in reports {
            let figures = r.measures.len() + r.computed.len();
            if t.show == Show::Usual && r.chart.is_none() && r.column.is_some() && figures > 2 {
                let of = &t.report.0;
                out.push(Problem { file: file.clone(), line: t.report.1, message: format!(
                    "'{of}' hat {figures} Kennzahlen in jeder Spalte und kein Diagramm. Die Tabelle wird viel breiter als die Seite. Gib \
                     berichte/{of}.yaml ein Diagramm mit einer davon, etwa: diagramm: {{art: linien, kennzahlen: [{}]}}",
                    r.computed.last().map_or(&r.measures[0].0, |c| &c.name)) });
            }
        }
    }
    out
}

/// Two `Stammdaten` of a view with a column of the same name.
fn same_names(p: &Project) -> Vec<Problem> {
    let mut out = BTreeMap::new();
    for view in p.views.keys() {
        let mut from: BTreeMap<String, String> = BTreeMap::new();
        for m in p.master_data(&p.stored_columns(view)) {
            m.attributes.iter().for_each(|a| drop(from.insert(a.clone(), m.of.clone())));
        }
        for name in p.view_columns(view).traits {
            let Some(t) = p.traits.get(&name).filter(|t| t.attribute.is_none()) else { continue };
            let Some((master, line)) = &t.master else { continue };
            for (a, _) in p.tables.get(master).into_iter().flat_map(|t| &t.attributes) {
                // The text stands next to the value anyway.
                let shown = t.text.as_ref().is_some_and(|t| t.0 == *a);
                let named = p.traits.values().filter_map(|t| t.attribute.as_ref()).any(|o| o.of.0 == name && o.field.0 == *a);
                let Some(other) = from.get(a).filter(|o| **o != name && !shown && !named) else { continue };
                out.entry((name.clone(), a.clone())).or_insert_with(|| Problem {
                    file: format!("merkmale/{name}.yaml"),
                    line: *line,
                    message: format!(
                        "'{a}' kommt in der Sicht '{view}' aus den Stammdaten von '{other}'. Für das von '{name}' braucht es ein eigenes Merkmal, etwa '{name}_{a}' mit 'attribut: {{von: {name}, feld: {a}}}'"),
                });
            }
        }
    }
    out.into_values().collect()
}

/// Everything that is wrong, in the order of files and lines.
pub fn check(p: &Project, mut problems: Vec<Problem>) -> Vec<Problem> {
    let mut c = Checker { p, problems: &mut problems };
    p.tables.iter().for_each(|(n, t)| c.table(n, t));
    c.others();
    if let Some((_, line)) = p.schedule.as_ref().and_then(|s| s.quick)
        && !p.tables.values().any(|t| t.origin.as_ref().is_some_and(|o| o.is_quick()))
    {
        c.problem("zeitplan.yaml", line, "'alle_sekunden' lädt nur Tabellen aus Datenbanken mit 'neu_ab' oder 'aenderungen_von' und aus Strömen mit 'thema' (nicht aus REST-Schnittstellen), und davon gibt es keine. Nimm 'alle_minuten'");
    }
    problems.extend(crate::area::check(p));
    problems.extend(crate::start::check(p));
    problems.extend(crate::testdata::check(p));
    problems.sort();
    problems.dedup();
    problems
}

struct Checker<'a> {
    p: &'a Project,
    problems: &'a mut Vec<Problem>,
}

impl Checker<'_> {
    fn problem(&mut self, file: impl Into<String>, line: usize, message: impl Into<String>) {
        self.problems.push(Problem { file: file.into(), line, message: message.into() });
    }

    fn table(&mut self, name: &str, t: &Table) {
        let file = format!("tabellen/{name}.yaml");
        if t.kind == Kind::Raw {
            return;
        }
        let mut seen = BTreeSet::new();
        let traits = t.key.iter().chain(&t.attributes);
        for (n, line) in traits.clone() {
            if !self.p.traits.contains_key(n) {
                let hint = hint(n, self.p.traits.keys().map(String::as_str));
                self.problem(&file, *line, format!("das Merkmal '{n}' gibt es nicht{hint} Es gehört in merkmale/{n}.yaml"));
            }
        }
        for (n, line) in traits.map(|(n, l)| (n, *l)).chain(t.fields.iter().map(|f| (&f.name, f.line))) {
            if !seen.insert(n) {
                self.problem(&file, line, format!("'{n}' kommt in der Tabelle mehrfach vor"));
            }
        }
        for f in &t.fields {
            if self.p.traits.contains_key(&f.name) {
                self.problem(&file, f.line, format!("'{}' ist schon ein Merkmal und kann keine Kennzahl sein", f.name));
            }
        }
        for (day, line) in t.valid.iter().flat_map(|v| [&v.from, &v.to]) {
            let own: Vec<_> = t.key.iter().chain(&t.attributes).map(|(n, _)| n.clone()).collect();
            self.known(&file, "das Merkmal", &(day.clone(), *line), &own);
            if self.p.traits.get(day).is_some_and(|t| t.ty != Type::DATE) {
                self.problem(&file, *line, format!("'gilt' braucht Merkmale vom Typ datum, '{day}' ist es nicht"));
            }
        }
        self.sql(name, t);
    }

    fn sql_problem(&mut self, file: &str, e: &SqlError) {
        self.problem(file, e.line, format!("SQL: {e}"));
    }

    fn sql(&mut self, name: &str, t: &Table) {
        let (file, sql) = &t.sql;
        let db = self.p.empty_database();
        let found = match describe(sql, &db) {
            Ok(d) => d,
            Err(e) => return self.sql_problem(file, &e),
        };
        // A table stays as it is until its data change, and the result of a run must not depend on when it was.
        if crate::database::reads_clock(sql, &db) {
            self.problem(file, 1, format!("die Umrechnung fragt nach der aktuellen Zeit, aber die Tabelle '{name}' wird nur neu berechnet, wenn sich Daten ändern. \
                Lass die Zeit hier weg und grenze im Bericht ein, mit 'filter' und 'zeitraum' oder einem 'stichtag'"));
        }
        let raw: Vec<_> = found.tables.iter().filter(|t| self.p.tables.get(*t).is_some_and(|t| t.kind == Kind::Raw)).collect();
        if raw.len() > 1 {
            let names: Vec<_> = raw.iter().map(|r| r.as_str()).collect();
            self.problem(file, 1, format!(
                "die Umrechnung liest mehrere Rohdaten ({}). Erlaubt ist eine, weil sie je Lieferung läuft. \
                 Lade jede in eine eigene Tabelle und verbinde diese", names.join(", ")));
        }
        if let (Kind::State, [r]) = (t.kind, &raw[..]) && t.order.is_none() && self.p.tables[r.as_str()].origin.as_ref().is_some_and(|o| o.is_stream()) {
            let replaces = !t.attributes.is_empty() || t.deleted.is_some() || t.fields.iter().any(|f| f.update == Update::Overwrite);
            if replaces {
                self.problem(format!("tabellen/{name}.yaml"), t.line, format!(
                    "'{r}' ist ein Strom, in dem zu einem Schlüssel mehrere Nachrichten auf einmal kommen können. 'reihenfolge' muss sagen, welche zuletzt \
                     gilt, etwa ein Feld mit 'aus_nachricht: nummer'"));
            }
        }
        let guides = guides(t);
        let wanted: Vec<_> = columns(t).into_iter().chain(guides.iter().cloned()).collect();
        let mut fits = true;
        for c in &found.columns {
            if !wanted.contains(c) {
                fits = false;
                let hint = hint(c, wanted.iter().map(String::as_str));
                self.problem(file, 1, format!("die Umrechnung liefert '{c}', das die Tabelle '{name}' nicht hat{hint}"));
            }
        }
        for c in &wanted {
            if !found.columns.contains(c) {
                fits = false;
                self.problem(file, 1, format!("die Umrechnung liefert '{c}' nicht, das die Tabelle '{name}' braucht"));
            }
        }
        for r in &t.rules {
            if db.table(name).is_some() && let Err(e) = describe(&broken_sql(name, r), &db) {
                self.problem(format!("tabellen/{name}.yaml"), r.line, format!("die Regel '{}' geht nicht: SQL: {}", r.name, e.message));
            }
        }
        // Without its own table, a trait is missing, which was reported.
        if !fits {
            return;
        }
        let fields = output(sql, &db).unwrap_or_default();
        let is = |c: &(String, usize)| fields.iter().find(|f| f.name == c.0).cloned();
        let yaml = format!("tabellen/{name}.yaml");
        if let Some((c, f)) = t.order.as_ref().and_then(|c| Some((c, is(c)?)))
            && (f.ty != DataType::Int64 || matches!(f.meaning, Meaning::Decimal(_)))
        {
            self.problem(&yaml, c.1, format!("'reihenfolge' braucht eine Spalte vom Typ ganzzahl, datum oder zeitpunkt, '{}' ist {}", c.0, Type::of(&f).name()));
        }
        // Which messages come together depends only on when somebody looked, so any other order holds only by chance.
        if let (Some((c, line)), [r]) = (&t.order, &raw[..]) && let Some(from) = self.p.tables.get(*r).filter(|r| r.origin.as_ref().is_some_and(|o| o.is_stream())) {
            let numbered = |f: &str| from.fields.iter().any(|x| x.name == f && x.message == Some(crate::stream::About::Number));
            let places = crate::database::origins(sql, &db).and_then(|o| o.columns.into_iter().find(|x| x.0 == *c)).map(|x| x.1).unwrap_or_default();
            if places.is_empty() || !places.iter().all(|(t, f)| t == *r && numbered(f)) {
                self.problem(&yaml, *line, format!("'{r}' ist ein Strom. In 'reihenfolge' geht dort nur ein Feld mit 'aus_nachricht: nummer', sonst hinge es vom \
                    Zeitpunkt des Ladens ab, was zuletzt gilt"));
            }
        }
        if let Some((c, f)) = t.deleted.as_ref().and_then(|c| Some((c, is(c)?))) && f.ty != DataType::Bool {
            self.problem(&yaml, c.1, format!("'geloescht' braucht eine Spalte, die wahr oder falsch ist, etwa aenderung = 'D' AS {0}. '{0}' ist {1}", c.0, Type::of(&f).name()));
        }
        if db.table(name).is_some() {
            let db = crate::build::with_guides(name, &fields, &guides, &db);
            if let Err(e) = check_insert(name, &found.columns, sql, &db) {
                self.sql_problem(file, &e);
            }
        }
    }

    /// How to get an unknown `Merkmal` that follows from another one.
    fn time_hint(&self, name: &str) -> Option<String> {
        let (part, of) = self.p.follows_from(name)?;
        Some(format!(". Es folgt aus '{of}': leg merkmale/{part}.yaml an mit 'merkmal: {part}' und 'zeit: {{aus: {of}, teil: {part}}}'."))
    }

    fn known(&mut self, file: &str, what: &str, (name, line): &(String, usize), all: &[String]) {
        if !all.contains(name) {
            let hint = self.time_hint(name).unwrap_or_else(|| hint(name, all.iter().map(String::as_str)));
            self.problem(file, *line, format!("{what} '{name}' gibt es dort nicht{hint} Vorhanden sind: {}", all.join(", ")));
        }
    }

    fn view(&mut self, file: &str, (name, line): &(String, usize)) -> Option<Columns> {
        if !self.p.views.contains_key(name) {
            let hint = hint(name, self.p.views.keys().map(String::as_str));
            self.problem(file, *line, format!("die Sicht '{name}' gibt es nicht{hint}"));
            return None;
        }
        Some(self.p.view_columns(name))
    }

    fn derived(&mut self, name: &str, t: &Trait) {
        let Some(d) = &t.derived else { return };
        let (p, file, (of, line)) = (self.p, format!("merkmale/{name}.yaml"), &d.of);
        let Some(from) = p.traits.get(of) else {
            let hint = hint(of, p.traits.keys().map(String::as_str));
            return self.problem(&file, *line, format!("das Merkmal '{of}' gibt es nicht{hint}"));
        };
        let month = from.derived.as_ref().map_or(from.allowed == Some(Domain::Months), |f| f.part == Part::Month);
        if matches!(d.part, Part::Day | Part::Hour) && from.ty.meaning != Meaning::Timestamp {
            self.problem(&file, *line, format!("Tag und Stunde folgen nur aus einem Zeitpunkt, und das ist '{of}' nicht"));
        } else if d.part == Part::Weekday && !p.is_day(of) {
            self.problem(&file, *line, format!("ein Wochentag folgt nur aus einem Datum oder Zeitpunkt, und das ist '{of}' nicht"));
        } else if d.part == Part::Month && !p.is_day(of) {
            self.problem(&file, *line, format!("ein Monat folgt nur aus einem Datum oder Zeitpunkt, und das ist '{of}' nicht"));
        } else if !p.is_day(of) && !month {
            self.problem(&file, *line, format!("'{of}' muss ein Datum, ein Zeitpunkt oder ein Monat sein, also 'erlaubt: monate' haben"));
        }
    }

    /// Two `Merkmale` of a planning that follow from the same one could contradict each other.
    fn independent(&mut self, file: &str, plan: &Planning) {
        let above = |n: &String| self.p.traits.get(n).and_then(|t| t.derived.as_ref()).map(|d| d.of.0.clone());
        let root = |n: &String| std::iter::successors(Some(n.clone()), |n| above(n)).take(4).last().unwrap_or_default();
        let roots: Vec<_> = plan.traits.iter().map(|(t, _)| root(t)).collect();
        for (i, (t, line)) in plan.traits.iter().enumerate() {
            // Every hour comes on every day, and every weekday in every month.
            let part = |n: &String| self.p.traits.get(n).and_then(|t| t.derived.as_ref()).map(|d| d.part);
            let free = |a: &String, b: &String| match (part(a), part(b)) {
                (Some(Part::Hour), Some(b)) | (Some(b), Some(Part::Hour)) => b != Part::Hour,
                (Some(Part::Weekday), Some(b)) | (Some(b), Some(Part::Weekday)) => b != Part::Weekday && b != Part::Day,
                _ => false,
            };
            if let Some(j) = (0..i).find(|j| roots[*j] == roots[i] && !free(&plan.traits[*j].0, t)) {
                let other = plan.traits[j].0.clone();
                self.problem(file, *line, format!("'{t}' und '{other}' hängen über 'zeit' zusammen und können sich in einer Planung widersprechen. Nimm nur das genauere, Berichte kennen das andere trotzdem"));
            }
        }
    }

    fn view_query(&mut self, file: &str, q: &ViewQuery) {
        let mut wanted: Vec<(&str, usize, Type)> = Vec::new();
        for (t, line) in &q.traits {
            match self.p.traits.get(t) {
                Some(known) => wanted.push((t, *line, known.ty)),
                None => {
                    let hint = hint(t, self.p.traits.keys().map(String::as_str));
                    self.problem(file, *line, format!("das Merkmal '{t}' gibt es nicht{hint} Es gehört in merkmale/{t}.yaml"));
                }
            }
        }
        for m in &q.measures {
            if !m.ty.is_number() {
                self.problem(file, m.line, format!("die Kennzahl '{}' muss eine Zahl sein, nicht {}", m.name, m.ty.name()));
            }
            if self.p.traits.contains_key(&m.name) {
                self.problem(file, m.line, format!("'{}' ist schon ein Merkmal und kann keine Kennzahl sein", m.name));
            }
            wanted.push((&m.name, m.line, m.ty));
        }
        let (own, db) = (&q.sql.0, self.p.empty_database());
        let sql = match view_query(q, 0) {
            Ok(sql) => sql,
            Err((line, name)) => return self.problem(own, line, format!("':{name}' gibt es hier nicht, nur ':{DAY}'")),
        };
        for t in describe(&sql, &db).map_or(Vec::new(), |d| d.tables) {
            if self.p.tables.get(&t).is_some_and(|t| t.kind == Kind::Raw) {
                self.problem(own, 1, format!("die Sicht liest die Rohdaten '{t}'. Sie gehören vorher in eine Tabelle mit Umrechnung"));
            }
        }
        let found = match crate::database::output(&sql, &db) {
            Ok(found) => found,
            Err((line, m)) => return self.problem(own, line, format!("SQL: {m}")),
        };
        if crate::database::reads_clock(&sql, &db) {
            self.problem(own, 1, format!("die Sicht fragt nach der aktuellen Zeit. Nimm ':{DAY}', das ist heute oder der Tag, den der Leser wählt"));
        }
        for (name, _, ty) in &wanted {
            match found.iter().find(|f| f.name == *name) {
                None => self.problem(own, 1, format!("die Abfrage liefert '{name}' nicht, das die Sicht nennt")),
                Some(f) => {
                    let is = Type { ty: f.ty, meaning: f.meaning };
                    if is != *ty {
                        self.problem(own, 1, format!("'{name}' muss vom Typ {} sein, nicht {}. CAST(... AS ...) hilft", ty.name(), is.name()));
                    }
                }
            }
        }
        for f in found.iter().filter(|f| !wanted.iter().any(|w| w.0 == f.name)) {
            let hint = hint(&f.name, wanted.iter().map(|w| w.0));
            self.problem(own, 1, format!("die Abfrage liefert '{}', das in der Sicht weder in 'merkmale' noch in 'kennzahlen' steht{hint}", f.name));
        }
    }

    /// Whether a view has what `zusammenfassen` and `einheit` of a `Kennzahl` name.
    fn folded(&mut self, file: &str, view: &str, f: &crate::model::Field, known: &[String]) {
        if let Some(Total { fold: Fold::Distinct, over: Some((_, at)) }) = &f.total && f.ty != Type::INTEGER {
            self.problem(file, *at, format!("'{}' zählt Werte und braucht 'typ: ganzzahl'", f.name));
        }
        for (of, at) in f.total.iter().filter_map(|t| t.over.as_ref()).chain(&f.unit_of).filter(|t| !known.contains(&t.0)) {
            let hint = hint(of, known.iter().map(String::as_str));
            self.problem(file, *at, format!("die Sicht '{view}' kennt das Merkmal '{of}' nicht, das '{}' braucht{hint}", f.name));
        }
    }

    /// What does not go together with several days in the columns.
    fn course(&mut self, file: &str, r: &Report, c: &Course) {
        if self.p.traits.contains_key(Course::DAY) || self.p.hierarchies.contains_key(Course::DAY) {
            self.problem(file, c.line, format!("die Spalten eines Verlaufs heißen '{0}', deshalb kann kein Merkmal '{0}' heißen", Course::DAY));
        }
        if let Some((_, line, _)) = r.plans.first() {
            self.problem(file, *line, "'plan' und 'verlauf' gehen nicht zusammen, denn ein Plan hängt nicht vom Stichtag ab");
        }
        if let Some(c) = r.computed.iter().find(|c| matches!(c.how, How::Running(_))) {
            self.problem(file, c.line, format!("'{}' würde dasselbe an mehreren Stichtagen zusammenzählen. 'kumuliert' und 'verlauf' gehen nicht zusammen", c.name));
        }
    }

    fn master(&mut self, name: &str, t: &Trait) {
        let file = format!("merkmale/{name}.yaml");
        if let Some((of, line)) = &t.names {
            match self.p.traits.get(of) {
                None => {
                    let hint = hint(of, self.p.traits.keys().map(String::as_str));
                    self.problem(&file, *line, format!("das Merkmal '{of}' gibt es nicht{hint}"));
                }
                Some(o) if o.ty != Type::INTEGER || o.text.is_none() || t.ty != Type::TEXT => self.problem(&file, *line, format!(
                    "'nennt' gehört zu einem Merkmal mit 'typ: text' und nennt eines mit 'typ: ganzzahl', 'stammdaten' und 'text'. Das passt für '{name}' und '{of}' nicht")),
                Some(_) => {}
            }
        }
        if let Some(a) = &t.attribute {
            return self.attribute(&file, a);
        }
        let Some((master, line)) = &t.master else { return };
        let Some(table) = self.p.tables.get(master) else {
            let hint = hint(master, self.p.tables.keys().map(String::as_str));
            return self.problem(&file, *line, format!("die Tabelle '{master}' gibt es nicht{hint}"));
        };
        let is_day = |n: &str| self.p.traits.get(n).is_none_or(|t| t.ty == Type::DATE);
        let keys: Vec<_> = table.key.iter().map(|(k, _)| k.as_str()).collect();
        let fits = match keys[..] {
            [k] => k == name,
            [k, since] => k == name && is_day(since),
            _ => false,
        };
        if table.kind != Kind::State || !fits {
            self.problem(&file, *line, format!(
                "Stammdaten müssen ein Bestand mit dem Schlüssel [{name}] sein, oder [{name}, gueltig_ab] mit einem Datum, ab dem sie gelten"));
        }
        if let Some((text, line)) = &t.text && !table.attributes.iter().any(|(a, _)| a == text) {
            let hint = hint(text, table.attributes.iter().map(|(a, _)| a.as_str()));
            self.problem(&file, *line, format!("'{text}' steht nicht in 'felder' der Tabelle '{master}'{hint}"));
        }
    }

    /// `attribut: {von: lieferant, feld: land}`.
    fn attribute(&mut self, file: &str, a: &Attribute) {
        let p = self.p;
        let Some(of) = p.traits.get(&a.of.0) else {
            let hint = hint(&a.of.0, p.traits.keys().map(String::as_str));
            return self.problem(file, a.of.1, format!("das Merkmal '{}' gibt es nicht{hint}", a.of.0));
        };
        let Some(table) = of.master.as_ref().map(|m| p.tables.get(&m.0)) else {
            return self.problem(file, a.of.1, format!("'{}' hat keine Stammdaten, also auch keine Attribute", a.of.0));
        };
        // Another message says that the table is missing.
        let Some(table) = table else { return };
        if !table.attributes.iter().any(|(n, _)| *n == a.field.0) {
            let hint = hint(&a.field.0, table.attributes.iter().map(|(n, _)| n.as_str()));
            self.problem(file, a.field.1, format!("'{}' steht nicht in 'felder' der Stammdaten von '{}'{hint}", a.field.0, a.of.0));
        } else if p.traits.get(p.refers(&a.field.0)).is_none_or(|t| t.attribute.is_some()) {
            self.problem(file, a.field.1, format!("was '{}' bedeutet, dreht sich im Kreis oder ist unbekannt", a.field.0));
        }
    }

    fn structure(&mut self, name: &str, s: &Structure) {
        let (p, file) = (self.p, format!("strukturen/{name}.yaml"));
        let traits: Vec<_> = p.traits.keys().cloned().collect();
        if p.traits.contains_key(name) || p.hierarchies.contains_key(name) {
            self.problem(&file, s.line, format!("'{name}' heißt schon ein Merkmal oder eine Hierarchie"));
        }
        s.detail.iter().for_each(|d| self.known(&file, "das Merkmal", d, &traits));
        let mut above: Vec<String> = Vec::new();
        for l in &s.lines {
            if s.lines.iter().any(|o| o.label == l.label && o.at < l.at) || l.label == hierarchy::REST {
                self.problem(&file, l.at, format!("eine Zeile '{}' gibt es schon. Gib ihr eine andere 'bezeichnung'", l.label));
            }
            if let Selected::Computed(e) = &l.what {
                for n in e.names() {
                    self.known(&file, "weiter oben die Zeile", &(n.to_string(), l.at), &above);
                }
                if e.names().is_empty() {
                    self.problem(&file, l.at, format!("die Formel von '{}' nennt keine Zeile", l.name));
                }
            }
            above.push(l.name.clone());
        }
        if s.lines.len() > crate::structure::MAX_LINES {
            self.problem(&file, s.line, format!("eine Struktur kann höchstens {} Zeilen haben", crate::structure::MAX_LINES));
        }
        for (t, line, limit) in s.limits() {
            self.known(&file, "das Merkmal", &(t.clone(), *line), &traits);
            if p.traits.contains_key(t) && let Err((at, m)) = limit_sql(p, t, limit, today()) {
                self.problem(&file, at.max(*line), m);
            }
        }
    }

    fn hierarchy(&mut self, name: &str, h: &Hierarchy) {
        let (p, file) = (self.p, format!("hierarchien/{name}.yaml"));
        if p.traits.contains_key(name) || p.tables.values().flat_map(|t| &t.fields).any(|f| f.name == *name) {
            self.problem(&file, h.line, format!("'{name}' heißt schon ein Merkmal oder eine Spalte"));
        }
        let Some(t) = p.traits.get(&h.of.0) else {
            let hint = hint(&h.of.0, p.traits.keys().map(String::as_str));
            return self.problem(&file, h.of.1, format!("das Merkmal '{}' gibt es nicht{hint}", h.of.0));
        };
        match &h.source {
            Source::Items(items) => {
                if items.is_empty() {
                    self.problem(&file, h.line, "'baum' ist leer");
                }
                hierarchy::problems(items, t.ty).into_iter().for_each(|(line, m)| self.problem(&file, line, m));
            }
            Source::Table((table, line)) => {
                let Some(t) = p.tables.get(table) else {
                    let hint = hint(table, p.tables.keys().map(String::as_str));
                    return self.problem(&file, *line, format!("die Tabelle '{table}' gibt es nicht{hint}"));
                };
                let has = |n: &str| t.attributes.iter().any(|(a, _)| a == n);
                let text = |n: &str| p.traits.get(n).is_none_or(|t| t.ty == Type::TEXT);
                let is_day = |n: &str| p.traits.get(n).is_none_or(|t| t.ty == Type::DATE);
                let key = match &t.key[..] {
                    [(k, _)] => k == hierarchy::NODE,
                    [(k, _), (since, _)] => k == hierarchy::NODE && is_day(since),
                    _ => false,
                };
                let named = !has(hierarchy::LABEL) || text(hierarchy::LABEL);
                if t.kind != Kind::State || !key || !has(hierarchy::PARENT) || !named || ![hierarchy::NODE, hierarchy::PARENT].into_iter().all(text) {
                    self.problem(&file, *line, "die Tabelle einer Hierarchie muss ein Bestand mit schluessel: [knoten] und felder: [eltern] oder \
                                                [eltern, bezeichnung] sein, alle vom Typ text. Ändert sie sich mit der Zeit, ist der Schlüssel [knoten, gueltig_ab] mit einem datum");
                }
            }
        }
    }

    fn rates(&mut self, name: &str, r: &Rates) {
        let (p, file) = (self.p, format!("kurse/{name}.yaml"));
        self.known(&file, "das Merkmal", &r.of, &p.traits.keys().cloned().collect::<Vec<_>>());
        let Some(t) = p.tables.get(&r.table.0) else {
            let hint = hint(&r.table.0, p.tables.keys().map(String::as_str));
            return self.problem(&file, r.table.1, format!("die Tabelle '{}' gibt es nicht{hint}", r.table.0));
        };
        if t.kind != Kind::State {
            return self.problem(&file, r.table.1, "die Tabelle mit Kursen muss ein Bestand sein, damit jeder Kurs nur einmal da ist");
        }
        let keys: Vec<String> = t.key.iter().map(|k| k.0.clone()).collect();
        let ty = |n: &str| p.traits.get(n).map(|t| t.ty);
        for column in [Some(&r.from), Some(&r.to), r.since.as_ref()].into_iter().flatten() {
            self.known(&file, "im Schlüssel der Tabelle das Merkmal", column, &keys);
        }
        for column in [&r.from, &r.to] {
            if keys.contains(&column.0) && ty(&column.0) != ty(&r.of.0) {
                self.problem(&file, column.1, format!("'{}' braucht denselben Typ wie '{}'", column.0, r.of.0));
            }
        }
        if r.from.0 == r.to.0 || r.since.as_ref().is_some_and(|s| s.0 == r.from.0 || s.0 == r.to.0) {
            self.problem(&file, r.line, "'von', 'nach' und 'ab' müssen verschiedene Spalten sein");
        }
        for (of, line, limit) in &r.only {
            self.known(&file, "im Schlüssel der Tabelle das Merkmal", &(of.clone(), *line), &keys);
            if [Some(&r.from), Some(&r.to), r.since.as_ref()].into_iter().flatten().any(|c| c.0 == *of) || !matches!(limit, Limit::Values(v) if v.len() == 1) {
                self.problem(&file, *line, format!("'filter' nennt für '{of}' genau einen Wert, und 'von', 'nach' und 'ab' stehen dort nicht. Sonst gäbe es mehrere Kurse zugleich"));
            }
            if p.traits.contains_key(of) && let Err((at, m)) = limit_sql(p, of, limit, today()) {
                self.problem(&file, at.max(*line), m);
            }
        }
        let numbers: Vec<String> = t.fields.iter().filter(|f| crate::convert::decimals(f.ty).is_some()).map(|f| f.name.clone()).collect();
        self.known(&file, "eine Dezimalzahl oder ganze Zahl", &r.factor, &numbers);
    }

    /// Whether a filter fits its `Merkmal` or hierarchy, which exists.
    fn limit(&mut self, file: &str, t: &str, line: usize, limit: &Limit) {
        let p = self.p;
        if let Some(h) = p.hierarchies.get(t) {
            match (limit, &h.source) {
                (Limit::Range(..) | Limit::Period(_), _) => self.problem(file, line, format!("'{t}' ist eine Hierarchie. Nenne Knoten, 'von', 'bis' und 'zeitraum' gibt es dort nicht")),
                (Limit::Values(names) | Limit::Except(names), Source::Items(items)) => {
                    for (n, line) in names.iter().filter(|(n, _)| !hierarchy::has_node(items, n)) {
                        self.problem(file, *line, format!("die Hierarchie '{t}' hat keinen Knoten '{n}'"));
                    }
                }
                _ => {}
            }
        }
        if p.traits.contains_key(t) && let Err((at, m)) = limit_sql(p, t, limit, today()) {
            self.problem(file, at.max(line), m);
        }
    }

    /// Whether a report can find a rate for each row, also for planned ones.
    fn lights(&mut self, file: &str, r: &Report) {
        for (name, l) in &r.lights {
            if !r.measures.iter().any(|m| m.0 == *name) && !r.computed.iter().any(|c| c.name == *name) {
                let all = r.measures.iter().map(|m| m.0.as_str()).chain(r.computed.iter().map(|c| c.name.as_str()));
                self.problem(file, l.line, format!("'{name}' steht weder in 'kennzahlen' noch in 'berechnet' und kann keine Ampel haben{}", hint(name, all)));
            } else if r.convert.is_none() && r.has_unit(self.p, name) {
                self.problem(file, l.line, format!("die Zeilen von '{name}' haben verschiedene Einheiten, also passt keine Grenze für alle. Rechne sie mit 'umrechnung' in eine um, oder nimm einen Anteil mit eigener 'einheit'"));
            } else if r.rows.iter().chain(&r.column).any(|(t, _)| self.p.structures.contains_key(t)) && r.computed.iter().all(|c| c.name != *name || !matches!(c.how, How::Formula(_) | How::Share { .. })) {
                self.problem(file, l.line, format!("mit einer Struktur im Bericht gilt für jede Zeile etwas anderes. Die Ampel gehört dort zur Zeile, als 'ampel' in der Datei der Struktur, nicht zu '{name}'"));
            }
        }
    }

    fn convert(&mut self, file: &str, r: &Report, columns: &Columns) {
        let (p, Some(c)) = (self.p, &r.convert) else { return };
        let Some(rates) = p.rates.get(&c.rates.0) else {
            let hint = hint(&c.rates.0, p.rates.keys().map(String::as_str));
            return self.problem(file, c.rates.1, format!("die Kurse '{}' gibt es nicht{hint}", c.rates.0));
        };
        let ty = |n: &str| p.traits.get(n).map(|t| t.ty);
        for (to, line) in &c.to {
            if ty(&rates.of.0).is_some_and(|ty| crate::access::value(to, ty).is_none()) {
                self.problem(file, *line, format!("'{to}' ist kein Wert für '{}'", rates.of.0));
            }
        }
        let planned = match &c.plan {
            None => rates,
            Some((name, line)) => {
                let Some(found) = p.rates.get(name) else {
                    let hint = hint(name, p.rates.keys().map(String::as_str));
                    return self.problem(file, *line, format!("die Kurse '{name}' gibt es nicht{hint}"));
                };
                if found.of.0 != rates.of.0 {
                    self.problem(file, *line, format!("'{name}' rechnet '{}' um, '{}' aber '{}'", found.of.0, c.rates.0, rates.of.0));
                }
                if r.plans.is_empty() {
                    self.problem(file, *line, "'plankurse' braucht 'plan'");
                }
                found
            }
        };
        if let (Some((_, line)), None, None) = (&c.at, &rates.since, &planned.since) {
            self.problem(file, *line, "'zum' geht nur mit Kursen, die ein 'ab' haben");
        }
        for (name, rates) in [Some((&c.rates, rates)), c.plan.as_ref().map(|n| (n, planned))].into_iter().flatten() {
            match (&rates.since, &c.at) {
                (Some((since, _)), None) if ty(since) != Some(Type::DATE) => {
                    self.problem(file, name.1, format!("die Kurse gelten ab '{since}'. Nenne mit 'zum' das Merkmal der Sicht, dessen Wert zählt"));
                }
                (Some((since, _)), Some((at, line))) if ty(since) != ty(at) => {
                    self.problem(file, *line, format!("'{at}' braucht denselben Typ wie '{since}', ab dem die Kurse gelten"));
                }
                _ => {}
            }
        }
        for n in c.needs(p) {
            self.known(file, "für die Umrechnung das Merkmal", &(n.to_string(), c.rates.1), &columns.traits);
        }
        let plan = c.planned();
        let needs = plan.needs(p);
        for (plan, line, _) in &r.plans {
            let Some(found) = p.plannings.get(plan) else { continue };
            let has = p.plan_traits(found);
            if p.figure(&r.view.0, &found.measure.0).is_some_and(|f| f.unit.as_ref() == Some(&rates.of.0)) && let Some(n) = needs.iter().find(|n| !has.iter().any(|h| h == *n)) {
                self.problem(file, *line, format!("die Planung '{plan}' kennt '{n}' nicht, das die Umrechnung braucht"));
            }
        }
        let mut converted = columns.measures.iter().filter(|m| p.figure(&r.view.0, m).is_some_and(|f| f.unit.as_ref() == Some(&rates.of.0))).peekable();
        if converted.peek().is_none() {
            self.problem(file, c.rates.1, format!("keine Kennzahl der Sicht hat ihre Einheit in '{}'. Das steht in der Tabelle: einheit: {{merkmal: {0}}}", rates.of.0));
        }
        for m in converted.filter(|m| p.measure(&r.view.0, m).is_some_and(|f| crate::convert::decimals(f.ty).is_none())) {
            self.problem(file, c.rates.1, format!("'{m}' ist eine Gleitkommazahl und lässt sich nicht umrechnen. Nimm eine Dezimalzahl"));
        }
    }

    /// The table that says for each user which values of a `Merkmal` they may see.
    fn grant(&mut self, file: &str, of: &str, (table, line): &(String, usize)) {
        let p = self.p;
        let columns = match p.tables.get(table) {
            Some(t) if t.kind == Kind::Raw => Vec::new(),
            Some(t) => t.key.iter().chain(&t.attributes).map(|(n, _)| n.clone()).collect(),
            None if p.views.contains_key(table) => p.stored_columns(table).traits,
            None => {
                let hint = hint(table, p.tables.keys().chain(p.views.keys()).map(String::as_str));
                return self.problem(file, *line, format!("eine Tabelle oder Sicht '{table}' gibt es nicht{hint}"));
            }
        };
        let has = |n: &str| columns.iter().any(|c| c == n);
        let text = p.traits.get(Grant::USER).is_none_or(|t| t.ty == Type::TEXT);
        if !has(Grant::USER) || !has(of) || !text {
            self.problem(file, *line, format!("'{table}' braucht die Merkmale '{}' (Typ text) und '{of}' und darf keine Rohdaten enthalten", Grant::USER));
        }
    }

    fn role(&mut self, name: &str, r: &Role) {
        let p = self.p;
        let file = format!("rollen/{name}.yaml");
        if name == EVERYTHING {
            self.problem(&file, r.line, format!("die Rolle '{EVERYTHING}' gibt es immer, und sie darf alles"));
        }
        for (t, grant) in &r.values {
            let values = match grant {
                Grant::These(values) => &values[..],
                Grant::Table(table) => {
                    self.grant(&file, p.base(t), table);
                    &[]
                }
            };
            let line = values.first().map_or(r.line, |v| v.1);
            if let Some(h) = p.hierarchies.get(t) {
                // Which nodes a table has shows only when it is loaded. One that it lacks allows nothing.
                if let Source::Items(items) = &h.source {
                    for (v, line) in values.iter().filter(|(v, _)| !hierarchy::has_node(items, v)) {
                        self.problem(&file, *line, format!("die Hierarchie '{t}' hat keinen Knoten '{v}'"));
                    }
                }
                continue;
            }
            let Some(known) = p.traits.get(t) else {
                let hint = hint(t, p.traits.keys().map(String::as_str));
                self.problem(&file, line, format!("das Merkmal '{t}' gibt es nicht{hint}"));
                continue;
            };
            for (v, line) in values {
                if crate::access::value(v, known.ty).is_none() {
                    self.problem(&file, *line, format!("'{v}' ist kein Wert vom Typ {} für '{t}'", known.ty.name()));
                }
            }
        }
        // Test data are parts of all tables, whatever the rest of the role says.
        let limit = [("bereich", p.area(crate::uses::What::Role.folder(), name).is_some()), ("werte", !r.values.is_empty()), ("verborgen", !r.hidden.is_empty())];
        if let Some((limit, _)) = limit.iter().find(|l| r.test_data && l.1) {
            self.problem(&file, r.line, format!("'testdaten: ja' passt nicht zu '{limit}': Testdaten kommen aus allen Tabellen, mit allen Kennzahlen. \
                Gib das Recht einer eigenen Rolle ohne Einschränkungen"));
        }
        if let Selection::These(names) = &r.uploads {
            let all: Vec<String> = p.tables.iter().filter(|(_, t)| crate::upload::takes(t)).map(|(n, _)| n.clone()).collect();
            names.iter().for_each(|n| self.known(&file, "unter den Rohdaten mit 'datei' die Tabelle", n, &all));
        }
        // Whoever hides something should not be wrong about its name.
        let computed = p.reports.values().flat_map(|r| r.computed.iter().map(|c| c.name.clone()));
        let figures: Vec<String> = p.views.keys().flat_map(|v| p.view_columns(v).measures).chain(computed).collect();
        r.hidden.iter().for_each(|m| self.known(&file, "die Kennzahl", m, &figures));
        let hidden: Vec<&str> = r.hidden.iter().map(|h| h.0.as_str()).collect();
        if let Selection::These(names) = &r.reports {
            for (n, line) in names.iter().filter(|(n, _)| p.reports.get(n).is_some_and(|r| r.without(p, &hidden).is_none())) {
                self.problem(&file, *line, format!("im Bericht '{n}' bleibt keine Kennzahl übrig, weil 'verborgen' alle verbirgt"));
            }
        }
        for s in [&r.plannings, &r.views] {
            let Selection::These(names) = s else { continue };
            for (n, line) in names.iter().filter(|(n, _)| p.hides_plan(r, n)) {
                self.problem(&file, *line, format!("die Planung '{n}' plant, was 'verborgen' verbirgt"));
            }
        }
        let (reports, plannings): (Vec<_>, Vec<_>) = (p.reports.keys().collect(), p.plannings.keys().collect());
        for (what, selection, all) in [("den Bericht", &r.reports, reports), ("die Planung", &r.plannings, plannings.clone()), ("die Planung", &r.views, plannings)] {
            let names: Vec<(&String, usize)> = match selection {
                Selection::All(line) => all.iter().map(|n| (*n, *line)).collect(),
                Selection::Every(line, names) => names.iter().map(|n| (n, *line)).collect(),
                Selection::These(names) => names.iter().map(|(n, l)| (n, *l)).collect(),
            };
            for (n, line) in names {
                if !all.contains(&n) {
                    let hint = hint(n, all.iter().map(|n| n.as_str()));
                    self.problem(&file, line, format!("{what} '{n}' gibt es nicht{hint}"));
                    continue;
                }
                // The rows of a plan in a report are limited too.
                let beside = p.reports.get(n).filter(|_| what == "den Bericht").into_iter().flat_map(|r| &r.plans);
                for (plan, _, _) in beside {
                    let Some(columns) = p.plannings.get(plan).map(|plan| p.plan_traits(plan)) else { continue };
                    for (t, _) in r.values.iter().filter(|(t, _)| !columns.iter().any(|c| c == p.base(t))) {
                        self.problem(&file, line, format!(
                            "'werte' beschränkt '{t}', aber die Planung '{plan}' im Bericht '{n}' kennt dieses Merkmal nicht. Damit wäre offen, was zu sehen ist"));
                    }
                }
                for (t, _) in &r.values {
                    // Without the Merkmal nobody can tell which rows are allowed.
                    let t = &p.base(t).to_string();
                    let limited = match (p.reports.get(n), p.plannings.get(n)) {
                        (Some(report), _) if what == "den Bericht" => p.view_columns(&report.view.0).traits.contains(t),
                        (_, Some(plan)) => p.plan_traits(plan).contains(t),
                        _ => false,
                    };
                    if !limited {
                        self.problem(&file, line, format!(
                            "'werte' beschränkt '{t}', aber {what} '{n}' kennt dieses Merkmal nicht. Damit wäre offen, was zu sehen ist"));
                    }
                }
            }
        }
    }

    fn others(&mut self) {
        let p = self.p;
        for (name, r) in &p.roles {
            self.role(name, r);
        }
        let named_all = [("berichte", p.reports.get(Selection::ALL).map(|r| r.line)), ("planungen", p.plannings.get(Selection::ALL).map(|r| r.line))];
        for (folder, line) in named_all {
            if let Some(line) = line {
                self.problem(format!("{folder}/{0}.yaml", Selection::ALL), line, format!("'{}' bedeutet in Rollen alles und kann kein Name sein", Selection::ALL));
            }
        }
        if let Err(names) = p.order() {
            for n in &names {
                self.problem(&p.tables[n].sql.0, 1, format!("diese Tabellen lesen sich im Kreis: {}", names.join(", ")));
            }
        }
        for own in [STATE, ERRORS, crate::build::stream::POSITIONS, crate::runs::RUNS, crate::steps::STEPS, crate::locks::LOCKS, crate::review::COMMENTS, crate::review::STEPS, crate::saved::VIEWS] {
            if let Some(t) = p.tables.get(own) {
                self.problem(format!("tabellen/{own}.yaml"), t.line, format!("den Namen '{own}' braucht die Plattform selbst"));
            }
        }
        for (name, t) in &p.traits {
            self.master(name, t);
            self.derived(name, t);
        }
        for (name, v) in &p.views {
            let file = format!("sichten/{name}.yaml");
            if p.tables.contains_key(name) {
                self.problem(&file, v.line, format!("'{name}' heißt schon eine Tabelle"));
            }
            let known = p.view_columns(name).traits;
            if let Some(q) = &v.query {
                self.view_query(&file, q);
                q.measures.iter().for_each(|m| self.folded(&file, name, m, &known));
            }
            let mut types = BTreeMap::new();
            for (table, line) in &v.tables {
                let t = table;
                match p.tables.get(t) {
                    None => {
                        let hint = hint(t, p.tables.keys().map(String::as_str));
                        self.problem(&file, *line, format!("die Tabelle '{t}' gibt es nicht{hint}"));
                    }
                    Some(t) if t.kind == Kind::Raw => {
                        self.problem(&file, *line, "Rohdaten gehören nicht in eine Sicht, sondern vorher in eine Tabelle mit Umrechnung");
                    }
                    Some(t) => {
                        for f in &t.fields {
                            if *types.entry(&f.name).or_insert(f.ty) != f.ty {
                                self.problem(&file, *line, format!("die Kennzahl '{}' hat in den Tabellen verschiedene Typen", f.name));
                            }
                            let how = |f: &crate::model::Field| {
                                let total = f.total.as_ref().map(|t| (t.fold, t.over.as_ref().map(|o| o.0.clone())));
                                (total, f.unit_of.as_ref().map(|u| u.0.clone()))
                            };
                            if p.measure(name, &f.name).is_some_and(|first| how(first) != how(f)) {
                                self.problem(&file, *line, format!("die Kennzahl '{}' hat in den Tabellen verschiedene Angaben bei 'zusammenfassen' oder 'einheit'", f.name));
                            }
                            self.folded(&format!("tabellen/{table}.yaml"), name, f, &known);
                        }
                    }
                }
            }
        }
        for (name, r) in &p.rates {
            self.rates(name, r);
        }
        for (name, h) in &p.hierarchies {
            self.hierarchy(name, h);
        }
        for (name, s) in &p.structures {
            self.structure(name, s);
        }
        for (name, r) in &p.reports {
            let file = format!("berichte/{name}.yaml");
            let Some(c) = self.view(&file, &r.view) else { continue };
            // A structure needs all that its lines ask for.
            let base = |(t, line): &(String, usize)| p.structures.get(t).map_or_else(|| vec![p.base(t)], Structure::needs).into_iter().map(|t| (t.to_string(), *line)).collect::<Vec<_>>();
            r.rows.iter().chain(&r.more).flat_map(base).for_each(|t| self.known(&file, "das Merkmal", &t, &c.traits));
            r.column.iter().filter(|_| r.course.is_none()).flat_map(base).for_each(|t| self.known(&file, "das Merkmal", &t, &c.traits));
            if let Some(course) = &r.course {
                self.course(&file, r, course);
            }
            let nodes: Vec<_> = r.rows.iter().filter(|(t, _)| p.arranges(t)).collect();
            if let Some((t, line)) = nodes.get(1) {
                self.problem(&file, *line, format!("'{t}' ist die zweite Hierarchie oder Struktur in 'zeilen'. Erlaubt ist eine"));
            }
            if let Some((h, line)) = nodes.first() && p.hierarchies.contains_key(h) && r.rows.iter().chain(&r.column).any(|(t, _)| t == p.base(h)) {
                self.problem(&file, *line, format!("unter den Knoten von '{h}' steht '{}' schon, es kann nicht noch einmal vorkommen", p.base(h)));
            }
            r.measures.iter().for_each(|m| self.known(&file, "die Kennzahl", m, &c.measures));
            if let Some((c, line)) = &r.column && r.rows.iter().any(|(n, _)| n == c) {
                self.problem(&file, *line, format!("'{c}' kann nicht zugleich in Zeilen und Spalten stehen"));
            }
            // What formulas can name: `menge`, `menge.plan` and what is computed above them.
            let mut names = c.measures.clone();
            for (plan, _, versions) in &r.plans {
                let of = p.plannings.get(plan).map(|f| &f.measure.0);
                names.extend(of.into_iter().flat_map(|of| versions.iter().map(move |(v, _)| format!("{of}.{v}"))));
            }
            for c in &r.computed {
                for n in formula::names(c) {
                    self.known(&file, "die Kennzahl", &(n.to_string(), c.line), &names);
                }
                if names.contains(&c.name) || p.traits.contains_key(&c.name) {
                    self.problem(&file, c.line, format!("'{}' heißt schon eine Kennzahl oder ein Merkmal", c.name));
                }
                if let Err(m) = running(p, r, c) {
                    self.problem(&file, c.line, m);
                }
                names.push(c.name.clone());
            }
            for (n, line) in r.drawn.iter().filter(|d| !r.measures.iter().any(|m| m.0 == d.0) && !r.computed.iter().any(|c| c.name == d.0)) {
                self.problem(&file, *line, format!("'{n}' steht weder in 'kennzahlen' noch in 'berechnet' und kann nicht ins Diagramm"));
            }
            if let (Some(sort), Err(m)) = (&r.sort, crate::report::sortable(p, r)) {
                self.problem(&file, sort.line, m);
            }
            for (i, (t, line)) in r.more.iter().enumerate() {
                if r.rows.iter().chain(&r.column).chain(&r.more[..i]).any(|(n, _)| n == t) {
                    self.problem(&file, *line, format!("'{t}' steht schon im Bericht und gehört nicht noch einmal in 'aufriss'"));
                }
            }
            for (t, line, limit) in &r.filters {
                self.known(&file, "das Merkmal", &(p.base(t).to_string(), *line), &c.traits);
                self.limit(&file, t, *line, limit);
            }
            self.convert(&file, r, &c);
            self.lights(&file, r);
            r.documents.iter().for_each(|t| self.known(&file, "das Merkmal", t, &c.traits));
            for (i, (t, line)) in r.documents.iter().enumerate() {
                if r.documents[..i].iter().any(|(n, _)| n == t) {
                    self.problem(&file, *line, format!("'{t}' steht schon in 'belege'"));
                }
            }
            for (plan, line, versions) in &r.plans {
                let Some(found) = p.plannings.get(plan) else {
                    let hint = hint(plan, p.plannings.keys().map(String::as_str));
                    self.problem(&file, *line, format!("die Planung '{plan}' gibt es nicht{hint}"));
                    continue;
                };
                for (v, line) in versions {
                    if !found.writable().any(|w| w == v) {
                        let hint = hint(v, found.writable());
                        self.problem(&file, *line, format!("die Planung '{plan}' hat keine Version '{v}'{hint}"));
                    }
                }
                if found.view.0 != r.view.0 {
                    self.problem(&file, *line, format!("die Planung '{plan}' baut auf der Sicht '{}' auf, der Bericht auf '{}'", found.view.0, r.view.0));
                } else if !r.measures.iter().any(|m| m.0 == found.measure.0) {
                    self.problem(&file, *line, format!("die Planung '{plan}' plant '{}', das fehlt in 'kennzahlen'", found.measure.0));
                }
                let known = p.plan_traits(found);
                for (t, line) in r.rows.iter().chain(&r.column).chain(&r.more).flat_map(base).chain(r.filters.iter().map(|f| (p.base(&f.0).to_string(), f.1))).filter(|t| !known.contains(&t.0)) {
                    self.problem(&file, line, format!("nach '{t}' lässt sich die Planung '{plan}' nicht aufteilen, sie kennt nur: {}", known.join(", ")));
                }
            }
        }
        for (name, o) in &p.overviews {
            let file = format!("uebersichten/{name}.yaml");
            for t in &o.tiles {
                let Some(r) = p.reports.get(&t.report.0) else {
                    let hint = hint(&t.report.0, p.reports.keys().map(String::as_str));
                    self.problem(&file, t.report.1, format!("den Bericht '{}' gibt es nicht{hint}", t.report.0));
                    continue;
                };
                if t.show == Show::Total && r.rows.iter().any(|(t, _)| p.structures.contains_key(t)) {
                    self.problem(&file, t.report.1, format!("'{}' hat eine Struktur in den Zeilen und deshalb keine Gesamtsumme, die als Zahl stehen könnte", t.report.0));
                }
                if o.any_day && !r.any_day {
                    self.problem(&file, t.report.1, format!("der Bericht '{}' braucht auch 'stichtag: waehlbar', sonst zeigt er einen anderen Tag als die Übersicht", t.report.0));
                }
                // A tile that a filter does not reach would show other numbers than its neighbours.
                for (f, line) in &o.filters {
                    if !r.rows.iter().chain(&r.column).chain(&r.more).any(|(n, _)| n == f || p.base(n) == f) {
                        self.problem(&file, *line, format!("nach '{f}' lässt sich der Bericht '{}' nicht filtern. Es muss dort in 'zeilen', 'spalten' oder 'aufriss' stehen", t.report.0));
                    }
                }
                for (f, line, limit) in &t.filters {
                    // Whoever opens the report from here sees the same filter there and can change it.
                    if r.rows.iter().chain(&r.column).chain(&r.more).any(|(n, _)| n == f) {
                        self.limit(&file, f, *line, limit);
                    } else {
                        self.problem(&file, *line, format!("nach '{f}' lässt sich der Bericht '{}' nicht filtern. Es muss dort in 'zeilen', 'spalten' oder 'aufriss' stehen", t.report.0));
                    }
                }
                if t.show == Show::Total && let Some(m) = r.computed.iter().find_map(|c| running(p, &r.total(), c).err()) {
                    self.problem(&file, t.report.1, m);
                }
            }
        }
        for (name, plan) in &p.plannings {
            let file = format!("planungen/{name}.yaml");
            let journal = Journal::table(name);
            if p.tables.contains_key(&journal) || p.views.contains_key(&journal) {
                self.problem(&file, plan.line, format!("den Namen '{journal}' braucht die Planung für ihre Eingaben"));
            }
            for (t, line) in &plan.traits {
                if [Journal::VERSION, Journal::DIFFERENCE, Journal::USER, Journal::TIME].contains(&t.as_str()) {
                    self.problem(&file, *line, format!("das Merkmal '{t}' heißt wie eine Spalte, die jede Planung schon hat"));
                }
            }
            let Some(c) = self.view(&file, &plan.view) else { continue };
            plan.traits.iter().for_each(|t| self.known(&file, "das Merkmal", t, &c.traits));
            self.independent(&file, plan);
            if let Some((h, line)) = &plan.hierarchy {
                // The last one runs across, unless it is the only one.
                let down = &plan.traits[..plan.traits.len().saturating_sub(1).max(1).min(plan.traits.len())];
                match p.hierarchies.get(h) {
                    None => {
                        let hint = hint(h, p.hierarchies.keys().map(String::as_str));
                        self.problem(&file, *line, format!("die Hierarchie '{h}' gibt es nicht{hint}"));
                    }
                    Some(h) if !down.iter().any(|(t, _)| *t == h.of.0) => {
                        self.problem(&file, *line, format!("die Hierarchie ordnet '{}', das hier nicht in den Zeilen steht", h.of.0));
                    }
                    Some(_) => {}
                }
            }
            if let Some((s, line)) = &plan.structure {
                self.plan_structure(&file, plan, s, *line);
            }
            self.foresight(&file, plan);
            for (t, line, limit) in &plan.filters {
                if plan.traits.len() > 1 && plan.traits.last().is_some_and(|(last, _)| last == t) {
                    self.problem(&file, *line, format!("'{t}' steht in den Spalten. Die begrenzt 'zeigen', etwa zeigen: {{von: 202601, bis: 202712}}"));
                    continue;
                }
                if matches!(limit, Limit::Period(_)) {
                    self.problem(&file, *line, "'zeitraum' gibt es nur in Berichten. Eine Planung soll nicht jeden Tag von selbst etwas anderes erlauben");
                    continue;
                }
                self.known(&file, "in dieser Planung das Merkmal", &(t.clone(), *line), &p.plan_traits(plan));
                if p.traits.contains_key(t) && let Err((at, m)) = limit_sql(p, t, limit, today()) {
                    self.problem(&file, if at == 0 { *line } else { at }, m);
                }
            }
            self.known(&file, "die Kennzahl", &plan.measure, &c.measures);
            if let Some(f) = p.measure(&plan.view.0, &plan.measure.0) {
                if f.total.is_some() {
                    self.problem(&file, plan.measure.1, format!("'{}' lässt sich nicht planen, weil Summen darüber keinen Sinn ergeben, wegen 'zusammenfassen'", plan.measure.0));
                }
                // Each planned value must have one unit, whatever the tables say about `ist`.
                if let Some((unit, _)) = &f.unit_of
                    && !plan.traits.iter().any(|(t, _)| t == unit)
                    && (p.stored_columns(&plan.view.0).traits.contains(unit) || !p.plan_traits(plan).contains(unit))
                {
                    self.problem(&file, plan.measure.1, format!("die Einheit von '{}' steht in '{unit}'. Nimm '{unit}' in 'merkmale' auf, sonst ist offen, in welcher Einheit geplant wird", plan.measure.0));
                }
            }
            if let Some(f) = journal_schema(p, plan).as_ref().and_then(|s| s.iter().find(|f| f.name == Journal::DIFFERENCE))
                && f.ty != jssdb_types::DataType::Int64
            {
                self.problem(&file, plan.measure.1, "geplant werden können nur ganze Zahlen und Dezimalzahlen, weil Summen genau stimmen müssen");
            }
        }
        for (name, f) in &p.functions {
            let (file, (of, line)) = (format!("funktionen/{name}.yaml"), &f.planning);
            let Some(plan) = p.plannings.get(of) else {
                let hint = hint(of, p.plannings.keys().map(String::as_str));
                self.problem(&file, *line, format!("die Planung '{of}' gibt es nicht{hint}"));
                continue;
            };
            if plan.writable().any(|v| v == functions::CURRENT) {
                self.problem(&file, *line, format!("in Funktionen heißt '{0}' die Version, die gerade bearbeitet wird. Die Version '{0}' von '{of}' braucht einen anderen Namen", functions::CURRENT));
            }
            // Without the columns, something is wrong with the planning, which was reported.
            let Some(fields) = functions::fields(p, plan) else { continue };
            for (line, m) in functions::problems(f, plan, &fields, p.empty_database()) {
                self.problem(&f.sql.0, line, m);
            }
        }
    }
}

impl Checker<'_> {
    /// Whether `prognose` has a time to look ahead in, and series that are there.
    fn foresight(&mut self, file: &str, plan: &Planning) {
        let (Some(f), Some(((time, _), rows))) = (&plan.foresight, plan.traits.split_last()) else { return };
        if self.p.traits.contains_key(time) && crate::period::Steps::of(self.p, time).is_none() {
            self.problem(file, f.line, format!("'prognose' braucht Monate oder Quartale als letztes Merkmal. Ist '{time}' ein Monat wie 202701, dann schreib in sein Merkmal: erlaubt: monate"));
        }
        for (t, line) in f.per.iter().flatten() {
            if !rows.iter().any(|(r, _)| r == t) {
                let hint = hint(t, rows.iter().map(|r| r.0.as_str()));
                self.problem(file, *line, format!("'{t}' steht nicht in den Zeilen dieser Planung{hint}"));
            }
        }
    }

    /// Whether each row of a form belongs to lines of the structure as a whole.
    fn plan_structure(&mut self, file: &str, plan: &Planning, name: &str, line: usize) {
        let p = self.p;
        let Some(s) = p.structures.get(name) else {
            let hint = hint(name, p.structures.keys().map(String::as_str));
            return self.problem(file, line, format!("die Struktur '{name}' gibt es nicht{hint}"));
        };
        if plan.hierarchy.is_some() {
            self.problem(file, line, "'hierarchie' und 'struktur' gehen nicht zusammen. Beide ordnen die Zeilen");
        }
        let rows = Planning { traits: plan.traits[..plan.down()].to_vec(), ..plan.clone() };
        let Some((detail, _)) = &s.detail else {
            return self.problem(file, line, format!("die Struktur '{name}' braucht dafür 'einzeln' mit dem Merkmal, dessen Werte unter ihren Zeilen geplant werden"));
        };
        if !rows.traits.iter().any(|(t, _)| t == detail) {
            return self.problem(file, line, format!("'{detail}' steht in der Struktur unter 'einzeln', aber nicht in den Zeilen dieser Planung"));
        }
        if s.limits().any(|l| matches!(l.2, Limit::Period(_))) {
            return self.problem(file, line, format!("die Struktur '{name}' wählt mit 'zeitraum' aus. Das geht nur in Berichten"));
        }
        let known = p.plan_traits(&rows);
        // What `umfang` needs is reported as a filter.
        let lines = s.lines.iter().filter_map(|l| if let Selected::Rows { any, .. } = &l.what { Some(any) } else { None });
        for t in lines.flatten().flatten().map(|l| &l.0).collect::<std::collections::BTreeSet<_>>().into_iter().filter(|t| !known.contains(t)) {
            self.problem(file, line, format!("die Struktur '{name}' wählt nach '{t}' aus, das die Zeilen dieser Planung nicht kennen"));
        }
    }
}

/// All columns of a table with a query, in order.
pub fn columns(t: &Table) -> Vec<String> {
    let traits = t.key.iter().chain(&t.attributes).map(|(n, _)| n.clone());
    traits.chain(t.fields.iter().map(|f| f.name.clone())).collect()
}

/// Columns that the query of a `Bestand` yields only to say which row counts.
pub fn guides(t: &Table) -> Vec<String> {
    let own = columns(t);
    let mut out: Vec<String> = t.order.iter().chain(&t.deleted).map(|c| c.0.clone()).filter(|c| !own.contains(c)).collect();
    out.dedup();
    out
}

/// Whether there is an order in which a running sum can run.
pub fn running(p: &Project, r: &Report, c: &Computed) -> Result<(), String> {
    let nodes = r.rows.last().is_some_and(|(t, _)| p.arranges(t));
    if let How::Running(of) = &c.how && p.figure(&r.view.0, of).is_some() {
        return Err(format!("'{}' kann '{of}' nicht aufsummieren, weil '{of}' mehr als eine Summe ist", c.name));
    }
    if matches!(c.how, How::Running(_)) && r.column.is_none() && nodes {
        return Err(format!("'{}' läuft über das letzte Merkmal der Zeilen, und das kann keine Hierarchie oder Struktur sein. Setze ein Merkmal in die Spalten", c.name));
    }
    if matches!(c.how, How::Running(_)) && r.column.as_ref().is_some_and(|c| p.structures.contains_key(&c.0)) {
        return Err(format!("'{}' läuft über die Spalten, und die sind hier Zeilen einer Struktur in einer eigenen Ordnung", c.name));
    }
    let Some((_, s)) = p.structure(r) else {
        let share = matches!(c.how, How::Share { .. });
        return if share { Err(format!("'{}' ist der Anteil an einer Zeile einer Struktur. Es braucht eine in 'zeilen'", c.name)) } else { Ok(()) };
    };
    match &c.how {
        How::Running(of) if r.computed.iter().any(|c| c.name == *of) => Err(format!("mit einer Struktur in den Zeilen kann '{}' nur eine Kennzahl der Sicht aufsummieren", c.name)),
        How::Share { line, .. } if !s.lines.iter().any(|l| l.name == *line) => {
            Err(format!("die Struktur hat keine Zeile '{line}'{}", hint(line, s.lines.iter().map(|l| l.name.as_str()))))
        }
        _ => Ok(()),
    }
}

/// The condition for a filter on a day, or the line of a wrong value and what is wrong with it.
pub fn limit_sql(p: &Project, of: &str, limit: &Limit, day: i64) -> Result<String, (usize, String)> {
    let ty = p.traits.get(of).map(|t| t.ty).ok_or((0, format!("das Merkmal '{of}' gibt es nicht")))?;
    let literal = |(text, line): &(String, usize)| {
        let value = crate::access::value(text, ty).ok_or_else(|| (*line, format!("'{text}' ist kein Wert vom Typ {} für '{of}'", ty.name())))?;
        Ok(crate::access::literal(&value, ty))
    };
    let column = ident(of);
    let parts = match limit {
        Limit::Values(values) => {
            let one = |v: &(String, usize)| Ok(if v.0 == Limit::NOTHING { format!("{column} IS NULL") } else { format!("{column} = {}", literal(v)?) });
            let all: Vec<_> = values.iter().map(one).collect::<Result<_, _>>()?;
            return Ok(if all.is_empty() { "1 = 0".into() } else { format!("({})", all.join(" OR ")) });
        }
        Limit::Except(values) => {
            let (nothing, named): (Vec<_>, Vec<_>) = values.iter().partition(|v| v.0 == Limit::NOTHING);
            let mut all: Vec<_> = named.into_iter().map(|v| Ok(format!("{column} <> {}", literal(v)?))).collect::<Result<_, _>>()?;
            return Ok(if nothing.is_empty() {
                if all.is_empty() { "1 = 1".into() } else { format!("({column} IS NULL OR ({}))", all.join(" AND ")) }
            } else {
                all.insert(0, format!("{column} IS NOT NULL"));
                format!("({})", all.join(" AND "))
            });
        }
        Limit::Range(from, to) => [(from, ">="), (to, "<=")],
        Limit::Period(period) => return limit_sql(p, of, &period.limit(p, of, day)?, day),
    };
    let mut all = Vec::new();
    for (end, than) in parts {
        if let Some(v) = end {
            all.push(format!("{column} {than} {}", literal(v)?));
        }
    }
    if all.is_empty() { Err((0, format!("der Filter für '{of}' braucht 'von' oder 'bis'"))) } else { Ok(format!("({})", all.join(" AND "))) }
}

/// SQL with the rows of a table that break a rule.
pub fn broken_sql(table: &str, r: &Rule) -> String {
    // The condition may end in a comment.
    format!("SELECT * FROM {} WHERE NOT ({}\n)", ident(table), r.condition)
}

/// SQL with the rows of a table that count on a day.
pub fn rows_on(name: &str, t: &Table, day: i64) -> String {
    let valid = t.valid.as_ref().map_or(String::new(), |v| format!(" WHERE {}", valid_sql(v, day)));
    format!("{}{valid}", ident(name))
}

/// The condition for rows that count on a day.
fn valid_sql(v: &Validity, day: i64) -> String {
    let (from, to, day) = (ident(&v.from.0), ident(&v.to.0), format_date(day));
    format!("{from} <= DATE '{day}' AND ({to} IS NULL OR {to} >= DATE '{day}')")
}

/// SQL with one row per value of a `Merkmal`: what its `Stammdaten` say on a day, with other `names` for their `columns`.
pub fn master_sql(table: &str, of: &str, (since, valid): (Option<&str>, Option<&Validity>), columns: &[String], names: &[String], day: i64) -> String {
    let (of, table) = (ident(of), ident(table));
    let all = |name: &dyn Fn((&String, &String)) -> String| std::iter::once(of.clone()).chain(columns.iter().zip(names).map(name)).collect::<Vec<_>>().join(", ");
    let columns = all(&|(c, n)| if c == n { ident(c) } else { format!("{} AS {}", ident(c), ident(n)) });
    let names = all(&|(_, n)| ident(n));
    let valid = valid.map(|v| valid_sql(v, day));
    let Some(since) = since.map(ident) else {
        // A table without older states can still say how long its rows hold.
        return format!("(SELECT {columns} FROM {table}{})", valid.map_or(String::new(), |v| format!(" WHERE {v}")));
    };
    let valid = valid.map_or(String::new(), |v| format!(" AND {v}"));
    format!(
        "(SELECT {names} FROM (SELECT {columns}, ROW_NUMBER() OVER (PARTITION BY {of} ORDER BY {since} DESC) AS jssdb_rang \
         FROM {table} WHERE {since} <= DATE '{}'{valid}) AS alle WHERE jssdb_rang = 1)",
        format_date(day))
}

/// The texts to show next to the values of a `Merkmal`, by value as `Field::show` writes it.
pub fn texts(p: &Project, of: &str, day: i64, db: &Database) -> Result<HashMap<String, String>, String> {
    let Some(t) = p.traits.get(of) else { return Ok(HashMap::new()) };
    if let Some(d) = &t.derived {
        // A year that begins in April has April as its month 1.
        let first = if d.part == Part::MonthOfYear { d.begins as usize - 1 } else { 0 };
        let names = d.part.names();
        return Ok((1..).zip(names.iter().cycle().skip(first).take(names.len())).map(|(n, name): (i64, _)| (n.to_string(), name.to_string())).collect());
    }
    let (Some((master, _)), Some((text, _))) = (&t.master, &t.text) else { return Ok(HashMap::new()) };
    let table = p.tables.get(master);
    let since = (table.and_then(|t| t.key.get(1)).map(|k| k.0.as_str()), table.and_then(|t| t.valid.as_ref()));
    let r = query(&format!("SELECT * FROM {} AS texte", master_sql(master, p.refers(of), since, std::slice::from_ref(text), std::slice::from_ref(text), day)), db)?;
    let show = |row: &Vec<Value>| (row[1] != Value::Null).then(|| (r.schema.fields[0].show(&row[0]), r.schema.fields[1].show(&row[1])));
    let mut out: HashMap<String, String> = r.rows.iter().filter_map(show).collect();
    if p.traits.values().any(|t| t.names.as_ref().is_some_and(|n| n.0 == p.refers(of))) {
        out.entry(NOT_KNOWN.to_string()).or_insert_with(|| "unbekannt".into());
    }
    Ok(out)
}

/// SQL with the rows of a view, in parentheses, and at least the columns `needed`. Those that a
/// table lacks are NULL, attributes come from the `Stammdaten` as they are on `day`. Only rows
/// that count on that day and that are within `reach` are there.
pub fn view_sql(p: &Project, view: &str, needed: &[&str], day: i64, reach: &Reach) -> String {
    let stored = p.stored_columns(view);
    let rows = match p.views.get(view).and_then(|v| v.query.as_ref()) {
        Some(q) => query_sql(p, q, &stored, day),
        None => union_sql(p, view, &stored, day),
    };
    with_columns(p, with_masters(p, within(p, rows, &stored, reach, &[]), &stored, &with_needs(p, needed), day), needed, day)
}

/// The rows within `reach` that also meet `filters`. Both follow the `Stammdaten` of today, whatever
/// day is shown: nobody sees more by choosing another one, and a planning is what its form shows.
fn within(p: &Project, base: String, stored: &Columns, reach: &Reach, filters: &[(String, usize, Limit)]) -> String {
    if *reach == Reach::All && filters.is_empty() {
        return base;
    }
    let columns: Vec<_> = stored.traits.iter().chain(&stored.measures).map(|c| ident(c)).collect();
    let joins = reach.joins("erlaubt");
    let needed: Vec<_> = reach.traits().into_iter().chain(filters.iter().map(|f| f.0.as_str())).collect();
    let all = with_masters(p, base, stored, &needed, today());
    // `check` has refused values that cannot be read. Nothing would meet them.
    let limits: String = filters.iter().map(|(t, _, l)| format!(" AND {}", limit_sql(p, t, l, today()).unwrap_or_else(|_| "1 = 0".into()))).collect();
    format!("(SELECT {} FROM {all} AS erlaubt{joins} WHERE ({}){limits})", columns.join(", "), reach.condition(p))
}

/// In the query of a view: the day that is looked at.
const DAY: &str = "stichtag";

/// The query of a view with the day in it, or the line and the name of something unknown.
pub fn view_query(q: &ViewQuery, day: i64) -> Result<String, (usize, String)> {
    let sql = functions::fill(&q.sql.1, |n| (n == DAY).then(|| format!("DATE '{}'", format_date(day))))?;
    Ok(sql.trim_end().trim_end_matches(';').into())
}

/// The rows that the query of a view yields if the tables contain only what counts on `day`.
fn query_sql(p: &Project, q: &ViewQuery, all: &Columns, day: i64) -> String {
    // `check` has refused other names. What remains stays as it is and is an error of the database.
    let sql = view_query(q, day).unwrap_or_else(|_| q.sql.1.clone());
    let of_day = |(name, t): (&String, &Table)| {
        let v = t.valid.as_ref().filter(|_| sql.contains(name.as_str()))?;
        Some(format!("{0} AS (SELECT * FROM {0} WHERE {1})", ident(name), valid_sql(v, day)))
    };
    let tables: Vec<_> = p.tables.iter().filter_map(of_day).collect();
    let with = if tables.is_empty() { String::new() } else { format!("WITH {} ", tables.join(", ")) };
    let columns: Vec<_> = all.traits.iter().chain(&all.measures).map(|c| ident(c)).collect();
    // The query may end in a comment.
    format!("({with}SELECT {} FROM ({sql}\n) AS abfrage)", columns.join(", "))
}

/// The differences of some versions of a planning in the column `differenz`, like `view_sql`.
pub fn plan_sql(p: &Project, name: &str, plan: &Planning, layers: &[&str], needed: &[&str], day: i64, reach: &Reach) -> String {
    let traits: Vec<_> = plan.traits.iter().map(|(t, _)| t.clone()).collect();
    let stored = Columns { traits, measures: vec![Journal::DIFFERENCE.into()] };
    let list: Vec<_> = stored.traits.iter().chain(&stored.measures).map(|c| ident(c)).collect();
    // Names of versions in the model contain nothing to escape.
    let layers: Vec<_> = layers.iter().map(|v| format!("'{v}'")).collect();
    // One row for each combination, because each would be rounded when it is converted.
    let (difference, by) = (ident(Journal::DIFFERENCE), list[..list.len() - 1].join(", "));
    let base = format!("(SELECT {by}, SUM({difference}) AS {difference} FROM {} WHERE {} IN ({}) GROUP BY {by})", ident(&Journal::table(name)), ident(Journal::VERSION), layers.join(", "));
    with_columns(p, with_masters(p, within(p, base, &stored, reach, &plan.filters), &stored, &with_needs(p, needed), day), needed, day)
}

fn with_masters(p: &Project, base: String, stored: &Columns, needed: &[&str], day: i64) -> String {
    let masters = p.master_data(stored);
    // Attributes of attributes need the tables in between, from the last to the first.
    let mut wanted: Vec<&str> = needed.to_vec();
    let mut names = stored.traits.clone();
    names.extend(masters.iter().flat_map(|m| m.attributes.iter().cloned()));
    let mut derived = p.derived(&names);
    derived.reverse();
    derived.retain(|(name, d)| {
        let used = wanted.contains(name);
        if used {
            wanted.push(&d.of.0);
        }
        used
    });
    derived.reverse();
    let mut used = Vec::new();
    for m in masters.iter().rev() {
        if m.attributes.iter().any(|a| wanted.contains(&a.as_str())) {
            wanted.push(&m.of);
            used.push(m);
        }
    }
    if used.is_empty() && derived.is_empty() {
        return base;
    }
    let mut sql = format!("{base} AS basis");
    // Where a column comes from, if not from the tables themselves.
    let mut places: HashMap<&str, String> = HashMap::new();
    for (i, m) in used.iter().rev().enumerate() {
        let (alias, of) = (format!("stamm{i}"), ident(&m.of));
        let from = places.get(m.of.as_str()).cloned().unwrap_or_else(|| format!("basis.{of}"));
        let table = master_sql(m.table, m.key, (m.since, m.valid), &m.columns, &m.attributes, day);
        sql.push_str(&format!(" LEFT JOIN {table} AS {alias} ON {alias}.{} = {from}", ident(m.key)));
        m.attributes.iter().for_each(|a| drop(places.insert(a, format!("{alias}.{}", ident(a)))));
    }
    for (name, d) in &derived {
        let place = |n: &str| places.get(n).cloned().or_else(|| stored.traits.iter().any(|t| t == n).then(|| format!("basis.{}", ident(n))));
        let Some(from) = place(&d.of.0) else { continue };
        let part = d.sql(&from, p.traits.get(&d.of.0).map_or(Meaning::Plain, |t| t.ty.meaning));
        // A table that lacks the month can still have the year.
        let sql = place(name).map_or(part.clone(), |own| format!("CASE WHEN {from} IS NULL THEN {own} ELSE {part} END"));
        places.insert(name, sql);
    }
    let has = |c: &&String| stored.traits.contains(c) || stored.measures.contains(c) || places.contains_key(c.as_str());
    let column = |c: &String| {
        let name = ident(c);
        format!("{} AS {name}", places.get(c.as_str()).cloned().unwrap_or_else(|| format!("basis.{name}")))
    };
    let attributes = masters.iter().flat_map(|m| &m.attributes);
    let more: Vec<String> = derived.iter().map(|d| d.0.to_string()).filter(|d| !names.contains(d)).collect();
    let list: Vec<_> = stored.traits.iter().chain(attributes).chain(&more).chain(&stored.measures).filter(has).map(column).collect();
    format!("(SELECT {} FROM {sql})", list.join(", "))
}

fn union_sql(p: &Project, view: &str, all: &Columns, day: i64) -> String {
    let ty = |c: &String| {
        // Tables outside the view may use the same name with another type. Within it, `check` allows only one.
        let of_field = || p.view_measures(view).into_iter().find(|f| f.name == *c).map(|f| f.ty);
        p.traits.get(c).map(|t| t.ty).or_else(of_field)
    };
    let part = |t: &String| {
        let has = p.tables.get(t).map(columns).unwrap_or_default();
        let column = |c: &String| match has.contains(c) {
            true => ident(c),
            false => format!("CAST(NULL AS {}) AS {}", ty(c).map_or("VARCHAR".into(), sql_type), ident(c)),
        };
        let list: Vec<_> = all.traits.iter().chain(&all.measures).map(column).collect();
        format!("SELECT {} FROM {}", list.join(", "), p.tables.get(t).map_or_else(|| ident(t), |of| rows_on(t, of, day)))
    };
    let parts: Vec<_> = p.views[view].tables.iter().map(|(t, _)| part(t)).collect();
    format!("({})", parts.join(" UNION ALL "))
}

fn sql_type(ty: crate::model::Type) -> String {
    use jssdb_types::{DataType, Meaning};
    match (ty.ty, ty.meaning) {
        (_, Meaning::Date) => "DATE".into(),
        (_, Meaning::Timestamp) => "TIMESTAMP".into(),
        (_, Meaning::Decimal(s)) => format!("DECIMAL(18,{s})"),
        (DataType::Int64, _) => "BIGINT".into(),
        (DataType::Float64, _) => "DOUBLE".into(),
        (DataType::Bool, _) => "BOOLEAN".into(),
        (DataType::Utf8, _) => "VARCHAR".into(),
    }
}
