//! What a model already has, so that people and assistants extend it instead of building it twice.

use crate::access::EVERYTHING;
use crate::model::{Field, Fold, Kind, Project, Source, Table, Total};
use crate::ship::Files;
use crate::uses::{Uses, What};
use std::collections::BTreeMap;
use std::fmt::Write as _;

pub fn names(all: &[(String, usize)]) -> String {
    all.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
}

/// `beschreibung` behind something.
fn about(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!(". {text}") }
}

/// How a figure becomes one value for several rows.
fn total(t: Option<&Total>) -> String {
    let Some(t) = t else { return "Summe".into() };
    let how = match t.fold {
        Fold::Sum => "Summe",
        Fold::Average => "Durchschnitt",
        Fold::Max => "Maximum",
        Fold::Min => "Minimum",
        Fold::Last => "letzter Wert",
        Fold::Distinct => "Anzahl verschiedener",
    };
    t.over.as_ref().map_or(how.into(), |(of, _)| format!("{how} ({of})"))
}

/// What one row of a table stands for.
pub fn grain(t: &Table) -> String {
    match t.kind {
        Kind::Raw => "je Zeile der Lieferung".into(),
        Kind::State => format!("je {}", names(&t.key)),
        Kind::Movements => "je Bewegung".into(),
    }
}

/// The figures that reports can show, with the tables and views that have them.
fn figures(p: &Project) -> BTreeMap<&str, Vec<(String, &Field)>> {
    let mut out: BTreeMap<&str, Vec<(String, &Field)>> = BTreeMap::new();
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind != Kind::Raw) {
        t.fields.iter().for_each(|f| out.entry(&f.name).or_default().push((format!("{name} ({})", grain(t)), f)));
    }
    for (name, v) in &p.views {
        v.query.iter().flat_map(|q| &q.measures).for_each(|f| out.entry(&f.name).or_default().push((format!("Sicht {name}"), f)));
    }
    out
}

/// The model in a line for each part. Problems first, since what they hide is missing below.
pub fn overview(p: &Project, problems: &[String], files: &Files) -> String {
    let mut o = String::new();
    if problems.is_empty() {
        o.push_str("Das Modell ist in Ordnung.\n");
        crate::check::hints(p).iter().for_each(|h| o.push_str(&format!("{h}\n")));
    } else {
        let _ = writeln!(o, "{} Fehler im Modell, deshalb kann unten etwas fehlen:\n{}", problems.len(), problems.join("\n"));
    }
    o.push_str(&parts(p));
    let files: Vec<_> = files.keys().map(String::as_str).collect();
    let _ = write!(o, "\n\nDateien: {}", files.join(", "));
    o
}

/// All parts by kind.
pub fn parts(p: &Project) -> String {
    let mut o = String::new();
    if !p.areas.is_empty() {
        o.push_str("\nBereiche:\n");
        for (name, a) in &p.areas {
            let released = if a.released.is_empty() { "nichts".into() } else { names(&a.released) };
            let _ = writeln!(o, "  {name}: {}, freigegeben: {released}{}", a.label, about(&a.about));
        }
        o.push_str("  Was unten keinen Bereich nennt, ist gemeinsam.\n");
    }
    let area = |what: What, name: &str| p.area(what.folder(), name).map_or(String::new(), |a| format!(" [Bereich {a}]"));
    o.push_str("\nMerkmale:\n");
    let uses = Uses::of(p);
    for (name, t) in &p.traits {
        let master = t.master.as_ref().map_or(String::new(), |(m, _)| format!(", Stammdaten: {m}"));
        let time = t.derived.as_ref().map_or(String::new(), |d| format!(", folgt aus {}", d.of.0));
        let attribute = t.attribute.as_ref().map_or(String::new(), |a| format!(", {} von {}", a.field.0, a.of.0));
        let _ = writeln!(o, "  {name} {}: {}{master}{time}{attribute}{}{}", t.ty.name(), t.label, about(&t.about), area(What::Trait, name));
    }
    o.push_str("\nKennzahlen:\n");
    for (name, all) in figures(p) {
        // Tables can say different things about the same figure.
        let mut ways: Vec<(String, Vec<&str>)> = Vec::new();
        for (place, f) in &all {
            let unit = f.unit.clone().or(f.unit_of.as_ref().map(|u| format!("Einheit aus {}", u.0)));
            let unit = unit.map_or(String::new(), |u| format!(" in {u}"));
            let label = if f.label.is_empty() { name } else { &f.label };
            let text = format!("{}{unit}: {label}, {}{}", f.ty.name(), total(f.total.as_ref()), about(&f.about));
            match ways.iter_mut().find(|w| w.0 == text) {
                Some(w) => w.1.push(place),
                None => ways.push((text, vec![place])),
            }
        }
        for (text, places) in ways {
            let _ = writeln!(o, "  {name} {text}; in {}", places.join(", "));
        }
    }
    o.push_str("\nHierarchien:\n");
    for (name, h) in &p.hierarchies {
        let from = if let Source::Table((t, _)) = &h.source { format!("Tabelle {t}") } else { "der eigenen Datei".into() };
        let _ = writeln!(o, "  {name} über {}: {}; aus {from}{}", h.of.0, h.label, area(What::Hierarchy, name));
    }
    if !p.structures.is_empty() {
        o.push_str("\nStrukturen:\n");
    }
    for (name, s) in &p.structures {
        let lines: Vec<_> = s.lines.iter().map(|l| l.name.as_str()).collect();
        let _ = writeln!(o, "  {name} über {}: {}; Zeilen: {}{}", s.needs().join(", "), s.label, lines.join(", "), area(What::Structure, name));
    }
    o.push_str("\nTabellen:\n");
    for (name, t) in &p.tables {
        let fields: Vec<_> = t.fields.iter().map(|f| format!("{} {}", f.name, f.ty.name())).collect();
        let (fields, about) = (fields.join(", "), about(&t.about) + &area(What::Table, name));
        let from = || {
            let read = uses.tables_of(name);
            if read.is_empty() { t.sql.0.clone() } else { format!("{} ({})", t.sql.0, read.join(", ")) }
        };
        let _ = match t.kind {
            Kind::Raw => match &t.origin {
                Some(d) if let Some(t) = &d.topic => writeln!(o, "  {name}, Rohdaten aus der Quelle '{}', {}: {fields}{about}", d.source, d.title(t)),
                Some(d) if !t.file.is_empty() => writeln!(o, "  {name}, Rohdaten aus der Quelle '{}', {}: {fields}{about}", d.source, t.file),
                Some(d) if let Some(t) = &d.log => writeln!(o, "  {name}, Rohdaten aus der Datenbank '{}', Änderungen von {t}: {fields}{about}", d.source),
                Some(d) => writeln!(o, "  {name}, Rohdaten aus der Datenbank '{}', {}: {fields}{about}", d.source, d.sql.0),
                None => writeln!(o, "  {name}, Rohdaten aus {}: {fields}{about}", t.file),
            },
            Kind::State => writeln!(o, "  {name}, Bestand je {}; Felder: {}; Kennzahlen: {fields}; aus {}{about}", names(&t.key), names(&t.attributes), from()),
            Kind::Movements => writeln!(o, "  {name}, Bewegungen; Merkmale: {}; Kennzahlen: {fields}; aus {}{about}", names(&t.key), from()),
        };
    }
    o.push_str("\nSichten:\n");
    for (name, v) in &p.views {
        let c = p.view_columns(name);
        let from = v.query.as_ref().map_or_else(|| format!("vereint {}", names(&v.tables)), |q| format!("aus {}", q.sql.0));
        let _ = writeln!(o, "  {name} {from}; Merkmale: {}; Kennzahlen: {}{}", c.traits.join(", "), c.measures.join(", "), area(What::View, name));
    }
    o.push_str("\nBerichte:\n");
    for (name, r) in &p.reports {
        let column = r.column.as_ref().map_or(String::new(), |(c, _)| format!("; Spalten: {c}"));
        let title = if r.title == *name { String::new() } else { format!(" \"{}\"", r.title) };
        let computed: Vec<_> = r.computed.iter().map(|c| c.name.as_str()).collect();
        let computed = if computed.is_empty() { String::new() } else { format!("; berechnet: {}", computed.join(", ")) };
        let _ = writeln!(o, "  {name}{title} auf {}; Zeilen: {}{column}; Kennzahlen: {}{computed}{}", r.view.0, names(&r.rows), names(&r.measures), about(&r.about) + &area(What::Report, name));
    }
    o.push_str("\nÜbersichten:\n");
    for (name, v) in &p.overviews {
        let reports: Vec<_> = v.tiles.iter().map(|t| t.report.0.as_str()).collect();
        let _ = writeln!(o, "  {name}: {}; Berichte: {}{}", v.title, reports.join(", "), area(What::Overview, name));
    }
    o.push_str("\nPlanungen:\n");
    for (name, l) in &p.plannings {
        let versions: Vec<_> = l.writable().collect();
        let tree = l.hierarchy.as_ref().map_or(String::new(), |(h, _)| format!("; Hierarchie: {h}"));
        let tree = l.structure.as_ref().map_or(tree, |(s, _)| format!("; Struktur: {s}"));
        let limits = if l.filters.is_empty() { "" } else { "; nur mit Filter" };
        let off = if l.off { "; abgeschaltet" } else { "" };
        let _ = writeln!(o, "  {name} auf {}; Merkmale: {}; Kennzahl: {}; Versionen: {}{tree}{limits}{off}{}", l.view.0, names(&l.traits), l.measure.0, versions.join(", "), area(What::Planning, name));
    }
    o.push_str("\nFunktionen:\n");
    for (name, f) in &p.functions {
        let inputs: Vec<_> = f.inputs.iter().map(|i| format!("{} {}", i.name, i.ty.name())).collect();
        let _ = writeln!(o, "  {name} für {}: {}; Eingaben: {}; aus {}{}", f.planning.0, f.label, inputs.join(", "), f.sql.0, area(What::Function, name));
    }
    let roles: Vec<_> = p.roles.keys().map(String::as_str).chain([EVERYTHING]).collect();
    let _ = write!(o, "\nRollen: {}", roles.join(", "));
    o
}
