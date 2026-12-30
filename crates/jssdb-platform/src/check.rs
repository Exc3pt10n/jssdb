//! Checks what the files of a project say about each other, without any data.

use crate::build::{ERRORS, STATE, journal_schema, table_schema};
use crate::database::{check_insert, describe, ident};
use crate::model::{Journal, Kind, Problem, Project, Rule, Table, hint};
use jssdb_sql::SqlError;
use jssdb_storage::Database;
use std::collections::{BTreeMap, BTreeSet};

/// The columns of a view: `Merkmale` and `Kennzahlen` of all its tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Columns {
    pub traits: Vec<String>,
    pub measures: Vec<String>,
}

impl Project {
    pub fn view_columns(&self, view: &str) -> Columns {
        let mut c = Columns::default();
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

/// Everything that is wrong, in the order of files and lines.
pub fn check(p: &Project, mut problems: Vec<Problem>) -> Vec<Problem> {
    let mut c = Checker { p, problems: &mut problems };
    p.tables.iter().for_each(|(n, t)| c.table(n, t));
    c.others();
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
        let raw: Vec<_> = found.tables.iter().filter(|t| self.p.tables.get(*t).is_some_and(|t| t.kind == Kind::Raw)).collect();
        if raw.len() > 1 {
            let names: Vec<_> = raw.iter().map(|r| r.as_str()).collect();
            self.problem(file, 1, format!(
                "die Umrechnung liest mehrere Rohdaten ({}). Erlaubt ist eine, weil sie je Lieferung läuft. \
                 Lade jede in eine eigene Tabelle und verbinde diese", names.join(", ")));
        }
        let wanted = columns(t);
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
        if fits && db.table(name).is_some() && let Err(e) = check_insert(name, &found.columns, sql, &db) {
            self.sql_problem(file, &e);
        }
    }

    fn known(&mut self, file: &str, what: &str, (name, line): &(String, usize), all: &[String]) {
        if !all.contains(name) {
            let hint = hint(name, all.iter().map(String::as_str));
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

    fn others(&mut self) {
        let p = self.p;
        if let Err(names) = p.order() {
            for n in &names {
                self.problem(&p.tables[n].sql.0, 1, format!("diese Tabellen lesen sich im Kreis: {}", names.join(", ")));
            }
        }
        for own in [STATE, ERRORS] {
            if let Some(t) = p.tables.get(own) {
                self.problem(format!("tabellen/{own}.yaml"), t.line, format!("den Namen '{own}' braucht die Plattform selbst"));
            }
        }
        for (name, v) in &p.views {
            let file = format!("sichten/{name}.yaml");
            if p.tables.contains_key(name) {
                self.problem(&file, v.line, format!("'{name}' heißt schon eine Tabelle"));
            }
            let mut types = BTreeMap::new();
            for (t, line) in &v.tables {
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
                        }
                    }
                }
            }
        }
        for (name, r) in &p.reports {
            let file = format!("berichte/{name}.yaml");
            let Some(c) = self.view(&file, &r.view) else { continue };
            r.rows.iter().chain(&r.column).for_each(|t| self.known(&file, "das Merkmal", t, &c.traits));
            r.measures.iter().for_each(|m| self.known(&file, "die Kennzahl", m, &c.measures));
            if let Some((c, line)) = &r.column && r.rows.iter().any(|(n, _)| n == c) {
                self.problem(&file, *line, format!("'{c}' kann nicht zugleich in Zeilen und Spalten stehen"));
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
            self.known(&file, "die Kennzahl", &plan.measure, &c.measures);
            if let Some(f) = journal_schema(p, plan).as_ref().and_then(|s| s.iter().find(|f| f.name == Journal::DIFFERENCE))
                && f.ty != jssdb_types::DataType::Int64
            {
                self.problem(&file, plan.measure.1, "geplant werden können nur ganze Zahlen und Dezimalzahlen, weil Summen genau stimmen müssen");
            }
        }
    }
}

/// All columns of a table with a query, in order.
pub fn columns(t: &Table) -> Vec<String> {
    let traits = t.key.iter().chain(&t.attributes).map(|(n, _)| n.clone());
    traits.chain(t.fields.iter().map(|f| f.name.clone())).collect()
}

/// SQL with the rows of a table that break a rule.
pub fn broken_sql(table: &str, r: &Rule) -> String {
    // The condition may end in a comment.
    format!("SELECT * FROM {} WHERE NOT ({}\n)", ident(table), r.condition)
}

/// SQL with the rows of a view, in parentheses. Columns that a table lacks are NULL.
pub fn view_sql(p: &Project, view: &str) -> String {
    let all = p.view_columns(view);
    let ty = |c: &String| {
        let of_field = || p.tables.values().flat_map(|t| &t.fields).find(|f| f.name == *c).map(|f| f.ty);
        p.traits.get(c).map(|t| t.ty).or_else(of_field)
    };
    let part = |t: &String| {
        let has = p.tables.get(t).map(columns).unwrap_or_default();
        let column = |c: &String| match has.contains(c) {
            true => ident(c),
            false => format!("CAST(NULL AS {}) AS {}", ty(c).map_or("VARCHAR".into(), sql_type), ident(c)),
        };
        let list: Vec<_> = all.traits.iter().chain(&all.measures).map(column).collect();
        format!("SELECT {} FROM {}", list.join(", "), ident(t))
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
