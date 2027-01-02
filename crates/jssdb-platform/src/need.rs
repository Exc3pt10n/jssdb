//! From what somebody wants to see to what the model has for it: what is there, what the model can be
//! extended by, and what is really missing. An assistant with a small language model overlooks what
//! nobody points at, so the search happens here.

use crate::meaning;
use crate::model::{Kind, Project, Report, Table, Type, similar};
use crate::source::{find, lines};
use crate::suggest::{guess, is_figure, name_of};
use crate::uses::{Part, Uses, What};
use crate::yaml::quote;
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// Larger files are not read only for their headings.
const MOST: u64 = 20_000_000;

/// From here on a word fits well enough to look no further.
const SIMILAR: u8 = 3;

/// Something that fits a wanted word.
#[derive(Clone, Debug, PartialEq)]
enum Found {
    Trait(String),
    Figure(String),
    /// A figure that a report computes.
    Computed { report: String, name: String },
    /// A column of `Rohdaten` that goes no further.
    Raw { table: String, field: String },
    /// A part of the time that follows from a `Merkmal`, but is none yet.
    Time { part: &'static str, of: String },
    /// A column of a delivered file that the model does not read.
    Heading { table: String, file: String, heading: String, ty: Type },
}

/// How well a word fits a name with its other texts: 0 not at all, 1 another word for it, 5 exactly.
fn fit(word: &str, name: &str, label: &str, about: &str) -> u8 {
    let w = name_of(word);
    let names = [name.to_string(), name_of(label)];
    let within = |text: &str| format!("_{}_", long_name(text)).contains(&format!("_{w}_"));
    if names.contains(&w) {
        5
    } else if !about.is_empty() && w.len() >= 3 && within(about) {
        4
    } else if names.iter().any(|n| meaning::similar(&w, n)) || w.len() >= 3 && [name, label].iter().any(|n| within(n)) {
        SIMILAR
    } else {
        // What a German word is stands at its end: a "Mengeneinheit" is an "Einheit".
        let is_one = |n: &String| w.len() >= 5 && n.split('_').any(|p| p.ends_with(&w));
        // Of longer words only, because short ones are all alike.
        let slip = |n: &String| w.len() >= 5 && similar(&w, [n.as_str()]).is_some() && w.chars().next() == n.chars().next();
        match () {
            _ if names.iter().any(|n| is_one(n) || slip(n)) => 2,
            _ => u8::from(names.iter().any(|n| meaning::same_sense(&w, n))),
        }
    }
}

/// As `name_of`, but of a text of any length.
fn long_name(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(name_of).collect::<Vec<_>>().join("_")
}

/// Headings of the delivered files that no field reads, with the type of what stands below them.
fn unread(p: &Project) -> Vec<Found> {
    let mut out = Vec::new();
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw && t.origin.is_none()) {
        // The latest one looks as those to come.
        let Some(file) = find(&p.root, &t.file).ok().and_then(|mut f| f.pop()) else { continue };
        let path = p.root.join(&file.name);
        if std::fs::metadata(&path).map_or(true, |m| m.len() > MOST) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Ok((records, format)) = lines(&file.name, &bytes, &t.part, &t.format) else { continue };
        let Some(head) = records.first() else { continue };
        for (i, h) in head.values.iter().enumerate().filter(|(_, h)| !h.trim().is_empty() && !reads(t, h)) {
            let values: Vec<&str> = records[1..].iter().filter_map(|r| r.values.get(i)).map(String::as_str).filter(|v| !v.trim().is_empty()).collect();
            let ty = guess(&values, &format);
            out.push(Found::Heading { table: name.clone(), file: file.name.clone(), heading: h.trim().into(), ty });
        }
    }
    out
}

/// Whether a table has a field for a heading.
pub fn reads(t: &Table, heading: &str) -> bool {
    t.fields.iter().any(|f| !f.from_name && f.heading.trim() == heading.trim()) || t.turn.as_ref().is_some_and(|t| t.columns.iter().any(|c| c.0.trim() == heading.trim()))
}

struct Search<'a> {
    p: &'a Project,
    uses: Uses<'a>,
    headings: Vec<Found>,
}

impl Search<'_> {
    /// What a word can mean, the best only.
    fn find(&self, word: &str) -> Vec<Found> {
        let p = self.p;
        let mut all: Vec<(u8, Found)> = Vec::new();
        for (name, t) in &p.traits {
            all.push((fit(word, name, &t.label, &t.about), Found::Trait(name.clone())));
        }
        for v in p.views.keys() {
            for f in p.view_measures(v) {
                all.push((fit(word, &f.name, &f.label, &f.about), Found::Figure(f.name.clone())));
            }
        }
        for t in p.tables.values().filter(|t| t.kind != Kind::Raw) {
            all.extend(t.fields.iter().map(|f| (fit(word, &f.name, &f.label, &f.about), Found::Figure(f.name.clone()))));
        }
        for (report, r) in &p.reports {
            all.extend(r.computed.iter().map(|c| (fit(word, &c.name, &c.label, ""), Found::Computed { report: report.clone(), name: c.name.clone() })));
        }
        for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
            for f in &t.fields {
                let n = fit(word, &f.name, &f.heading, &f.about);
                if n == 0 || n == 2 {
                    continue;
                }
                let further = self.further(name, &f.name);
                // A month is not the day that it was made of.
                let same = |found: &Found| match found {
                    Found::Trait(n) => p.traits.get(n).is_none_or(|t| t.ty == f.ty),
                    _ => true,
                };
                if !further.iter().any(same) {
                    all.push((n, Found::Raw { table: name.clone(), field: f.name.clone() }));
                }
                all.extend(further.into_iter().map(|f| (n, f)));
            }
        }
        for h in &self.headings {
            if let Found::Heading { heading, .. } = h {
                all.push((fit(word, &name_of(heading), heading, ""), h.clone()));
            }
        }
        // A quarter can be computed from a month.
        if all.iter().all(|a| a.0 < SIMILAR) && let Some((part, of)) = p.follows_from(&name_of(word)) {
            return vec![Found::Time { part, of: of.into() }];
        }
        let usable = |f: &Found| matches!(f, Found::Trait(_) | Found::Figure(_) | Found::Computed { .. });
        let best = |usable_only: bool| all.iter().filter(|(n, f)| *n > 0 && (!usable_only || usable(f))).map(|a| a.0).max();
        // What is there already comes first, unless something else fits clearly better.
        let Some(best) = best(true).filter(|n| *n >= SIMILAR).or(best(false)) else { return Vec::new() };
        let mut out: Vec<Found> = Vec::new();
        let exact_elsewhere = best < 5 && all.iter().any(|(n, f)| *n == 5 && !usable(f));
        for (_, f) in all.into_iter().filter(|(n, f)| *n == best || exact_elsewhere && *n == 5 && !usable(f)) {
            if !out.contains(&f) {
                out.push(f);
            }
        }
        out
    }

    /// Whether something fits only because the word means the same.
    fn is_other_word(&self, word: &str, f: &Found) -> bool {
        let p = self.p;
        let texts: Vec<(&str, &str, &str)> = match f {
            Found::Trait(n) => p.traits.get(n).map(|t| (n.as_str(), t.label.as_str(), t.about.as_str())).into_iter().collect(),
            Found::Figure(n) => {
                let views: Vec<_> = p.views.values().filter_map(|v| v.query.as_ref()).flat_map(|q| &q.measures).collect();
                p.tables.values().flat_map(|t| &t.fields).chain(views).filter(|c| c.name == *n).map(|c| (n.as_str(), c.label.as_str(), c.about.as_str())).collect()
            }
            Found::Computed { report, name } => p.reports[report].computed.iter().filter(|c| c.name == *name).map(|c| (name.as_str(), c.label.as_str(), "")).collect(),
            _ => Vec::new(),
        };
        !texts.is_empty() && texts.iter().all(|(n, l, a)| fit(word, n, l, a) == 1)
    }

    /// Names that begin or end like a word that nothing fits, for somebody who knows what is meant.
    fn near(&self, word: &str) -> Vec<&str> {
        let w = name_of(word);
        let same = |a: &mut dyn Iterator<Item = (char, char)>| a.take_while(|(a, b)| a == b).count();
        let close = |n: &str| same(&mut w.chars().zip(n.chars())).max(same(&mut w.chars().rev().zip(n.chars().rev())));
        let figures = self.p.tables.values().filter(|t| t.kind != Kind::Raw).flat_map(|t| &t.fields).map(|f| f.name.as_str());
        let names: BTreeSet<&str> = self.p.traits.keys().map(String::as_str).chain(figures).collect();
        let mut out: Vec<_> = names.into_iter().map(|n| (close(n), n)).filter(|(c, _)| *c >= 5).collect();
        out.sort_by_key(|n| std::cmp::Reverse(n.0));
        out.into_iter().take(5).map(|n| n.1).collect()
    }

    /// What a column of `Rohdaten` becomes.
    fn further(&self, table: &str, field: &str) -> Vec<Found> {
        let mut out = Vec::new();
        for by in self.uses.columns_from(&Part::column(What::Table, table, field)) {
            let (Some(c), Some(t)) = (&by.column, self.p.tables.get(&by.name)) else { continue };
            let found = if t.fields.iter().any(|f| f.name == *c) { Found::Figure(c.clone()) } else { Found::Trait(c.clone()) };
            if !out.contains(&found) {
                out.push(found);
            }
        }
        out
    }

    fn has(&self, view: &str, f: &Found) -> bool {
        let c = self.p.view_columns(view);
        match f {
            Found::Trait(t) => c.traits.contains(t),
            Found::Figure(m) => c.measures.contains(m),
            Found::Computed { report, .. } => self.p.reports.get(report).is_some_and(|r| r.view.0 == view),
            _ => false,
        }
    }

    /// The stored tables with a figure or `Merkmal` of their own.
    fn holders(&self, f: &Found) -> Vec<(&String, &Table)> {
        let own = |t: &Table| match f {
            Found::Trait(n) => t.key.iter().chain(&t.attributes).any(|(c, _)| c == n),
            Found::Figure(n) => t.fields.iter().any(|c| c.name == *n),
            _ => false,
        };
        self.p.tables.iter().filter(|(_, t)| t.kind != Kind::Raw && own(t)).collect()
    }

    fn describe(&self, f: &Found) -> String {
        let p = self.p;
        let within = |all: Vec<(&String, &Table)>| match all.len() {
            0 => String::new(),
            _ => format!(" in {}", all.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")),
        };
        match f {
            Found::Trait(n) => {
                let t = &p.traits[n];
                let how = match (&t.derived, &t.attribute) {
                    (Some(d), _) => format!(", folgt aus '{}'", d.of.0),
                    (_, Some(a)) => format!(", '{}' von '{}'", a.field.0, a.of.0),
                    _ => within(self.holders(f)),
                };
                format!("Merkmal '{n}'{how}{}", if t.about.is_empty() { String::new() } else { format!(". {}", t.about) })
            }
            Found::Figure(n) => {
                let about = self.holders(f).iter().flat_map(|(_, t)| &t.fields).find(|c| c.name == *n && !c.about.is_empty()).map_or(String::new(), |c| format!(". {}", c.about));
                format!("Kennzahl '{n}'{}{about}", within(self.holders(f)))
            }
            Found::Computed { report, name } => format!("'{name}', berechnet im Bericht '{report}' (berichte/{report}.yaml). Dieselbe Formel geht in jedem Bericht auf '{}'", p.reports[report].view.0),
            Found::Raw { table, field } => format!("Spalte '{field}' der Rohdaten '{table}', {}", if self.further(table, field).is_empty() { "geht bisher nicht weiter" } else { "steht so in keiner Tabelle dahinter" }),
            Found::Time { part, of } => format!("'{part}' folgt aus dem Merkmal '{of}'"),
            Found::Heading { file, heading, .. } => format!("Spalte \"{heading}\" in {file}, wird bisher nicht gelesen"),
        }
    }

    /// Steps that bring a column of `Rohdaten` into the tables behind it.
    fn carry_on(&self, raw: &str, field: &str, ty: Type) -> Vec<String> {
        let p = self.p;
        let Some((name, t)) = p.tables.iter().find(|(n, t)| t.kind != Kind::Raw && self.uses.tables_of(n).contains(&raw)) else {
            return vec![format!("'{raw}' füllt noch keine Tabelle. Leg eine mit einer Umrechnung an")];
        };
        let mut out = Vec::new();
        // A name must mean the same everywhere.
        let figure = is_figure(field, ty) && !p.traits.contains_key(field);
        if figure {
            out.push(format!("tabellen/{name}.yaml, unter 'kennzahlen': {field}: {{typ: {}}}", quote(&ty.name())));
        } else {
            if !p.traits.contains_key(field) {
                out.push(format!("merkmale/{field}.yaml anlegen: merkmal: {field}, typ: {}, bezeichnung", ty.name()));
            }
            let key = crate::catalog::names(&t.key);
            out.push(match t.kind {
                Kind::State => format!("tabellen/{name}.yaml: '{field}' in 'felder', wenn es zu jedem Schlüssel ({key}) nur einen Wert gibt, sonst in 'schluessel'"),
                _ => format!("tabellen/{name}.yaml: '{field}' in 'merkmale'"),
            });
        }
        out.push(format!("{}: '{field}' mit ausgeben", t.sql.0));
        if let [(k, _)] = &t.key[..] && !figure && p.traits.get(k).is_some_and(|k| k.master.as_ref().is_some_and(|m| m.0 == *name)) {
            out.push(format!("Danach kennt es jeder Bericht mit '{k}'"));
        }
        out
    }

    fn steps(&self, f: &Found) -> Vec<String> {
        match f {
            Found::Raw { table, field } => {
                let ty = self.p.tables[table].fields.iter().find(|c| c.name == *field).map_or(Type::TEXT, |c| c.ty);
                self.carry_on(table, field, ty)
            }
            Found::Heading { table, heading, ty, .. } => {
                let mut field = name_of(heading);
                if self.p.tables[table].fields.iter().any(|f| f.name == field) {
                    field += "_2";
                }
                let mut out = vec![format!(
                    "tabellen/{table}.yaml, unter 'felder': {field}: {{typ: {}, spalte: {}}}. In Lieferungen, die nur noch in der Datenbank stehen, bleibt die Spalte leer",
                    quote(&ty.name()), quote(heading))];
                out.extend(self.carry_on(table, &field, *ty));
                out
            }
            Found::Time { part, of } => vec![
                format!("merkmale/{part}.yaml anlegen: merkmal: {part}, zeit: {{aus: {of}, teil: {part}}}"),
                format!("Danach kennt es jeder Bericht mit '{of}'"),
            ],
            _ => Vec::new(),
        }
    }

    /// How a view can get something that the model has elsewhere.
    fn bridge(&self, view: &str, f: &Found, wanted: &[&Found]) -> Vec<String> {
        let p = self.p;
        let columns = p.view_columns(view);
        let mut out = Vec::new();
        for (name, t) in self.holders(f) {
            if let [(k, _)] = &t.key[..] && matches!(f, Found::Trait(n) if n != k) && columns.traits.contains(k) && p.traits[k].master.is_none() {
                out.push(format!("merkmale/{k}.yaml: 'stammdaten: {name}' ergänzen. Dann kennt es jeder Bericht mit '{k}'"));
                continue;
            }
            // A Merkmal alone adds rows without any figure of the view.
            if !matches!(f, Found::Figure(_)) || p.views[view].query.is_some() {
                continue;
            }
            // The master data count for the new rows, too.
            let mut own = p.clone();
            own.views.insert(view.into(), crate::model::View { tables: vec![(name.clone(), 1)], query: None, line: 1 });
            let there = own.view_columns(view).traits;
            let shared: Vec<&str> = there.iter().filter(|t| columns.traits.contains(t)).map(String::as_str).collect();
            let lacks: Vec<&str> = wanted.iter().filter_map(|w| if let Found::Trait(n) = w { Some(n.as_str()) } else { None }).filter(|n| !there.iter().any(|t| t == n)).collect();
            let twice: Vec<&str> = t.fields.iter().map(|f| f.name.as_str()).filter(|m| columns.measures.iter().any(|c| c == m)).collect();
            if shared.is_empty() {
                out.push(format!("Tabelle '{name}' hat kein Merkmal mit der Sicht gemeinsam, beides lässt sich nicht verbinden"));
                continue;
            }
            let mut step = format!("sichten/{view}.yaml: '{name}' bei 'vereint' ergänzen. Gemeinsam sind: {}", shared.join(", "));
            if !lacks.is_empty() {
                let _ = write!(step, ". Leer bliebe dort: {}", lacks.join(", "));
            }
            if !twice.is_empty() {
                let _ = write!(step, ". Vorsicht, beide haben {}, das würde zusammengezählt", twice.join(", "));
            }
            out.push(step);
        }
        out
    }
}

/// Whether a report shows something, at least after its readers have laid it out anew.
fn shows(r: &Report, f: &Found) -> bool {
    let named = |all: &[(String, usize)], n: &str| all.iter().any(|(t, _)| t == n);
    match f {
        Found::Trait(n) => named(&r.rows, n) || named(&r.more, n) || named(&r.documents, n) || r.column.as_ref().is_some_and(|c| c.0 == *n),
        Found::Figure(n) => named(&r.measures, n),
        Found::Computed { name, .. } => r.computed.iter().any(|c| c.name == *name),
        _ => false,
    }
}

/// The parts of a list with commas.
pub fn words(list: &str) -> Vec<String> {
    list.split([',', ';']).map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect()
}

/// What a model has already for names that are new, one line for each that may be there under another one.
pub fn known_before(p: &Project, new: &[(String, String)]) -> Vec<String> {
    let s = Search { p, uses: Uses::of(p), headings: Vec::new() };
    let mut out = Vec::new();
    for (name, label) in new {
        // What the name says itself comes first, and nearly equal names are asked for elsewhere.
        let found = [name, label].iter().filter(|w| !w.is_empty()).flat_map(|w| s.find(w).into_iter().map(move |f| (*w, f)))
            .find(|(w, f)| match f {
                Found::Trait(n) => s.is_other_word(w, f) || p.traits.get(n).is_some_and(|t| fit(w, n, &t.label, &t.about) >= 4),
                Found::Figure(n) => s.is_other_word(w, f) || p.tables.values().flat_map(|t| &t.fields).any(|c| c.name == *n && fit(w, n, &c.label, &c.about) >= 4),
                _ => false,
            });
        if let Some((_, f)) = found {
            out.push(format!("Meint '{name}' dasselbe wie {}? Dann nimm den Namen, den es schon gibt, damit Berichte beides verbinden", s.describe(&f)));
        }
    }
    out
}

/// What the model has for the wanted words. Files are looked at only if the caller may see them.
pub fn search(p: &Project, words: &[String], files: bool) -> String {
    let s = Search { p, uses: Uses::of(p), headings: if files { unread(p) } else { Vec::new() } };
    let found: Vec<(&str, Vec<Found>)> = words.iter().map(|w| (w.as_str(), s.find(w))).collect();
    let usable = |f: &Found| matches!(f, Found::Trait(_) | Found::Figure(_) | Found::Computed { .. });
    let mut o = String::new();
    let mut section = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            let _ = writeln!(o, "{title}:\n{}", lines.join("\n"));
        }
    };
    let (mut there, mut extend, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for (word, all) in &found {
        for f in all.iter().filter(|f| usable(f)) {
            let other = if s.is_other_word(word, f) { ". Heißt hier anders, prüf, ob es dasselbe meint" } else { "" };
            there.push(format!("  {word}: {}{other}", s.describe(f)));
        }
        for f in all.iter().filter(|f| !usable(f)) {
            extend.push(format!("  {word}: {}", s.describe(f)));
            extend.extend(s.steps(f).iter().enumerate().map(|(i, step)| format!("    {}. {step}", i + 1)));
        }
        if all.is_empty() {
            let near = s.near(word);
            let near = if near.is_empty() { String::new() } else { format!(". Ähnlich heißen: {}", near.join(", ")) };
            missing.push(format!("  {word}{near}"));
        }
    }
    section("Schon da", there);
    section("Lässt sich ergänzen, ohne neue Tabellen", extend);
    if !missing.is_empty() {
        let bases: BTreeSet<&str> = p.tables.values().filter(|t| t.file.is_empty()).filter_map(|t| t.origin.as_ref()).map(|o| o.source.as_str()).collect();
        let mut hint = String::from("  Vielleicht heißt es im Modell anders (jssdb app katalog PROJEKT). Dann schreib das Wort dort in die 'beschreibung', damit die Suche es künftig findet. Sonst lässt es sich in 'berechnet' eines Berichts rechnen, oder es braucht \
                                     eine neue Datei: jssdb app vorschlag PROJEKT DATEI");
        if !bases.is_empty() {
            let _ = write!(hint, ". Oder die Abfrage der Datenbank {} liefert es noch nicht mit", bases.into_iter().collect::<Vec<_>>().join(", "));
        }
        missing.push(hint);
    }
    section("Fehlt", missing);

    // Which view has the most of what can be shown.
    let wanted: Vec<(&str, Vec<&Found>)> = found.iter().map(|(w, all)| (*w, all.iter().filter(|f| usable(f)).collect::<Vec<_>>())).filter(|w: &(&str, Vec<_>)| !w.1.is_empty()).collect();
    let has = |v: &str| wanted.iter().filter(|(_, all)| all.iter().any(|f| s.has(v, f))).count();
    let shown = |r: &Report| wanted.iter().filter(|(_, all)| all.iter().any(|f| shows(r, f))).count();
    let used = |v: &str| p.reports.values().filter(|r| r.view.0 == v).map(shown).max().unwrap_or(0);
    // The more a view tells apart, the more a report can be extended later.
    let wide = |v: &str| p.view_columns(v).traits.len();
    let best = p.views.keys().map(|v| ((has(v), used(v), wide(v)), v)).filter(|b| b.0.0 > 0).max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(a.1)));
    if let Some(((n, ..), view)) = best {
        let mut lines = vec![if n == wanted.len() {
            format!("  Sicht '{view}' hat alles, was schon da ist")
        } else {
            format!("  Sicht '{view}' hat am meisten davon")
        }];
        let all: Vec<&Found> = wanted.iter().flat_map(|w| w.1.iter().copied()).collect();
        for (word, options) in wanted.iter().filter(|(_, all)| !all.iter().any(|f| s.has(view, f))) {
            let steps: Vec<String> = options.iter().flat_map(|f| s.bridge(view, f, &all)).collect();
            if steps.is_empty() {
                lines.push(format!("  {word} fehlt dort. Das Modell hat es nur an anderer Stelle"));
            }
            lines.extend(steps.into_iter().map(|step| format!("  {word} fehlt dort. {step}")));
        }
        let mut reports: Vec<_> = p.reports.iter().map(|(name, r)| (shown(r), name)).filter(|r| r.0 > 0).collect();
        reports.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        for (n, name) in reports.iter().take(3).filter(|r| r.0 == reports[0].0) {
            lines.push(if *n == wanted.len() && wanted.len() == words.len() {
                format!("  Der Bericht '{name}' zeigt das schon alles (berichte/{name}.yaml)")
            } else {
                format!("  Der Bericht '{name}' zeigt {n} von {} schon (berichte/{name}.yaml)", words.len())
            });
        }
        section("Grundlage für einen Bericht", lines);
    }
    if !files && found.iter().any(|f| f.1.is_empty()) {
        o.push_str("Ob eine gelieferte Datei mehr enthält, als das Modell liest, zeigt nur: jssdb app suche PROJEKT WORT WORT\n");
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_fit_names_and_texts() {
        for (word, want) in [("Umsatz", 5), ("umsatz_netto", 5), ("Einnahmen", 1), ("Erlös", 4), ("netto", 3), ("Umsatz-Netto", 5), ("umsatz_neto", 2), ("Menge", 0)] {
            assert_eq!(fit(word, "umsatz_netto", "Umsatz", "Ohne Steuer, auch Erlös genannt"), want, "{word}");
        }
        assert_eq!(fit("Kunden-Nr", "kunde", "Kunde", ""), SIMILAR);
    }
}
