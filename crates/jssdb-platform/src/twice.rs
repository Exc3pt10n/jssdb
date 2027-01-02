//! What a model seems to have twice. Two tables for the same thing, or a figure that two tables
//! compute in different ways, lead to reports that contradict each other.

use crate::cloud::stars;
use crate::database::origins;
use crate::extend::{choose_others, pieces, recipes};
use crate::meaning::{comparable, same_sense, similar};
use crate::model::{How, Kind, Problem, Project, Table};
use crate::source::fits;
use crate::uses::Uses;
use std::collections::{BTreeMap, BTreeSet};

/// More would hide the mistakes that `pruefen` shows, too.
const MOST: usize = 10;

/// Whether a description tells the reader about the other thing, so that both are there on purpose.
pub fn names(about: &str, other: &str) -> bool {
    about.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w.eq_ignore_ascii_case(other))
}

fn meant(a: (&str, &str), b: (&str, &str)) -> bool {
    names(a.1, b.0) || names(b.1, a.0)
}

/// All pairs, each once.
fn pairs<T: Copy>(all: impl Iterator<Item = T>) -> Vec<(T, T)> {
    let all: Vec<T> = all.collect();
    all.iter().enumerate().flat_map(|(i, a)| all[i + 1..].iter().map(move |b| (*a, *b))).collect()
}

pub fn find(p: &Project) -> Vec<Problem> {
    let uses = Uses::of(p);
    let mut out = sources(p);
    out.extend(tables(p, &uses));
    out.extend(figures(p, &uses));
    // Tables with one column under both names say it better.
    let more: Vec<_> = traits(p).into_iter().filter(|(a, b, _)| !out.iter().any(|o| [a, b].iter().all(|n| o.message.contains(&format!("'{n}'"))))).map(|t| t.2).collect();
    out.extend(more);
    out.extend(formulas(p));
    let more = out.len().saturating_sub(MOST);
    out.truncate(MOST);
    if let (Some(last), true) = (out.last_mut(), more > 0) {
        last.message.push_str(&format!(" (Noch {more} Stellen sehen doppelt aus)"));
    }
    out
}

/// `Rohdaten` that read the same file or ask a database the same.
fn sources(p: &Project) -> Vec<Problem> {
    let same = |a: &Table, b: &Table| match (&a.origin, &b.origin) {
        (Some(x), Some(y)) => {
            let words = |s: &str| pieces(s).into_iter().map(|(at, _)| s[at].to_lowercase()).collect::<Vec<_>>();
            let files = a.part == b.part && (a.file == b.file || stars(&a.file, &b.file).is_some() || stars(&b.file, &a.file).is_some());
            x.source == y.source && x.topic == y.topic && x.log == y.log && x.request == y.request && files && words(&x.sql.1) == words(&y.sql.1)
        }
        (None, None) => a.part == b.part && (a.file.eq_ignore_ascii_case(&b.file) || fits(&a.file, &b.file).is_some() || fits(&b.file, &a.file).is_some()),
        _ => false,
    };
    let raw = p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw);
    let found = pairs(raw).into_iter().filter(|((n, a), (m, b))| same(a, b) && !meant((n, &a.about), (m, &b.about)));
    found.map(|((a, _), (b, t))| Problem {
        file: format!("tabellen/{b}.yaml"),
        line: t.line,
        message: format!("'{b}' lädt dasselbe wie '{a}'. Mehrere Tabellen können aus denselben Rohdaten entstehen. Ergänze fehlende Spalten in '{a}' und lies überall diese. {}", purpose(b, a)),
    }).collect()
}

fn purpose(here: &str, other: &str) -> String {
    format!("Ist beides gewollt, dann nenne '{other}' in der 'beschreibung' von '{here}' und sag, worin sie sich unterscheiden")
}

/// Whether one table is computed from the other.
fn related(uses: &Uses, a: &str, b: &str) -> bool {
    let from = |start: &str, wanted: &str| {
        let (mut seen, mut open) = (BTreeSet::new(), vec![start.to_string()]);
        while let Some(t) = open.pop() {
            open.extend(uses.tables_of(&t).into_iter().filter(|t| seen.insert(t.to_string())).map(String::from));
        }
        seen.contains(wanted)
    };
    from(a, b) || from(b, a)
}

/// Tables with the same key that say the same about it.
fn tables(p: &Project, uses: &Uses) -> Vec<Problem> {
    let states: Vec<_> = p.tables.iter().filter(|(_, t)| t.kind == Kind::State && !t.key.is_empty()).collect();
    let key = |t: &Table| t.key.iter().map(|k| k.0.clone()).collect::<BTreeSet<_>>();
    let mut out = Vec::new();
    for ((a, x), (b, y)) in pairs(states.into_iter()) {
        if key(x) != key(y) || meant((a, &x.about), (b, &y.about)) || related(uses, a, b) {
            continue;
        }
        let there: Vec<String> = crate::check::columns(y).into_iter().filter(|c| y.key.iter().all(|k| k.0 != *c)).collect();
        let both: Vec<String> = crate::check::columns(x).into_iter().filter(|c| there.contains(c)).collect();
        // The time is in most tables, and two sources can each have their own turnover.
        let telling = both.iter().any(|c| p.traits.get(c).is_some_and(|t| comparable(t.ty) && t.derived.is_none() && t.allowed.is_none()));
        let one_source = !choose_others(&x.sql.1, &y.sql.1) && uses.tables_of(a).iter().any(|t| uses.tables_of(b).contains(t) && p.tables[*t].kind == Kind::Raw);
        if telling || one_source {
            let keys = y.key.iter().map(|k| k.0.as_str()).collect::<Vec<_>>().join(", ");
            let both = if both.is_empty() { String::new() } else { format!(" und haben beide {}", both.join(", ")) };
            out.push(Problem { file: format!("tabellen/{b}.yaml"), line: y.key[0].1, message: format!(
                "'{a}' und '{b}' haben beide eine Zeile je {keys}{both}. Reicht eine Tabelle, die alle Spalten hat? {}", purpose(b, a)) });
        }
    }
    out
}

/// A `Kennzahl` of one name that tables compute from the same `Rohdaten` in different ways, and a
/// column that is one `Merkmal` here and another there.
fn figures(p: &Project, uses: &Uses) -> Vec<Problem> {
    let db = p.empty_database();
    let mut out = Vec::new();
    for raw in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw).map(|t| t.0) {
        // Only what comes straight from there can be compared.
        let read: Vec<_> = p.tables.iter().filter(|(n, t)| t.kind != Kind::Raw && uses.tables_of(n).contains(&raw.as_str())).filter_map(|(n, t)| {
            let from: BTreeMap<String, BTreeSet<String>> = origins(&t.sql.1, &db)?.columns.into_iter()
                .map(|(c, all)| (c, all.into_iter().map(|(t, c)| if t == *raw { c } else { format!("{t}.{c}") }).collect())).collect();
            let how: BTreeMap<String, String> = recipes(&t.sql.1).into_iter().flatten().collect();
            Some((n, t, from, how))
        }).collect();
        for (a, b) in pairs(read.iter()) {
            let ((a, x, from_a, how_a), (b, y, from_b, how_b)) = (a, b);
            if related(uses, a, b) {
                continue;
            }
            for f in &y.fields {
                let Some(other) = x.fields.iter().find(|o| o.name == f.name) else { continue };
                if meant((a, &other.about), (b, &f.about)) || meant((a, &x.about), (b, &y.about)) {
                    continue;
                }
                let sources = |from: &BTreeMap<String, BTreeSet<String>>| from.get(&f.name).cloned().unwrap_or_default().into_iter().collect::<Vec<_>>().join(", ");
                let (s, t) = (sources(from_a), sources(from_b));
                let differ = match (how_a.get(&f.name), how_b.get(&f.name)) {
                    _ if s != t => format!("'{a}' aus {s}, '{b}' aus {t}"),
                    (Some(m), Some(n)) if m != n => format!("'{a}' mit {m}, '{b}' mit {n}"),
                    _ => continue,
                };
                out.push(Problem { file: format!("tabellen/{b}.yaml"), line: f.line, message: format!(
                    "'{0}' wird zweimal verschieden berechnet: {differ}. Rechne '{0}' an einer Stelle und lies es von dort, oder gib einem davon einen anderen Namen. \
                     Ist beides gewollt, dann nenne '{a}' in der 'beschreibung' von '{0}' in '{b}'", f.name) });
            }
            // One file can have different things in one column, such as units and persons.
            if choose_others(&x.sql.1, &y.sql.1) {
                continue;
            }
            let plain = |how: &BTreeMap<String, String>, n: &str| how.get(n).filter(|w| !w.contains([' ', '\'']) && !w.starts_with(|c: char| c.is_ascii_digit())).cloned();
            for (n, line) in y.key.iter().chain(&y.attributes) {
                let Some(from) = plain(how_b, n) else { continue };
                let other = x.key.iter().chain(&x.attributes).find(|(m, _)| m != n && plain(how_a, m).as_ref() == Some(&from) && p.traits[m].ty == p.traits[n].ty);
                // Whoever has both means something by it.
                let Some((m, _)) = other.filter(|(m, _)| y.key.iter().chain(&y.attributes).all(|k| k.0 != *m) && x.key.iter().chain(&x.attributes).all(|k| k.0 != *n)) else { continue };
                if !meant((m, &p.traits[m].about), (n, &p.traits[n].about)) {
                    out.push(Problem { file: format!("tabellen/{b}.yaml"), line: *line, message: format!(
                        "die Spalte '{from}' aus '{raw}' heißt hier '{n}' und in '{a}' '{m}'. Berichte können beides so nicht verbinden. Nimm ein Merkmal für beide. {}", purpose(n, m)) });
                }
            }
        }
    }
    out
}

/// `Merkmale` with names that differ only in their ending, or are other words for the same.
fn traits(p: &Project) -> Vec<(&String, &String, Problem)> {
    let own = p.traits.iter().filter(|(_, t)| t.derived.is_none() && t.attribute.is_none() && t.names.is_none() && comparable(t.ty));
    let together = |a: &str, b: &str| p.tables.values().any(|t| {
        let has = |n: &str| t.key.iter().chain(&t.attributes).any(|k| k.0 == n);
        has(a) && has(b)
    });
    pairs(own).into_iter().filter(|((a, x), (b, y))| x.ty == y.ty && (similar(a, b) || same_sense(a, b)) && !together(a, b) && !meant((a, &x.about), (b, &y.about))).map(|((a, _), (b, t))| (a, b, Problem {
        file: format!("merkmale/{b}.yaml"),
        line: t.line,
        message: format!("'{b}' und '{a}' klingen nach demselben Merkmal. Dann nimm überall eines davon, sonst können Berichte die Tabellen nicht verbinden. {}", purpose(b, a)),
    })).collect()
}

/// Reports on one view that compute a figure of one name in different ways.
fn formulas(p: &Project) -> Vec<Problem> {
    let all = p.reports.iter().flat_map(|(n, r)| r.computed.iter().map(move |c| (n, r, c)));
    let mut out = Vec::new();
    let mut said = BTreeSet::new();
    for ((a, r, c), (b, s, d)) in pairs(all) {
        if a == b || r.view.0 != s.view.0 || c.name != d.name || meant((a, &r.about), (b, &s.about)) {
            continue;
        }
        if let (How::Formula(x), How::Formula(y)) = (&c.how, &d.how) && x != y && said.insert((b, &d.name)) {
            out.push(Problem { file: format!("berichte/{b}.yaml"), line: d.line, message: format!(
                "'{}' rechnet hier anders als im Bericht '{a}'. Nimm dieselbe Formel oder einen anderen Namen. {}", d.name, purpose(b, a)) });
        }
    }
    out
}
