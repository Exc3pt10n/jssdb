//! What a change of the model touches: which columns are new, gone or computed in another way since
//! the last run, and what is built on them.

use crate::check::columns;
use crate::extend::{joins_to, recipes, rest};
use crate::model::{Field, Kind, Project, Table, Trait};
use crate::ship::Files;
use crate::uses::{Affected, Part, Uses, What, show};
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// How one part differs from before.
#[derive(Default)]
struct Diff {
    new: Vec<String>,
    gone: Vec<String>,
    other: Vec<String>,
    /// The rows themselves are others, so every column is.
    whole: bool,
}

fn exists(p: &Project, part: &Part) -> bool {
    p.names(part.what).contains(&&part.name)
}

fn plain(all: &[(String, usize)]) -> Vec<&str> {
    all.iter().map(|a| a.0.as_str()).collect()
}

fn same_field(a: &Field, b: &Field) -> bool {
    let of = |f: &Field| f.unit_of.as_ref().map(|u| u.0.clone());
    let total = |f: &Field| f.total.as_ref().map(|t| (t.fold, t.over.as_ref().map(|o| o.0.clone())));
    (a.ty, a.update, (a.from_name, a.star), &a.heading, &a.unit, of(a), total(a)) == (b.ty, b.update, (b.from_name, b.star), &b.heading, &b.unit, of(b), total(b))
}

fn table(a: &Table, b: &Table) -> Diff {
    let all = |t: &Table| if t.kind == Kind::Raw { t.fields.iter().map(|f| f.name.clone()).collect() } else { columns(t) };
    let (old, now): (Vec<String>, Vec<String>) = (all(a), all(b));
    let mut d = Diff {
        new: now.iter().filter(|c| !old.contains(c)).cloned().collect(),
        gone: old.iter().filter(|c| !now.contains(c)).cloned().collect(),
        ..Diff::default()
    };
    let valid = |t: &Table| t.valid.as_ref().map(|v| (v.from.0.clone(), v.to.0.clone()));
    let source = |t: &Table| t.origin.as_ref().map(|o| (o.source.clone(), o.sql.1.clone(), o.topic.clone(), o.log.clone()));
    let guides = |t: &Table| [&t.order, &t.deleted].map(|c| c.as_ref().map(|c| c.0.clone()));
    let turn = |t: &Table| t.turn.as_ref().map(|t| format!("{t:?}"));
    d.whole = a.kind != b.kind || a.whole != b.whole || valid(a) != valid(b) || a.file != b.file || a.part != b.part || a.format != b.format
        || source(a) != source(b) || guides(a) != guides(b) || turn(a) != turn(b) || a.kind != Kind::Raw && plain(&a.key) != plain(&b.key);
    d.other = b.fields.iter().filter(|f| a.fields.iter().any(|o| o.name == f.name && !same_field(o, f))).map(|f| f.name.clone()).collect();
    if a.sql.1 != b.sql.1 && !joins_to(&a.sql.1, &b.sql.1) {
        match (recipes(&a.sql.1), recipes(&b.sql.1)) {
            (Some(x), Some(y)) if rest(&a.sql.1) == rest(&b.sql.1) => {
                let how = |all: &[(String, String)], c: &String| all.iter().find(|r| r.0 == *c).map(|r| r.1.clone());
                d.other.extend(now.iter().filter(|c| old.contains(c) && (how(&x, c).is_none() || how(&x, c) != how(&y, c))).cloned());
                d.other.sort();
                d.other.dedup();
            }
            _ => d.whole = true,
        }
    }
    d
}

fn merkmal(a: &Trait, b: &Trait) -> Vec<&'static str> {
    let name = |x: &Option<(String, usize)>| x.as_ref().map(|x| x.0.clone());
    let derived = |t: &Trait| t.derived.as_ref().map(|d| (d.of.0.clone(), format!("{:?}", d.part)));
    let attribute = |t: &Trait| t.attribute.as_ref().map(|a| (a.of.0.clone(), a.field.0.clone()));
    let parts = [
        ("Typ", a.ty == b.ty),
        ("Stammdaten", name(&a.master) == name(&b.master)),
        ("Text", name(&a.text) == name(&b.text)),
        ("Zeit", derived(a) == derived(b)),
        ("Attribut", attribute(a) == attribute(b)),
        ("Nennt", name(&a.names) == name(&b.names)),
    ];
    parts.into_iter().filter(|p| !p.1).map(|p| p.0).collect()
}

/// What is different and what that touches, for people. Empty if it is nothing that others are built on.
pub fn report((old, old_files): (&Project, &Files), (new, new_files): (&Project, &Files)) -> String {
    let (mut said, mut gone, mut changed) = (String::new(), Vec::new(), Vec::new());
    let mut line = |what: What, name: &str, text: &str| {
        let _ = writeln!(said, "  {} {name}: {text}", what.name());
    };
    for (name, a) in &old.traits {
        let part = Part::new(What::Trait, name);
        let Some(b) = new.traits.get(name) else {
            line(What::Trait, name, "entfernt");
            gone.push(part);
            continue;
        };
        let other = merkmal(a, b);
        if !other.is_empty() {
            line(What::Trait, name, &format!("anders ist {}", other.join(", ")));
            changed.push(part);
        }
    }
    for (name, a) in &old.tables {
        let Some(b) = new.tables.get(name) else {
            line(What::Table, name, "entfernt. Ihre Daten bleiben in der Datenbank liegen");
            gone.push(Part::new(What::Table, name));
            continue;
        };
        let d = table(a, b);
        let mut parts = Vec::new();
        for (word, all) in [("neu", &d.new), ("entfernt", &d.gone), ("anders berechnet", &d.other)] {
            if !all.is_empty() && !(d.whole && word == "anders berechnet") {
                parts.push(format!("{word} {}", all.join(", ")));
            }
        }
        if d.whole {
            parts.push("andere Zeilen".into());
            changed.push(Part::new(What::Table, name));
        }
        if !parts.is_empty() {
            line(What::Table, name, &parts.join("; "));
        }
        gone.extend(d.gone.iter().map(|c| Part::column(What::Table, name, c)));
        changed.extend(d.other.iter().map(|c| Part::column(What::Table, name, c)));
    }
    for (name, a) in &old.views {
        let Some(b) = new.views.get(name) else {
            line(What::View, name, "entfernt");
            gone.push(Part::new(What::View, name));
            continue;
        };
        let query = |v: &crate::model::View| v.query.as_ref().map(|q| (q.sql.1.clone(), plain(&q.traits).join(" "), q.measures.iter().map(|m| m.name.clone()).collect::<Vec<_>>()));
        if query(a) != query(b) {
            line(What::View, name, "andere Zeilen");
            changed.push(Part::new(What::View, name));
            continue;
        }
        // Another table adds rows only to its own figures.
        let (x, y): (BTreeSet<_>, BTreeSet<_>) = (plain(&a.tables).into_iter().collect(), plain(&b.tables).into_iter().collect());
        for (word, p, tables) in [("neu", new, &y - &x), ("entfernt", old, &x - &y)] {
            if tables.is_empty() {
                continue;
            }
            line(What::View, name, &format!("{word} bei 'vereint' {}", tables.iter().copied().collect::<Vec<_>>().join(", ")));
            for f in tables.iter().filter_map(|t| p.tables.get(*t)).flat_map(|t| &t.fields) {
                let part = Part::column(What::View, name, &f.name);
                if word == "entfernt" { gone.push(part) } else { changed.push(part) }
            }
        }
    }
    for (what, names) in [What::Hierarchy, What::Structure, What::Rates].map(|w| (w, old.names(w))) {
        for name in names {
            let part = Part::new(what, name);
            let file = format!("{}/{name}.yaml", what.folder());
            if !exists(new, &part) {
                line(what, name, "entfernt");
                gone.push(part);
            } else if old_files.get(&file) != new_files.get(&file) {
                line(what, name, "geändert");
                changed.push(part);
            }
        }
    }
    for (name, a) in &old.plannings {
        let Some(b) = new.plannings.get(name) else { continue };
        let (x, y) = (plain(&a.traits), plain(&b.traits));
        let only = |one: &[&str], other: &[&str]| one.iter().filter(|t| !other.contains(t)).copied().collect::<Vec<_>>().join(", ");
        let parts = [("neu", only(&y, &x)), ("entfernt", only(&x, &y))].into_iter().filter(|p| !p.1.is_empty());
        let mut parts: Vec<_> = parts.map(|(word, all)| format!("{word} bei 'merkmale' {all}")).collect();
        if a.off != b.off {
            parts.push(if b.off { "abgeschaltet. Was dort eingegeben wurde, bleibt gespeichert, und Berichte zeigen es weiter" } else { "wieder eingeschaltet" }.into());
        }
        if !parts.is_empty() {
            line(What::Planning, name, &parts.join("; "));
            changed.push(Part::new(What::Planning, name));
        }
    }
    for name in old.plannings.keys().filter(|n| !new.plannings.contains_key(*n)) {
        line(What::Planning, name, "entfernt. Was dort eingegeben wurde, bleibt gespeichert, aber niemand sieht es");
        gone.push(Part::new(What::Planning, name));
    }
    if said.is_empty() {
        return said;
    }
    // What is new itself needs no warning, and what is gone cannot be affected.
    let mut all: Vec<Affected> = Uses::of(new).affected(&changed).into_iter().filter(|a| exists(old, &a.part)).collect();
    let more = Uses::of(old).affected(&gone).into_iter().filter(|a| exists(new, &a.part));
    let more: Vec<_> = more.filter(|a| !all.iter().any(|b| b.part == a.part)).collect();
    all.extend(more);
    let mut o = format!("Geändert seit dem letzten Lauf:\n{said}");
    if all.is_empty() {
        o.push_str("Davon ist nichts betroffen, was es schon gab.\n");
    } else {
        let _ = write!(o, "Davon betroffen, bitte ansehen:\n{}", show(&all));
    }
    o
}
