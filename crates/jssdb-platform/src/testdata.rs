//! Test data: a part of the `Rohdaten` of a server for whoever develops the model elsewhere. What
//! could tell something about real people or business is replaced here, before anything leaves.
//!
//! Only `Rohdaten` travel. Everything else follows from them on the other computer.

use crate::build::{CHECKSUM, DELIVERY, checksum, table_schema};
use crate::check::{broken_sql, view_query};
use crate::database::{Looks, Origins, Places, Shared, looks, origins, shared};
use crate::hierarchy::{NODE, PARENT};
use crate::model::{Field, Grant, Guard, Item, Kind, Limit, Problem, Project, Source, TestRules, Type, hint};
use crate::replace::Replacer;
use crate::steps::ranges;
use crate::users::{guarded, random_text, write_private};
use jssdb_storage::{Column, Database, Table as Stored};
use jssdb_types::time::{MICROS_PER_DAY, civil, format_date, parse_date, parse_timestamp};
use jssdb_types::{DataType, Meaning, Value};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

/// Rows for each table, unless the model says something else.
const USUAL: usize = 100_000;
/// In `zugang`. With it the same values are replaced by the same ones every time.
const SECRET: &str = "testdaten.schluessel";
/// So many rows are read at once.
const PIECE: usize = 1 << 16;
/// The last day of what does not end.
const FOREVER: &str = "9999-12-31";

/// What becomes of a column of the `Rohdaten`.
#[derive(Debug, Default)]
struct Fed {
    /// `Merkmale` that it goes into, and whether nothing else does.
    traits: BTreeMap<String, bool>,
    measures: bool,
    order: bool,
    /// It says from when to when a row holds, or something about more than the description of a thing.
    more: bool,
}

/// Columns, `Merkmale` and `Kennzahlen` that share their values. Only within a group are equal
/// values replaced by equal ones. If all columns were alike, a running number in one of them would be a
/// key to all others.
#[derive(Default)]
struct Groups(BTreeMap<String, String>);

fn column(table: &str, name: &str) -> String {
    format!("feld {table}.{name}")
}

fn figure(name: &str) -> String {
    format!("kennzahl {name}")
}

fn meaning(name: &str) -> String {
    format!("merkmal {name}")
}

impl Groups {
    fn of(&self, node: &str) -> String {
        let mut at = node;
        while let Some(next) = self.0.get(at) {
            at = next;
        }
        at.into()
    }

    fn link(&mut self, a: &str, b: &str) {
        let (a, b) = (self.of(a), self.of(b));
        // The name of a group does not depend on the order in which it came together.
        if a != b {
            self.0.insert(a.clone().max(b.clone()), a.min(b));
        }
    }

    fn all(&mut self, places: &Places) {
        let mut nodes = places.iter().map(|(t, c)| column(t, c));
        if let Some(first) = nodes.next() {
            nodes.for_each(|n| self.link(&first, &n));
        }
    }
}

/// What the model does with all columns.
struct Usage {
    fed: BTreeMap<(String, String), Fed>,
    groups: Groups,
    /// Values that stand in the model, written as in a delivery, and what they are values of.
    named: Vec<(String, String)>,
    /// `Merkmale` that some tables have as a whole.
    whole: BTreeSet<String>,
    /// `Merkmale` that are put together from others, or cut out of them, each time with these columns.
    built: BTreeMap<String, BTreeMap<String, Places>>,
    /// Columns of which `Kennzahlen` are computed, and these, with their table or without one for views.
    figures: BTreeMap<(String, String), Places>,
    /// `Kennzahlen` that roles hide, and the first of these roles.
    hidden: BTreeMap<String, String>,
    /// Columns that the model looks into, and where they go.
    inside: Places,
    /// `Merkmale` with limits from one value to another.
    ranged: BTreeSet<String>,
}

impl Usage {
    fn of(p: &Project) -> Usage {
        let mut u = Usage { fed: BTreeMap::new(), groups: Groups::default(), named: Vec::new(), whole: BTreeSet::new(), built: BTreeMap::new(), figures: BTreeMap::new(), hidden: BTreeMap::new(), inside: Places::new(), ranged: BTreeSet::new() };
        u.connect(p);
        for (name, r) in &p.roles {
            for (figure, _) in &r.hidden {
                u.hidden.entry(figure.clone()).or_insert(name.clone());
            }
        }
        let db = p.empty_database();
        let masters: BTreeSet<&str> = p.traits.values().filter_map(|t| t.master.as_ref()).map(|m| m.0.as_str()).collect();
        for (name, t) in p.tables.iter().filter(|(_, t)| t.kind != Kind::Raw) {
            u.look(looks(&t.sql.1, &db), &db);
            for sql in t.rules.iter().map(|r| broken_sql(name, r)) {
                u.look(looks(&sql, &db), &db);
                u.share(p, shared(&sql, &db), None);
            }
            u.share(p, shared(&t.sql.1, &db), Some(&|c| column(name, c)));
            let Some(found) = origins(&t.sql.1, &db) else { continue };
            let holds = |c: &str| t.valid.as_ref().is_some_and(|v| v.from.0 == c || v.to.0 == c);
            let about = |c: &str| masters.contains(name.as_str()) && t.attributes.iter().any(|a| a.0 == c) && !holds(c);
            let measure = |c: &str| t.fields.iter().any(|f| f.name == c);
            u.feed(p, name, &found, about, measure, t.order.as_ref().map(|o| o.0.as_str()));
        }
        for q in p.views.values().filter_map(|v| v.query.as_ref()) {
            let sql = view_query(q, 0).unwrap_or_else(|_| q.sql.1.clone());
            u.look(looks(&sql, &db), &db);
            u.share(p, shared(&sql, &db), Some(&|c| if q.measures.iter().any(|m| m.name == c) { figure(c) } else { meaning(p.base(c)) }));
            if let Some(found) = origins(&sql, &db) {
                u.feed(p, "", &found, |_| false, |c| q.measures.iter().any(|m| m.name == c), None);
            }
        }
        for f in p.functions.values() {
            let Some(plan) = p.plannings.get(&f.planning.0) else { continue };
            let Some(fields) = crate::functions::fields(p, plan) else { continue };
            if let Ok((sql, db)) = crate::functions::example(f, plan, &fields, p.empty_database()) {
                u.look(looks(&sql, &db), &db);
                u.share(p, shared(&sql, &db), None);
            }
        }
        // Columns that the model leaves out, but that are called like something it knows.
        for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
            for f in &t.fields {
                let used = u.fed.get(&(name.clone(), f.name.clone())).is_some_and(|f| !f.traits.is_empty() || f.measures);
                if !used && p.traits.contains_key(&f.name) {
                    u.groups.link(&column(name, &f.name), &meaning(&f.name));
                }
            }
        }
        u.limits(p);
        u
    }

    /// What belongs together without any query saying so.
    fn connect(&mut self, p: &Project) {
        for (name, t) in p.tables.iter().filter(|(_, t)| t.kind != Kind::Raw) {
            t.key.iter().chain(&t.attributes).for_each(|(c, _)| self.groups.link(&column(name, c), &meaning(p.base(c))));
            t.fields.iter().for_each(|f| self.groups.link(&column(name, &f.name), &figure(&f.name)));
        }
        for (name, t) in &p.traits {
            if let Some(a) = &t.attribute {
                self.groups.link(&meaning(name), &meaning(&a.field.0));
            }
        }
        for h in p.hierarchies.values() {
            if let Source::Table(_) = h.source {
                [NODE, PARENT].iter().for_each(|n| self.groups.link(&meaning(n), &meaning(&h.of.0)));
            }
        }
        for r in p.rates.values() {
            [&r.from.0, &r.to.0].iter().for_each(|c| self.groups.link(&column(&r.table.0, c), &meaning(p.base(&r.of.0))));
        }
    }

    /// What a query says about it. `into` tells what its columns become.
    fn share(&mut self, p: &Project, found: Option<Shared>, into: Option<&dyn Fn(&str) -> String>) {
        let Some(found) = found else { return };
        found.together.iter().for_each(|t| self.groups.all(t));
        let Some(into) = into else { return };
        for (name, made) in &found.columns {
            for (t, c) in &made.copied {
                self.groups.link(&column(t, c), &into(name));
            }
            if !p.traits.contains_key(name) {
                continue;
            }
            if made.copied.iter().any(|(t, _)| p.tables.get(t).is_some_and(|t| t.kind == Kind::Raw)) {
                self.whole.insert(name.clone());
            }
            if !made.built.is_empty() {
                // Put together from equal parts in two tables, it is still the same in both.
                made.built.iter().for_each(|(t, c)| self.groups.link(&column(t, c), &format!("teil {name}.{c}")));
                let parts: BTreeSet<&str> = made.built.iter().map(|b| b.1.as_str()).collect();
                self.built.entry(name.clone()).or_default().entry(parts.into_iter().collect::<Vec<_>>().join(", ")).or_default().extend(made.built.iter().cloned());
            }
        }
    }

    fn look(&mut self, found: Option<Looks>, db: &Database) {
        let Some(found) = found else { return };
        self.inside.extend(found.inside);
        let plain = |(t, c): &&(String, String)| {
            db.table(t).and_then(|t| t.schema().fields.iter().find(|f| f.name == *c)).is_some_and(|f| matches!(Type::of(f), Type::TEXT | Type::INTEGER))
        };
        // Days and amounts are numbers here too, but no names.
        for (v, places) in found.values.iter().filter(|(v, _)| *v != Value::Null) {
            self.named.extend(places.iter().filter(plain).map(|(t, c)| (column(t, c), v.to_string())));
        }
    }

    fn feed(&mut self, p: &Project, table: &str, found: &Origins, about: impl Fn(&str) -> bool, measure: impl Fn(&str) -> bool, order: Option<&str>) {
        let raw = |t: &str| p.tables.get(t).is_some_and(|t| t.kind == Kind::Raw);
        for (column, places) in found.columns.iter().filter(|(c, _)| measure(c)) {
            for place in places {
                self.figures.entry(place.clone()).or_default().insert((table.into(), column.clone()));
            }
        }
        for (column, places) in &found.columns {
            for place in places.iter().filter(|(t, _)| raw(t)) {
                let fed = self.fed.entry(place.clone()).or_default();
                if p.traits.contains_key(column) {
                    *fed.traits.entry(column.clone()).or_default() |= places.len() == 1;
                    fed.more |= !about(column);
                }
                fed.measures |= measure(column);
                fed.order |= order == Some(column);
            }
        }
        for place in found.rows.iter().filter(|(t, _)| raw(t)) {
            self.fed.entry(place.clone()).or_default().more = true;
        }
    }

    /// What the files besides the queries say about single values.
    fn limits(&mut self, p: &Project) {
        let reports = p.reports.values().flat_map(|r| &r.filters);
        let plannings = p.plannings.values().flat_map(|l| &l.filters);
        let tiles = p.overviews.values().flat_map(|o| &o.tiles).flat_map(|t| &t.filters);
        let lines = p.structures.values().flat_map(|s| s.limits());
        for (of, _, limit) in reports.chain(plannings).chain(tiles).chain(lines).chain(p.rates.values().flat_map(|r| &r.only)) {
            match limit {
                Limit::Values(all) | Limit::Except(all) => self.named.extend(all.iter().map(|v| (meaning(p.base(of)), v.0.clone()))),
                Limit::Range(..) => drop(self.ranged.insert(p.base(of).into())),
                Limit::Period(_) => {}
            }
        }
        for c in p.reports.values().filter_map(|r| r.convert.as_ref()) {
            if let Some(r) = p.rates.get(&c.rates.0) {
                self.named.extend(c.to.iter().map(|t| (meaning(p.base(&r.of.0)), t.0.clone())));
            }
        }
        for (of, grant) in p.roles.values().flat_map(|r| &r.values) {
            if let Grant::These(all) = grant {
                self.named.extend(all.iter().map(|v| (meaning(p.base(of)), v.0.clone())));
            }
        }
        for (name, t) in &p.traits {
            if let Some(crate::allowed::Domain::Values(all)) = &t.allowed {
                self.named.extend(all.iter().map(|v| (meaning(name), v.to_string())));
            }
        }
        fn items(all: &[Item], out: &mut Vec<String>) {
            for i in all {
                match i {
                    Item::Value(v, _) => out.push(v.clone()),
                    Item::Node { items: below, .. } => items(below, out),
                }
            }
        }
        for h in p.hierarchies.values() {
            if let Source::Items(all) = &h.source {
                let mut found = Vec::new();
                items(all, &mut found);
                self.named.extend(found.into_iter().map(|v| (meaning(&h.of.0), v)));
            }
        }
    }

    /// Whether a rule for `name` is about this column: it is called so, or is all that this `Merkmal` comes from.
    fn means(&self, name: &str, table: &str, column: &str) -> bool {
        name == column || self.fed.get(&(table.into(), column.into())).is_some_and(|f| f.traits.get(name) == Some(&true))
    }

    /// A hidden `Kennzahl` that a column would give away: it is called so, is the same, or goes only into hidden ones.
    fn hides(&self, table: &str, name: &str) -> Option<&str> {
        // Also if the model leaves the column out.
        if let Some((h, _)) = self.hidden.get_key_value(name) {
            return Some(h);
        }
        let group = self.groups.of(&column(table, name));
        if let Some(h) = self.hidden.keys().find(|h| self.groups.of(&figure(h)) == group) {
            return Some(h);
        }
        let (mut seen, mut next) = (Places::new(), vec![(table.to_string(), name.to_string())]);
        while let Some(at) = next.pop() {
            next.extend(self.figures.get(&at).into_iter().flatten().filter(|f| seen.insert((*f).clone())).cloned());
        }
        let first = seen.iter().next()?;
        seen.iter().all(|f| self.hidden.contains_key(&f.1)).then_some(first.1.as_str()).and_then(|f| self.hidden.get_key_value(f)).map(|h| h.0.as_str())
    }

    /// Whether the model does something with a column for which it needs the true value.
    fn looks_into(&self, table: &str, column: &str) -> bool {
        self.inside.contains(&(table.into(), column.into()))
            || self.fed.get(&(table.into(), column.into())).is_some_and(|f| f.traits.iter().any(|(t, whole)| {
                *whole && (self.ranged.contains(t) || self.inside.iter().any(|(_, c)| c == t))
            }))
    }
}

/// Which columns hold values of the same kind, for finding somebody in all of them.
pub struct Same(Usage);

impl Same {
    pub fn of(p: &Project) -> Same {
        Same(Usage::of(p))
    }

    /// The group of a column of a table of the model.
    pub fn column(&self, table: &str, name: &str) -> String {
        self.0.groups.of(&column(table, name))
    }

    /// The group of a `Merkmal`.
    pub fn meaning(&self, p: &Project, name: &str) -> String {
        self.0.groups.of(&meaning(p.base(name)))
    }

    /// What columns and `Merkmale` of a group are called.
    pub fn names(&self, group: &str) -> BTreeSet<String> {
        let all = self.0.groups.0.keys().map(String::as_str).filter(|n| self.0.groups.of(n) == group).chain([group]);
        all.filter_map(|n| n.strip_prefix("merkmal ").or_else(|| Some(n.strip_prefix("feld ")?.split_once('.')?.1))).map(String::from).collect()
    }

    /// Whether a column of `Rohdaten` goes into a `Kennzahl`, or tells rows apart.
    pub fn is_needed(&self, table: &str, name: &str) -> bool {
        self.0.fed.get(&(table.into(), name.into())).is_some_and(|f| f.measures || f.order || f.more)
    }
}

/// The mistakes in `testdaten.yaml`.
pub fn check(p: &Project) -> Vec<Problem> {
    let (rules, mut out) = (&p.test_data, Vec::new());
    if *rules == TestRules::default() {
        return out;
    }
    let mut wrong = |line: usize, message: String| out.push(Problem { file: TestRules::FILE.into(), line, message });
    let usage = Usage::of(p);
    let raw = || p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw);
    let all: Vec<(&String, &Field)> = raw().flat_map(|(n, t)| t.fields.iter().map(move |f| (n, f))).collect();
    let suits = |f: &Field, g: Guard, table: &str| {
        (!g.suits(f.ty)).then(|| {
            let name = Guard::ALL.iter().find(|n| n.1 == g).map_or("", |n| n.0);
            let fits: Vec<_> = Guard::ALL.iter().filter(|n| n.1.suits(f.ty)).map(|n| n.0).collect();
            format!("'{name}' passt nicht zu '{}' in {table}, das ist vom Typ {}. Möglich sind: {}", f.name, f.ty.name(), fits.join(", "))
        })
    };
    let unknown = |name: &str| {
        let hint = hint(name, all.iter().map(|(_, f)| f.name.as_str()).chain(p.traits.keys().map(String::as_str)));
        format!("kein Feld der Rohdaten heißt '{name}', und aus keinem allein entsteht ein Merkmal, das so heißt{hint}")
    };
    for (name, line) in rules.share.iter().map(|s| (&s.0, s.2)).chain(rules.fields.iter().map(|f| (&f.0, f.2))) {
        if !all.iter().any(|(t, f)| usage.means(name, t, &f.name)) {
            wrong(line, unknown(name));
        }
    }
    for (name, guard, line) in &rules.fields {
        for (t, f) in all.iter().filter(|(t, f)| usage.means(name, t, &f.name)) {
            if let Some(m) = suits(f, *guard, t) {
                wrong(*line, m);
            }
        }
    }
    for t in &rules.tables {
        let Some((_, table)) = raw().find(|(n, _)| **n == t.name) else {
            wrong(t.line, format!("die Rohdaten '{}' gibt es nicht{}", t.name, hint(&t.name, raw().map(|r| r.0.as_str()))));
            continue;
        };
        for (name, guard, line) in &t.fields {
            match table.fields.iter().find(|f| f.name == *name) {
                Some(f) => suits(f, *guard, &t.name).into_iter().for_each(|m| wrong(*line, m)),
                None => wrong(*line, format!("{} hat kein Feld '{name}'{}", t.name, hint(name, table.fields.iter().map(|f| f.name.as_str())))),
            }
        }
    }
    out
}

/// A table on its way.
struct Part {
    name: String,
    /// Rows that the server has.
    all: usize,
    /// Those that come along.
    rows: Vec<Range<usize>>,
    count: usize,
    fields: Vec<(Field, Guard)>,
}

/// What leaves the server, and how it is protected.
pub struct Taken<'a> {
    db: &'a Database,
    secret: &'a str,
    usage: Usage,
    parts: Vec<Part>,
    hints: Vec<String>,
    limit: usize,
}

/// The secret of this project. It is made up when it is needed first.
pub fn secret(root: &Path) -> Result<String, String> {
    let dir = root.join("zugang");
    guarded(&dir, || {
        match std::fs::read_to_string(dir.join(SECRET)) {
            Ok(s) if s.trim().len() >= 32 => return Ok(s.trim().into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(format!("zugang/{SECRET} ist beschädigt. Ohne die Datei entsteht eine neue, und alle Werte werden anders ersetzt")),
            Err(e) => return Err(format!("zugang/{SECRET}: {e}")),
        }
        let new = random_text()?;
        write_private(&dir, SECRET, &new)?;
        Ok(new)
    })
}

/// Choose rows and how to protect them.
pub fn take<'a>(p: &Project, db: &'a Database, secret: &'a str) -> Result<Taken<'a>, String> {
    let (rules, usage) = (&p.test_data, Usage::of(p));
    let limit = rules.most.unwrap_or(USUAL);
    let (mut parts, mut hints) = (Vec::new(), Vec::new());
    let mut looked = BTreeMap::<String, Vec<&str>>::new();
    let mut secret_figures = BTreeMap::<String, Vec<String>>::new();
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
        let own = rules.tables.iter().find(|r| r.name == *name);
        let stored = stored(db, name);
        let all = stored.map_or(0, Stored::rows);
        let rows = match stored.filter(|_| !own.is_some_and(|r| r.without)) {
            Some(stored) => choose(name, stored, rules, &usage, secret, limit)?,
            None => Vec::new(),
        };
        let ruled: Vec<Option<Guard>> = t.fields.iter().map(|f| {
            own.and_then(|r| r.fields.iter().find(|r| r.0 == f.name))
                .or_else(|| rules.fields.iter().find(|r| r.0 == f.name))
                .or_else(|| rules.fields.iter().find(|r| usage.means(&r.0, name, &f.name))).map(|r| r.1)
        }).collect();
        // Only texts and numbers can be something else than their type says.
        let open: Vec<usize> = (0..t.fields.len()).filter(|i| ruled[*i].is_none() && matches!(t.fields[*i].ty, Type::TEXT | Type::INTEGER)).collect();
        let mut seen: Vec<Seen> = t.fields.iter().map(|_| Seen::default()).collect();
        if let Some(stored) = stored.filter(|_| !open.is_empty()) {
            let fields: Vec<Field> = open.iter().map(|i| t.fields[*i].clone()).collect();
            for piece in pieces(&rows) {
                let columns = read(stored, &fields, &piece)?;
                for (i, c) in open.iter().zip(&columns[1..]) {
                    c.iter().for_each(|c| (0..c.len()).for_each(|r| seen[*i].add(&c.get(r))));
                }
            }
        }
        let mut guard = |(i, f): (usize, &Field)| {
            let guard = ruled[i].unwrap_or_else(|| {
                let guard = usual(p, name, t.turn.as_ref().is_some_and(|t| t.field == f.name), f, &usage, &seen[i]);
                let Some(hidden) = usage.hides(name, &f.name).filter(|_| guard == Guard::Blur) else { return guard };
                secret_figures.entry(hidden.to_string()).or_default().push(format!("{name}.{}", f.name));
                Guard::Empty
            });
            (f.clone(), guard)
        };
        let fields: Vec<(Field, Guard)> = t.fields.iter().enumerate().map(&mut guard).collect();
        for (f, _) in fields.iter().filter(|(f, g)| *g == Guard::Replace && usage.looks_into(name, &f.name)) {
            looked.entry(f.name.clone()).or_default().push(name);
        }
        let count = rows.iter().map(Range::len).sum();
        if all > limit && count == limit && rules.share.is_empty() {
            hints.push(format!("Von {name} kommt nur jede {}. Zeile mit. Damit zusammenbleibt, was zusammengehört, nimm 'auswahl' in {}, etwa alle Zeilen von 10 % der Kunden",
                all.div_ceil(limit), TestRules::FILE));
        }
        parts.push(Part { name: name.clone(), all, rows, count, fields });
    }
    if parts.iter().all(|t| t.rows.is_empty()) {
        return Err("auf dem Server sind keine Rohdaten, aus denen Testdaten entstehen könnten".into());
    }
    for (figure, columns) in &secret_figures {
        hints.push(format!("{} kommt leer mit, weil die Rolle '{}' die Kennzahl '{figure}' verbirgt. Soll sie doch mitkommen, schreib in {} unter 'felder' \
            verfaelschen dazu", columns.join(", "), usage.hidden[figure], TestRules::FILE));
    }
    if !looked.is_empty() {
        let all: Vec<_> = looked.iter().map(|(f, tables)| format!("{f} ({})", tables.join(", "))).collect();
        hints.push(format!("Das Modell zerlegt oder vergleicht nach Größe oder Anfang: {}. Ersetzt passt das nicht mehr. Ist es nicht vertraulich, \
            dann hilft 'offen' in {}", all.join(", "), TestRules::FILE));
    }
    hints.extend(torn(&parts, &usage));
    hints.extend(apart(&parts, &usage));
    Ok(Taken { db, secret, usage, parts, hints, limit })
}

/// The rows of a table that a run has loaded.
fn stored<'a>(db: &'a Database, name: &str) -> Option<&'a Stored> {
    db.table(name).filter(|t| t.schema().index_of(DELIVERY).is_some())
}

/// Ranges of rows in parts that are not too large to have them at once.
fn pieces(rows: &[Range<usize>]) -> Vec<Vec<Range<usize>>> {
    let (mut out, mut room) = (Vec::<Vec<Range<usize>>>::new(), 0);
    for r in rows {
        let mut r = r.clone();
        while !r.is_empty() {
            if room == 0 {
                out.push(Vec::new());
                room = PIECE;
            }
            let end = r.end.min(r.start + room);
            room -= end - r.start;
            out.last_mut().expect("there is one").push(r.start..end);
            r.start = end;
        }
    }
    out
}

/// `Merkmale` that one table has as a whole and another puts together from parts that are replaced.
fn apart(parts: &[Part], usage: &Usage) -> Vec<String> {
    let replaced: BTreeSet<String> = parts.iter().filter(|p| p.count > 0)
        .flat_map(|p| p.fields.iter().filter(|f| f.1 == Guard::Replace).map(|f| usage.groups.of(&column(&p.name, &f.0.name)))).collect();
    let hit = |ways: &BTreeMap<String, Places>| ways.values().flatten().any(|(t, c)| replaced.contains(&usage.groups.of(&column(t, c))));
    usage.built.iter().filter(|(t, ways)| ways.len() + usize::from(usage.whole.contains(*t)) > 1 && hit(ways)).map(|(t, ways)| {
        let ways: Vec<_> = ways.keys().map(|w| format!("aus {w}")).chain(usage.whole.contains(t).then(|| "fertig aus den Rohdaten".into())).collect();
        format!("'{t}' entsteht einmal {}. Ersetzt passt das nicht mehr zusammen. Ist es nicht vertraulich, dann hilft 'offen' in {} für alle diese Felder",
            ways.join(" und einmal "), TestRules::FILE)
    }).collect()
}

/// `Merkmale` that come from several columns, of which only some are replaced.
fn torn(parts: &[Part], usage: &Usage) -> Vec<String> {
    let mut by: BTreeMap<&str, BTreeMap<Guard, String>> = BTreeMap::new();
    for part in parts.iter().filter(|p| p.count > 0) {
        for (f, guard) in &part.fields {
            let fed = usage.fed.get(&(part.name.clone(), f.name.clone()));
            for (t, _) in fed.iter().flat_map(|f| &f.traits).filter(|t| *t.1) {
                by.entry(t).or_default().entry(*guard).or_insert(format!("{}.{}", part.name, f.name));
            }
        }
    }
    by.into_iter().filter(|(_, g)| g.len() > 1).map(|(t, g)| {
        let ways: Vec<_> = g.iter().map(|(g, from)| format!("aus {from} {}", said(*g))).collect();
        format!("'{t}' kommt {}. Das passt nicht mehr zusammen. Schreib in {} unter 'felder' eine Zeile für '{t}'", ways.join(", "), TestRules::FILE)
    }).collect()
}

fn said(g: Guard) -> &'static str {
    match g {
        Guard::Replace => "ersetzt",
        Guard::Blur => "verfälscht",
        Guard::Year => "nur das Jahr",
        Guard::Empty => "geleert",
        Guard::Open => "unverändert",
    }
}

fn storage(e: jssdb_types::Error) -> String {
    e.to_string()
}

/// The rows that come along, in their order.
fn choose(name: &str, t: &Stored, rules: &TestRules, usage: &Usage, secret: &str, limit: usize) -> Result<Vec<Range<usize>>, String> {
    let columns: Vec<(usize, u32, Replacer)> = t.schema().fields.iter().enumerate().filter_map(|(i, f)| {
        rules.share.iter().find(|s| usage.means(&s.0, name, &f.name)).map(|s| (i, s.1, Replacer::group(secret, &format!("auswahl {}", s.0), [])))
    }).collect();
    let evenly = |n: usize| (0..limit.min(n)).map(move |i| if n <= limit { i } else { (i as u128 * n as u128 / limit as u128) as usize });
    if columns.is_empty() {
        return Ok(ranges(evenly(t.rows())));
    }
    let mut kept = Vec::new();
    let which: Vec<usize> = columns.iter().map(|c| c.0).collect();
    for from in (0..t.rows()).step_by(PIECE) {
        let piece = from..t.rows().min(from + PIECE);
        let read = t.read_rows(&which, std::slice::from_ref(&piece)).map_err(storage)?;
        // A row without a value belongs to none of those that are left out.
        let wanted = |r: usize| columns.iter().zip(&read).all(|((_, percent, replacer), c)| match c.get(r) {
            Value::Null => true,
            v => replacer.chosen(&v.to_string(), *percent),
        });
        kept.extend((0..piece.len()).filter(|r| wanted(*r)).map(|r| from + r));
    }
    Ok(ranges(evenly(kept.len()).map(|i| kept[i])))
}

/// The number of the delivery and the fields of the model. What the table lacks is `None`.
fn read(t: &Stored, fields: &[Field], rows: &[Range<usize>]) -> Result<Vec<Option<Column>>, String> {
    let at = |name: &str, ty: Type| t.schema().fields.iter().position(|f| f.name == name && Type::of(f) == ty);
    let places: Vec<Option<usize>> = [at(DELIVERY, Type::INTEGER)].into_iter().chain(fields.iter().map(|f| at(&f.name, f.ty))).collect();
    let there: Vec<usize> = places.iter().flatten().copied().collect();
    let mut columns = t.read_rows(&there, rows).map_err(storage)?.into_iter();
    Ok(places.iter().map(|p| p.and_then(|_| columns.next())).collect())
}

/// Days as systems write them, with the signs for the first of January in the same form.
fn day_in(text: &str) -> Option<(i64, String)> {
    let of = |y: &str, m: &str, d: &str| parse_date(&format!("{y}-{m}-{d}"));
    let digits = text.len() == 8 && text.bytes().all(|b| b.is_ascii_digit());
    if digits {
        return Some((of(&text[..4], &text[4..6], &text[6..])?, format!("{}0101", &text[..4])));
    }
    if text.is_ascii() && text.len() == 10 && &text[2..3] == "." && &text[5..6] == "." {
        return Some((of(&text[6..], &text[3..5], &text[..2])?, format!("01.01.{}", &text[6..])));
    }
    let day = parse_date(text).or_else(|| parse_timestamp(text).map(|t| t.div_euclid(MICROS_PER_DAY)))?;
    Some((day, format!("{}-01-01", &text[..4])))
}

/// Years, months, quarters, weeks and days of some calendar.
fn is_period(n: i64) -> bool {
    let year = |y: i64| (1900..=2100).contains(&y);
    n <= 366 || year(n) || year(n / 100) && (1..=53).contains(&(n % 100)) || year(n / 10) && (1..=4).contains(&(n % 10))
}

/// Whether a name says that something is a time.
fn timely(name: &str) -> bool {
    let long = ["jahr", "year", "monat", "month", "quartal", "quarter", "periode", "period", "woche", "week", "datum"];
    name.split('_').any(|w| ["tag", "day", "date", "zeit", "time"].contains(&w) || long.iter().any(|l| w.starts_with(l) || w.ends_with(l)))
}

/// Whether a name says that it is a birthday. That tells who somebody is, whatever the model does with it.
fn of_birth(name: &str) -> bool {
    name.contains("geburt") || name.contains("birth") || name.split('_').any(|w| ["geboren", "gebdat", "gbdat", "gebdatum", "gebtag"].contains(&w))
}

/// What all values of a column have in common.
struct Seen {
    any: bool,
    days: bool,
    periods: bool,
    /// So long that a day must be written with signs in it.
    long: bool,
}

impl Default for Seen {
    fn default() -> Seen {
        Seen { any: false, days: true, periods: true, long: true }
    }
}

impl Seen {
    fn add(&mut self, v: &Value) {
        let text = match v {
            // Most columns are no times, and then the rest need not be looked at.
            _ if self.any && !self.days && !self.periods => return,
            Value::Null => return,
            v => v.to_string(),
        };
        let text = text.trim();
        if text.bytes().all(|b| b == b'0') {
            return;
        }
        self.any = true;
        self.days &= day_in(text).is_some();
        self.periods &= text.parse().is_ok_and(is_period);
        self.long &= text.len() >= 10;
    }
}

/// What happens to a column of which the model says nothing. In doubt it is replaced.
fn usual(p: &Project, table: &str, turned: bool, f: &Field, usage: &Usage, seen: &Seen) -> Guard {
    let nothing = Fed::default();
    let fed = usage.fed.get(&(table.into(), f.name.clone())).unwrap_or(&nothing);
    // What only describes a thing, such as the day of birth of somebody, or is used nowhere.
    let born = of_birth(&f.name) || fed.traits.keys().any(|t| of_birth(t));
    let day = if !born && (fed.more || fed.measures || fed.order) { Guard::Open } else { Guard::Year };
    match (f.ty.ty, f.ty.meaning) {
        // The model says itself what stands there.
        _ if turned => Guard::Open,
        // Such as a disability, of which nobody here knows anything.
        (DataType::Bool, _) if !usage.fed.contains_key(&(table.into(), f.name.clone())) => Guard::Empty,
        (DataType::Bool, _) => Guard::Open,
        (DataType::Float64, _) | (_, Meaning::Decimal(_)) => Guard::Blur,
        (_, Meaning::Date | Meaning::Timestamp) => day,
        (DataType::Int64, _) if fed.traits.is_empty() && fed.measures => Guard::Blur,
        (DataType::Int64, _) if fed.traits.is_empty() && fed.order => Guard::Open,
        (ty, _) => {
            if !seen.any {
                return Guard::Replace;
            }
            let times = |t: &str| p.traits.get(t).is_some_and(|t| {
                matches!(t.allowed, Some(crate::allowed::Domain::Months | crate::allowed::Domain::Quarters)) || matches!(t.ty.meaning, Meaning::Date | Meaning::Timestamp)
            });
            let known = timely(&f.name) || fed.traits.keys().any(|t| timely(t) || times(t));
            // A number of eight digits can look like a day by chance, but not with signs between them.
            let written = ty == DataType::Utf8 && seen.long;
            if (known || written) && seen.days {
                return day;
            }
            if known && seen.periods { Guard::Open } else { Guard::Replace }
        }
    }
}

fn protect(v: Value, ty: Type, guard: Guard, r: &mut Replacer) -> Value {
    let new_year = |day: i64| {
        let new = format!("{:04}-01-01", civil(day).0);
        if Some(day) == parse_date(FOREVER) { Some(day) } else { parse_date(&new) }
    };
    match (guard, v) {
        (_, Value::Null) | (Guard::Empty, _) => Value::Null,
        (Guard::Open, v) => v,
        (Guard::Replace, Value::Utf8(t)) => Value::Utf8(r.text(&t)),
        (Guard::Replace, Value::Int64(n)) if ty == Type::INTEGER => Value::Int64(r.number(n)),
        (Guard::Blur, Value::Int64(n)) => match ty.meaning {
            Meaning::Plain => Value::Int64(r.blur_whole(n, 0)),
            Meaning::Decimal(scale) => Value::Int64(r.blur_whole(n, scale)),
            _ => Value::Null,
        },
        (Guard::Blur, Value::Float64(n)) => Value::Float64(r.blur(n, &n.abs().to_string())),
        (Guard::Year, Value::Int64(n)) => {
            let new = match ty.meaning {
                Meaning::Date => new_year(n),
                Meaning::Timestamp => new_year(n.div_euclid(MICROS_PER_DAY)).map(|d| d * MICROS_PER_DAY),
                _ => day_in(&n.to_string()).and_then(|(day, new)| if format_date(day) == FOREVER { Some(n) } else { new.parse().ok() }),
            };
            new.map_or(Value::Null, Value::Int64)
        }
        (Guard::Year, Value::Utf8(t)) => match day_in(t.trim()) {
            Some((day, _)) if format_date(day) == FOREVER => Value::Utf8(t),
            Some((_, new)) => Value::Utf8(new),
            None => Value::Null,
        },
        // No combination that `check` lets through. Nothing is better than too much.
        _ => Value::Null,
    }
}

impl Taken<'_> {
    pub fn rows(&self) -> usize {
        self.parts.iter().map(|p| p.count).sum()
    }

    /// How each column is protected, for people. The same until the model or the kind of data changes.
    fn guards(&self) -> Vec<(String, String)> {
        self.parts.iter().map(|part| {
            let mut out = String::new();
            for g in Guard::ALL.map(|g| g.1) {
                let names: Vec<_> = part.fields.iter().filter(|f| f.1 == g).map(|f| f.0.name.as_str()).collect();
                if !names.is_empty() {
                    let _ = writeln!(out, "    {}: {}", said(g), names.join(", "));
                }
            }
            (part.name.clone(), out)
        }).collect()
    }

    /// Tells whether data would be protected in the same way as in a preview.
    pub fn print(&self, p: &Project) -> String {
        let mut named: Vec<_> = self.usage.named.iter().map(|(of, v)| (self.usage.groups.of(of), v)).collect();
        named.sort();
        named.dedup();
        // Also tables of which nothing came. Nobody has looked at what would come now.
        let tables: Vec<_> = self.parts.iter().map(|p| (p.count > 0, p.fields.iter().map(|f| self.usage.groups.of(&column(&p.name, &f.0.name))).collect::<Vec<_>>())).collect();
        let share: Vec<_> = p.test_data.share.iter().map(|s| (&s.0, s.1)).collect();
        checksum(format!("{:?}", (self.guards(), p.test_data.most, share, tables, named)).as_bytes())[..16].into()
    }

    pub fn describe(&self) -> String {
        let mut out = String::new();
        for (part, (name, guards)) in self.parts.iter().zip(self.guards()) {
            let _ = writeln!(out, "  {name}: {} von {} Zeilen", part.count, part.all);
            if part.count > 0 {
                out += &guards;
            }
        }
        for h in &self.hints {
            let _ = writeln!(out, "Hinweis: {h}");
        }
        out
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The data, protected. Not more than one table is there twice at any time.
    pub fn to_json(&self) -> Result<String, String> {
        let mut kept: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (of, v) in &self.usage.named {
            kept.entry(self.usage.groups.of(of)).or_default().push(v.clone());
        }
        let mut out = String::from("{\"tabellen\":[");
        for (i, part) in self.parts.iter().enumerate() {
            let head: Vec<Json> = part.fields.iter().map(|(f, _)| json!([f.name, f.ty.name()])).collect();
            let _ = write!(out, "{}{{\"name\":{},\"felder\":{},\"zeilen\":[", if i == 0 { "" } else { "," }, json!(part.name), json!(head));
            for (i, row) in self.protected(part, &kept)?.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out += &row;
            }
            out += "]}";
        }
        out += "]}";
        Ok(out)
    }

    /// The rows of a table. Within a delivery their order is secret, because lists are often sorted by
    /// what is replaced in them.
    fn protected(&self, part: &Part, kept: &BTreeMap<String, Vec<String>>) -> Result<Vec<String>, String> {
        let Some(stored) = stored(self.db, &part.name) else { return Ok(Vec::new()) };
        let order = Replacer::group(self.secret, &format!("zeilen {}", part.name), []);
        let fields: Vec<Field> = part.fields.iter().map(|f| f.0.clone()).collect();
        let mut replacers: Vec<Replacer> = fields.iter().map(|f| {
            let group = self.usage.groups.of(&column(&part.name, &f.name));
            Replacer::group(self.secret, &group, kept.get(&group).into_iter().flatten().cloned())
        }).collect();
        let mut rows: Vec<(i64, u128, String)> = Vec::with_capacity(part.count);
        for piece in pieces(&part.rows) {
            let columns = read(stored, &fields, &piece)?;
            for (at, row) in piece.iter().cloned().flatten().enumerate() {
                let value = |c: &Option<Column>| c.as_ref().map_or(Value::Null, |c| c.get(at));
                let Value::Int64(delivery) = value(&columns[0]) else { return Err(format!("in {} fehlt die Nummer einer Lieferung", part.name)) };
                let mut text = format!("[{delivery}");
                for (((f, guard), c), r) in part.fields.iter().zip(&columns[1..]).zip(&mut replacers) {
                    let _ = write!(text, ",{}", match protect(value(c), f.ty, *guard, r) {
                        Value::Null => Json::Null,
                        Value::Bool(b) => json!(b),
                        Value::Int64(n) => json!(n),
                        Value::Float64(n) => json!(n),
                        Value::Utf8(s) => json!(s),
                    });
                }
                text.push(']');
                rows.push((delivery, order.place(row), text));
            }
        }
        rows.sort_unstable();
        Ok(rows.into_iter().map(|r| r.2).collect())
    }
}

/// Tables by name, and what is worth a warning.
type Received = (Vec<(String, Stored)>, Vec<String>);

/// What came from a server, as tables of this model, and what does not fit to it.
pub fn received(p: &Project, answer: &str) -> Result<Received, String> {
    let wrong = || "die Antwort des Servers ist nicht zu verstehen. Läuft dort eine andere Version von JSSDB?".to_string();
    let mut answer: Json = serde_json::from_str(answer).map_err(|_| wrong())?;
    let Some(Json::Array(tables)) = answer.get_mut("tabellen").map(Json::take) else { return Err(wrong()) };
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    for mut t in tables {
        let name = t["name"].as_str().ok_or_else(wrong)?.to_string();
        let sent: Vec<(String, Type)> = t["felder"].as_array().ok_or_else(wrong)?.iter()
            .map(|f| Some((f[0].as_str()?.to_string(), Type::parse(f[1].as_str()?)?))).collect::<Option<_>>().ok_or_else(wrong)?;
        let Json::Array(rows) = t["zeilen"].take() else { return Err(wrong()) };
        let Some((table, fields)) = p.tables.get(&name).filter(|t| t.kind == Kind::Raw).and_then(|t| Some((t, table_schema(p, t)?))) else {
            notes.push(format!("{name} gibt es hier nicht als Rohdaten und bleibt weg"));
            continue;
        };
        let places: Vec<Option<usize>> = table.fields.iter().map(|f| sent.iter().position(|s| s.0 == f.name && s.1 == f.ty)).collect();
        let lacks: Vec<&str> = table.fields.iter().zip(&places).filter(|(_, p)| p.is_none()).map(|(f, _)| f.name.as_str()).collect();
        if !lacks.is_empty() {
            notes.push(format!("{name}: {} ist leer, denn auf dem Server gibt es das nicht oder mit einem anderen Typ", lacks.join(", ")));
        }
        let mut own = Vec::with_capacity(rows.len());
        for r in &rows {
            let r = r.as_array().filter(|r| r.len() == sent.len() + 1).ok_or_else(wrong)?;
            let delivery = r[0].as_i64().ok_or_else(wrong)?;
            let mut row = vec![Value::Int64(delivery), Value::Utf8(format!("testdaten:{delivery}"))];
            for (f, at) in table.fields.iter().zip(&places) {
                row.push(match (at.map(|i| &r[i + 1]), f.ty.ty) {
                    (None | Some(Json::Null), _) => Value::Null,
                    (Some(Json::Bool(b)), DataType::Bool) => Value::Bool(*b),
                    (Some(Json::String(s)), DataType::Utf8) => Value::Utf8(s.clone()),
                    (Some(v), DataType::Int64) => Value::Int64(v.as_i64().ok_or_else(wrong)?),
                    (Some(v), DataType::Float64) => Value::Float64(v.as_f64().ok_or_else(wrong)?),
                    _ => return Err(wrong()),
                });
            }
            own.push(row);
        }
        debug_assert_eq!(fields[1].name, CHECKSUM);
        out.push((name, Stored::from_rows(fields, &own).map_err(storage)?));
    }
    for (name, t) in p.tables.iter().filter(|(n, t)| t.kind == Kind::Raw && !out.iter().any(|o| o.0 == **n)) {
        let from = t.origin.as_ref().map_or(t.file.clone(), |o| format!("der Quelle '{}'", o.source));
        notes.push(format!("{name} hat der Server nicht. Die Tabelle lädt weiter aus {from}"));
    }
    Ok((out, notes))
}
