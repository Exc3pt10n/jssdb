//! What is built on what: before somebody changes a part of the model they should know what follows
//! from it, down to single columns, because most columns of a table matter only to a few reports.

use crate::check::view_query;
use crate::database::{Origins, origins};
use crate::functions;
use crate::model::{Course, Grant, Kind, Limit, Project, Selection, Source, Trait, hint};
use crate::period::Period;
use crate::{formula, hierarchy};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;

/// Something that others can be built on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum What {
    Trait,
    Table,
    View,
    Hierarchy,
    Structure,
    Rates,
    Report,
    Overview,
    Planning,
    Function,
    Role,
}

impl What {
    pub const ALL: [What; 11] =
        [What::Trait, What::Table, What::View, What::Hierarchy, What::Structure, What::Rates, What::Report, What::Overview, What::Planning, What::Function, What::Role];

    pub fn name(self) -> &'static str {
        match self {
            What::Trait => "Merkmal",
            What::Table => "Tabelle",
            What::View => "Sicht",
            What::Hierarchy => "Hierarchie",
            What::Structure => "Struktur",
            What::Rates => "Kurse",
            What::Report => "Bericht",
            What::Overview => "Übersicht",
            What::Planning => "Planung",
            What::Function => "Funktion",
            What::Role => "Rolle",
        }
    }

    pub fn folder(self) -> &'static str {
        use crate::model::{FUNCTIONS, HIERARCHIES, OVERVIEWS, PLANNINGS, RATES, REPORTS, ROLES, STRUCTURES, TABLES, TRAITS, VIEWS};
        match self {
            What::Trait => TRAITS.0,
            What::Table => TABLES.0,
            What::View => VIEWS.0,
            What::Hierarchy => HIERARCHIES.0,
            What::Structure => STRUCTURES.0,
            What::Rates => RATES.0,
            What::Report => REPORTS.0,
            What::Overview => OVERVIEWS.0,
            What::Planning => PLANNINGS.0,
            What::Function => FUNCTIONS.0,
            What::Role => ROLES.0,
        }
    }
}

/// A part of the model, or one of the columns of a table or view.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Part {
    pub what: What,
    pub name: String,
    pub column: Option<String>,
}

impl Part {
    pub fn new(what: What, name: &str) -> Part {
        Part { what, name: name.into(), column: None }
    }

    pub fn column(what: What, name: &str, column: &str) -> Part {
        Part { what, name: name.into(), column: Some(column.into()) }
    }

    /// The table of a column, or the part itself.
    pub fn whole(&self) -> Part {
        Part { column: None, ..self.clone() }
    }
}

/// `by` is built on `of`, and the file and line that say so.
#[derive(Clone, Debug)]
struct Use {
    of: Part,
    by: Part,
    file: String,
    line: usize,
}

/// Something that changes with something else.
#[derive(Clone, Debug, PartialEq)]
pub struct Affected {
    pub part: Part,
    /// Only these columns. None stands for the whole of it.
    pub columns: BTreeSet<String>,
    pub file: String,
    pub line: usize,
    /// The area that it belongs to.
    pub area: Option<String>,
    /// What it depends on itself, if not what was asked for.
    pub through: Option<Part>,
}

pub struct Uses<'a> {
    p: &'a Project,
    all: Vec<Use>,
}

/// The first line of a text with a word in it.
fn line_of(text: &str, word: &str) -> usize {
    let is = |l: &str| l.split("--").next().unwrap_or("").split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w.eq_ignore_ascii_case(word));
    text.lines().position(is).map_or(1, |i| i + 1)
}

impl<'a> Uses<'a> {
    pub fn of(p: &'a Project) -> Uses<'a> {
        let mut u = Uses { p, all: Vec::new() };
        u.traits();
        u.tables();
        u.views();
        for (name, h) in &p.hierarchies {
            let (by, file) = (Part::new(What::Hierarchy, name), format!("hierarchien/{name}.yaml"));
            u.add(Part::new(What::Trait, &h.of.0), &by, &file, h.of.1);
            if let Source::Table((t, line)) = &h.source {
                for c in [hierarchy::NODE, hierarchy::PARENT, hierarchy::LABEL] {
                    u.add(Part::column(What::Table, t, c), &by, &file, *line);
                }
            }
        }
        for (name, s) in &p.structures {
            let (by, file) = (Part::new(What::Structure, name), format!("strukturen/{name}.yaml"));
            for (of, line) in s.conditions() {
                let what = if p.hierarchies.contains_key(of) { What::Hierarchy } else { What::Trait };
                u.add(Part::new(what, of), &by, &file, line);
            }
            s.limits().for_each(|l| u.period(&l.2, &by, &file));
        }
        for (name, r) in &p.rates {
            let (by, file) = (Part::new(What::Rates, name), format!("kurse/{name}.yaml"));
            u.add(Part::new(What::Trait, &r.of.0), &by, &file, r.of.1);
            for (c, line) in [&r.from, &r.to, &r.factor].into_iter().chain(&r.since) {
                u.add(Part::column(What::Table, &r.table.0, c), &by, &file, *line);
            }
            r.only.iter().for_each(|(c, line, _)| u.add(Part::column(What::Table, &r.table.0, c), &by, &file, *line));
        }
        u.reports();
        for (name, o) in &p.overviews {
            let (by, file) = (Part::new(What::Overview, name), format!("uebersichten/{name}.yaml"));
            for t in &o.tiles {
                u.add(Part::new(What::Report, &t.report.0), &by, &file, t.report.1);
                for (f, line, limit) in &t.filters {
                    let what = if p.hierarchies.contains_key(f) { What::Hierarchy } else { What::Trait };
                    u.add(Part::new(what, f), &by, &file, *line);
                    u.period(limit, &by, &file);
                }
            }
            o.filters.iter().for_each(|(f, line)| u.add(Part::new(What::Trait, f), &by, &file, *line));
        }
        u.plannings();
        u.roles();
        u
    }

    fn add(&mut self, of: Part, by: &Part, file: &str, line: usize) {
        self.all.push(Use { of, by: by.clone(), file: file.into(), line });
    }

    fn traits(&mut self) {
        for (name, t) in &self.p.traits {
            let (by, file) = (Part::new(What::Trait, name), format!("merkmale/{name}.yaml"));
            if let Some(a) = &t.attribute {
                self.add(Part::new(What::Trait, &a.of.0), &by, &file, a.of.1);
                self.add(Part::new(What::Trait, &a.field.0), &by, &file, a.field.1);
                continue;
            }
            if let Some((of, line)) = &t.names {
                self.add(Part::new(What::Trait, of), &by, &file, *line);
            }
            if let Some((table, line)) = &t.master {
                self.add(Part::new(What::Table, table), &by, &file, *line);
                self.add(Part::column(What::Table, table, name), &by, &file, *line);
                if let Some((text, line)) = &t.text {
                    self.add(Part::column(What::Table, table, text), &by, &file, *line);
                }
            }
            if let Some(d) = &t.derived {
                self.add(Part::new(What::Trait, &d.of.0), &by, &file, d.of.1);
            }
        }
    }

    /// A column of `by` for each one that a query yields.
    fn query(&mut self, by: &Part, columns: &[String], found: Option<Origins>, (file, sql): &(String, String)) {
        let Some(found) = found else { return };
        for (name, from) in found.columns.iter().filter(|(n, _)| columns.contains(n)) {
            for (table, c) in from {
                self.add(Part::column(What::Table, table, c), &Part::column(by.what, &by.name, name), file, line_of(sql, c));
            }
        }
        for (table, c) in &found.rows {
            self.add(Part::column(What::Table, table, c), by, file, line_of(sql, c));
        }
        for table in &found.tables {
            self.add(Part::new(What::Table, table), by, file, line_of(sql, table));
        }
    }

    /// What a figure needs besides its own values.
    fn figure(&mut self, by: &Part, file: &str, f: &crate::model::Field) {
        for (of, line) in f.total.iter().filter_map(|t| t.over.as_ref()).chain(&f.unit_of) {
            self.add(Part::new(What::Trait, of), by, file, *line);
        }
    }

    fn tables(&mut self) {
        let db = self.p.empty_database();
        for (name, t) in self.p.tables.iter().filter(|(_, t)| t.kind != Kind::Raw) {
            let (whole, file) = (Part::new(What::Table, name), format!("tabellen/{name}.yaml"));
            for (c, line) in t.key.iter().chain(&t.attributes) {
                self.add(Part::new(What::Trait, c), &Part::column(What::Table, name, c), &file, *line);
            }
            t.fields.iter().for_each(|f| self.figure(&Part::column(What::Table, name, &f.name), &file, f));
            self.query(&whole, &crate::check::columns(t), origins(&t.sql.1, &db), &t.sql);
        }
    }

    fn views(&mut self) {
        let (p, db) = (self.p, self.p.empty_database());
        for (name, v) in &p.views {
            let (whole, file) = (Part::new(What::View, name), format!("sichten/{name}.yaml"));
            let column = |c: &str| Part::column(What::View, name, c);
            for (table, line) in &v.tables {
                let Some(t) = p.tables.get(table) else { continue };
                self.add(Part::new(What::Table, table), &whole, &file, *line);
                for c in crate::check::columns(t) {
                    self.add(Part::column(What::Table, table, &c), &column(&c), &file, *line);
                }
            }
            if let Some(q) = &v.query {
                q.traits.iter().for_each(|(t, line)| self.add(Part::new(What::Trait, t), &column(t), &file, *line));
                q.measures.iter().for_each(|m| self.figure(&column(&m.name), &file, m));
                let sql = view_query(q, 0).unwrap_or_else(|_| q.sql.1.clone());
                let columns: Vec<_> = q.traits.iter().map(|t| &t.0).chain(q.measures.iter().map(|m| &m.name)).cloned().collect();
                self.query(&whole, &columns, origins(&sql, &db), &q.sql);
            }
            // What master data and the calendar add.
            let stored = p.stored_columns(name);
            let mut known = stored.traits.clone();
            for m in p.master_data(&stored) {
                for (c, a) in m.columns.iter().zip(&m.attributes) {
                    self.add(Part::column(What::Table, m.table, c), &column(a), &file, v.line);
                    self.add(column(&m.of), &column(a), &file, v.line);
                    self.add(Part::new(What::Trait, a), &column(a), &file, v.line);
                }
                known.extend(m.attributes);
            }
            for (d, from) in p.derived(&known) {
                self.add(column(&from.of.0), &column(d), &file, v.line);
                self.add(Part::new(What::Trait, d), &column(d), &file, v.line);
            }
        }
    }

    /// The `Merkmal` that says when the year of a period begins.
    fn period(&mut self, limit: &Limit, by: &Part, file: &str) {
        if let Limit::Period(Period { of: (of, line), .. }) = limit && self.p.traits.contains_key(of) {
            self.add(Part::new(What::Trait, of), by, file, *line);
        }
    }

    /// A `Merkmal` or hierarchy that is shown, with the text beside its values.
    fn shown(&mut self, view: &str, (name, line): &(String, usize), by: &Part, file: &str) {
        let p = self.p;
        if let Some(s) = p.structures.get(name) {
            self.add(Part::new(What::Structure, name), by, file, *line);
            s.conditions().for_each(|(of, _)| self.shown(view, &(of.clone(), *line), by, file));
            return;
        }
        if p.hierarchies.contains_key(name) {
            self.add(Part::new(What::Hierarchy, name), by, file, *line);
        }
        let base = p.base(name);
        self.add(Part::column(What::View, view, base), by, file, *line);
        if let Some(Trait { master: Some((table, _)), text: Some((text, _)), .. }) = p.traits.get(base) {
            self.add(Part::column(What::Table, table, text), by, file, *line);
        }
    }

    fn reports(&mut self) {
        for (name, r) in &self.p.reports {
            let (by, file, view) = (Part::new(What::Report, name), format!("berichte/{name}.yaml"), &r.view.0);
            self.add(Part::new(What::View, view), &by, &file, r.view.1);
            let across = r.column.iter().filter(|c| c.0 != Course::DAY);
            r.rows.iter().chain(across).chain(&r.more).for_each(|t| self.shown(view, t, &by, &file));
            for (t, line, limit) in &r.filters {
                self.shown(view, &(t.clone(), *line), &by, &file);
                self.period(limit, &by, &file);
            }
            r.documents.iter().for_each(|t| self.shown(view, t, &by, &file));
            r.measures.iter().for_each(|(m, line)| self.add(Part::column(What::View, view, m), &by, &file, *line));
            for c in &r.computed {
                for n in formula::names(c).into_iter().filter(|n| !n.contains('.') && !r.computed.iter().any(|c| c.name == *n)) {
                    self.add(Part::column(What::View, view, n), &by, &file, c.line);
                }
            }
            for (plan, line, _) in &r.plans {
                self.add(Part::new(What::Planning, plan), &by, &file, *line);
            }
            if let Some(c) = &r.convert {
                c.plan.iter().chain([&c.rates]).for_each(|(r, line)| self.add(Part::new(What::Rates, r), &by, &file, *line));
                c.at.iter().for_each(|(at, line)| self.add(Part::column(What::View, view, at), &by, &file, *line));
            }
        }
    }

    fn plannings(&mut self) {
        let p = self.p;
        for (name, l) in &p.plannings {
            let (by, file, view) = (Part::new(What::Planning, name), format!("planungen/{name}.yaml"), &l.view.0);
            self.add(Part::new(What::View, view), &by, &file, l.view.1);
            l.traits.iter().for_each(|t| self.shown(view, t, &by, &file));
            self.add(Part::column(What::View, view, &l.measure.0), &by, &file, l.measure.1);
            // The conditions of the structure are among the filters.
            l.structure.iter().for_each(|s| self.shown(view, s, &by, &file));
            l.filters.iter().for_each(|(t, line, _)| self.shown(view, &(t.clone(), *line), &by, &file));
            l.foresight.iter().flat_map(|f| f.per.iter().flatten()).for_each(|t| self.shown(view, t, &by, &file));
            l.hierarchy.iter().for_each(|(h, line)| self.add(Part::new(What::Hierarchy, h), &by, &file, *line));
        }
        for (name, f) in &p.functions {
            let by = Part::new(What::Function, name);
            self.add(Part::new(What::Planning, &f.planning.0), &by, &format!("funktionen/{name}.yaml"), f.planning.1);
            let Some(plan) = p.plannings.get(&f.planning.0) else { continue };
            let Some((sql, db)) = functions::fields(p, plan).and_then(|fields| functions::example(f, plan, &fields, p.empty_database()).ok()) else { continue };
            let Some(mut found) = origins(&sql, &db) else { continue };
            // The others are versions of the planning.
            found.tables.retain(|t| p.tables.contains_key(t));
            let columns: BTreeSet<_> = found.columns.into_iter().flat_map(|c| c.1).chain(found.rows).filter(|(t, _)| p.tables.contains_key(t)).collect();
            for (t, c) in columns {
                self.add(Part::column(What::Table, &t, &c), &by, &f.sql.0, line_of(&f.sql.1, &c));
            }
            for t in found.tables {
                self.add(Part::new(What::Table, &t), &by, &f.sql.0, line_of(&f.sql.1, &t));
            }
        }
    }

    fn roles(&mut self) {
        let p = self.p;
        for (name, r) in &p.roles {
            let (by, file) = (Part::new(What::Role, name), format!("rollen/{name}.yaml"));
            for (what, s) in [(What::Report, &r.reports), (What::Planning, &r.plannings), (What::Planning, &r.views), (What::Table, &r.uploads)] {
                // Whoever may see all of them needs no change for one.
                if let Selection::These(names) = s {
                    names.iter().for_each(|(n, line)| self.add(Part::new(what, n), &by, &file, *line));
                }
            }
            for (t, grant) in &r.values {
                let line = if let Grant::These(v) = grant { v.first().map_or(r.line, |v| v.1) } else { r.line };
                let what = if p.hierarchies.contains_key(t) { What::Hierarchy } else { What::Trait };
                self.add(Part::new(what, t), &by, &file, line);
                if let Grant::Table((table, line)) = grant {
                    let what = if p.views.contains_key(table) { What::View } else { What::Table };
                    for c in [Grant::USER, p.base(t)] {
                        self.add(Part::column(what, table, c), &by, &file, *line);
                    }
                }
            }
            for (m, line) in &r.hidden {
                for v in p.views.keys().filter(|v| p.measure(v, m).is_some()) {
                    self.add(Part::column(What::View, v, m), &by, &file, *line);
                }
            }
        }
    }

    /// The columns that are computed from this one directly.
    pub fn columns_from(&self, part: &Part) -> Vec<&Part> {
        self.all.iter().filter(|u| u.of == *part && u.by.column.is_some()).map(|u| &u.by).collect()
    }

    /// The tables that fill this one.
    pub fn tables_of(&self, table: &str) -> Vec<&str> {
        let by = Part::new(What::Table, table);
        self.all.iter().filter(|u| u.by == by && u.of.what == What::Table && u.of.column.is_none()).map(|u| u.of.name.as_str()).collect()
    }

    /// All columns of a table or view.
    fn columns(&self, part: &Part) -> Vec<Part> {
        let names = match part.what {
            What::Table => match self.p.tables.get(&part.name) {
                Some(t) if t.kind == Kind::Raw => t.fields.iter().map(|f| f.name.clone()).collect(),
                Some(t) => crate::check::columns(t),
                None => Vec::new(),
            },
            What::View => {
                let c = self.p.view_columns(&part.name);
                [c.traits, c.measures].concat()
            }
            _ => Vec::new(),
        };
        names.iter().map(|c| Part::column(part.what, &part.name, c)).collect()
    }

    /// What is built on what directly, with the file and line that say so.
    pub fn direct(&self) -> impl Iterator<Item = (&Part, &Part, &str, usize)> {
        self.all.iter().map(|u| (&u.of, &u.by, u.file.as_str(), u.line))
    }

    /// Everything that changes if one of these does, in the order of `What`.
    pub fn affected(&self, start: &[Part]) -> Vec<Affected> {
        let mut by_origin: HashMap<&Part, Vec<&Use>> = HashMap::new();
        self.all.iter().for_each(|u| by_origin.entry(&u.of).or_default().push(u));
        let mut seen: BTreeSet<Part> = BTreeSet::new();
        let mut open: VecDeque<Part> = VecDeque::new();
        let mut out: BTreeMap<Part, Affected> = BTreeMap::new();
        let asked: BTreeSet<Part> = start.iter().map(Part::whole).collect();
        // A whole table is all of its columns, too.
        let mut reach = |part: Part, open: &mut VecDeque<Part>| {
            let columns = if part.column.is_none() { self.columns(&part) } else { Vec::new() };
            for p in std::iter::once(part).chain(columns) {
                if seen.insert(p.clone()) {
                    open.push_back(p);
                }
            }
        };
        start.iter().for_each(|p| reach(p.clone(), &mut open));
        while let Some(of) = open.pop_front() {
            for u in by_origin.get(&of).into_iter().flatten() {
                let whole = u.by.whole();
                if !asked.contains(&whole) {
                    let entry = out.entry(whole.clone()).or_insert_with(|| Affected {
                        part: whole.clone(),
                        area: self.p.area_of(&whole).map(String::from),
                        columns: u.by.column.iter().cloned().collect(),
                        file: u.file.clone(),
                        line: u.line,
                        through: Some(of.whole()).filter(|t| !asked.contains(t)),
                    });
                    match &u.by.column {
                        None => entry.columns.clear(),
                        Some(c) if !entry.columns.is_empty() => _ = entry.columns.insert(c.clone()),
                        Some(_) => {}
                    }
                }
                // New master data change what a Merkmal shows, not the tables that contain it.
                if u.by.what != What::Trait || of.what == What::Trait {
                    reach(u.by.clone(), &mut open);
                }
            }
        }
        let place = |w: What| What::ALL.iter().position(|a| *a == w);
        let mut out: Vec<_> = out.into_values().collect();
        out.sort_by(|a, b| (place(a.part.what), &a.part.name).cmp(&(place(b.part.what), &b.part.name)));
        out
    }

    /// What a part is built on directly.
    fn origins(&self, start: &[Part]) -> BTreeSet<&Part> {
        let asked: BTreeSet<_> = start.iter().map(Part::whole).collect();
        self.all.iter().filter(|u| start.contains(&u.by)).map(|u| &u.of).filter(|o| !asked.contains(&o.whole())).collect()
    }

    /// The parts called `name`: `umsatz` everywhere, or `absatz.umsatz` for a column of one table.
    pub fn named(&self, name: &str) -> Result<Vec<Part>, String> {
        let p = self.p;
        let name = name.trim();
        let holders = || p.tables.keys().map(|t| Part::new(What::Table, t)).chain(p.views.keys().map(|v| Part::new(What::View, v)));
        if let Some((holder, column)) = name.split_once('.') {
            let of: Vec<_> = holders().filter(|h| h.name == holder).collect();
            if of.is_empty() {
                return Err(format!("eine Tabelle oder Sicht '{holder}' gibt es nicht{}", hint(holder, p.tables.keys().chain(p.views.keys()).map(String::as_str))));
            }
            let columns: Vec<_> = of.iter().flat_map(|h| self.columns(h)).collect();
            let found: Vec<_> = columns.iter().filter(|c| c.column.as_deref() == Some(column)).cloned().collect();
            if found.is_empty() {
                let names: Vec<_> = columns.iter().filter_map(|c| c.column.as_deref()).collect();
                return Err(format!("'{holder}' hat keine Spalte '{column}'{} Vorhanden sind: {}", hint(column, names.iter().copied()), names.join(", ")));
            }
            return Ok(found);
        }
        let keys = What::ALL.map(|w| (w, p.names(w)));
        let mut found: Vec<_> = keys.iter().filter(|(_, all)| all.iter().any(|n| *n == name)).map(|(w, _)| Part::new(*w, name)).collect();
        // A Merkmal reaches its columns by itself. A Kennzahl is nothing but its columns.
        if !p.traits.contains_key(name) {
            found.extend(holders().flat_map(|h| self.columns(&h)).filter(|c| c.column.as_deref() == Some(name)));
        }
        if found.is_empty() {
            let columns: Vec<String> = holders().flat_map(|h| self.columns(&h)).filter_map(|c| c.column).collect();
            let known = keys.iter().flat_map(|(_, all)| all.iter().map(|n| n.as_str())).chain(columns.iter().map(String::as_str));
            return Err(format!("im Modell heißt nichts '{name}'{}", hint(name, known)));
        }
        Ok(found)
    }
}

impl Project {
    /// The names of all parts of a kind.
    pub fn names(&self, what: What) -> Vec<&String> {
        match what {
            What::Trait => self.traits.keys().collect(),
            What::Table => self.tables.keys().collect(),
            What::View => self.views.keys().collect(),
            What::Hierarchy => self.hierarchies.keys().collect(),
            What::Structure => self.structures.keys().collect(),
            What::Rates => self.rates.keys().collect(),
            What::Report => self.reports.keys().collect(),
            What::Overview => self.overviews.keys().collect(),
            What::Planning => self.plannings.keys().collect(),
            What::Function => self.functions.keys().collect(),
            What::Role => self.roles.keys().collect(),
        }
    }
}

fn listed(all: impl IntoIterator<Item = String>) -> String {
    all.into_iter().collect::<Vec<_>>().join(", ")
}

/// Affected parts, one per line.
pub fn show(all: &[Affected]) -> String {
    let mut o = String::new();
    for a in all {
        let columns = if a.columns.is_empty() { String::new() } else { format!(", nur {}", listed(a.columns.iter().cloned())) };
        let through = a.through.as_ref().map_or(String::new(), |t| format!(" (über {})", t.name));
        let area = a.area.as_ref().map_or(String::new(), |a| format!(" [Bereich {a}]"));
        let _ = writeln!(o, "  {} {}{columns}: {}:{}{through}{area}", a.part.what.name(), a.part.name, a.file, a.line);
    }
    o
}

/// What `name` is built on and what is built on it, for people and assistants.
pub fn report(p: &Project, name: &str) -> Result<String, String> {
    let uses = Uses::of(p);
    let start = uses.named(name)?;
    let mut o = String::new();
    let wholes: Vec<_> = start.iter().filter(|s| s.column.is_none()).collect();
    for s in &wholes {
        let area = p.area_of(s).map_or(String::new(), |a| format!(" [Bereich {a}]"));
        let _ = writeln!(o, "{} {}: {}/{}.yaml{area}", s.what.name(), s.name, s.what.folder(), s.name);
    }
    let columns: Vec<_> = start.iter().filter(|s| s.column.is_some()).map(|s| format!("{} {}", s.what.name(), s.name)).collect();
    if !columns.is_empty() {
        let _ = writeln!(o, "Spalte {} in: {}", name.split_once('.').map_or(name, |n| n.1), columns.join(", "));
    }
    let origins = uses.origins(&start);
    if !origins.is_empty() {
        // The columns of a table say more than its name.
        let named = |o: &&&Part| o.column.is_some() || !origins.iter().any(|c| c.column.is_some() && c.whole() == ***o);
        let show = |o: &&Part| o.column.as_ref().map_or_else(|| format!("{} {}", o.what.name(), o.name), |c| format!("{}.{c}", o.name));
        let _ = writeln!(o, "Beruht auf: {}", listed(origins.iter().filter(named).map(show)));
    }
    let affected = uses.affected(&start);
    if affected.is_empty() {
        o.push_str("Davon hängt nichts ab.\n");
    } else {
        let _ = write!(o, "Davon hängt ab:\n{}", show(&affected));
    }
    Ok(o)
}
