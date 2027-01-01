//! `bereiche/`: parts of a model with a subject of their own, such as sales and logistics. What
//! belongs to none is shared. An area uses from another one only what that one releases, so that it
//! can change everything else without asking.

use crate::check::columns;
use crate::model::{AREAS, Kind, LOOKS, Problem, Project, SCHEDULE, Selection, TABLES, TRAITS, TestRules, hint};
use crate::ship::Files;
use crate::suggest::Suggestion;
use crate::uses::{Part, Uses, What};
use std::collections::{BTreeMap, BTreeSet};

/// What people call everything without an area.
pub const SHARED: &str = "gemeinsam";

impl Project {
    /// The area of a part, or `None` if it is shared.
    pub fn area(&self, folder: &str, name: &str) -> Option<&str> {
        self.belongs.get(&(folder.to_string(), name.to_string())).map(|a| a.0.as_str())
    }

    pub fn area_of(&self, part: &Part) -> Option<&str> {
        self.area(part.what.folder(), &part.name)
    }

    /// Everything that others may use of an area: what it names, and what that cannot do without.
    fn released(&self, area: &str) -> BTreeSet<(What, String)> {
        let mut out = BTreeSet::new();
        let Some(a) = self.areas.get(area) else { return out };
        let mut open: Vec<(What, String)> = a.released.iter().flat_map(|(n, _)| What::ALL.map(|w| (w, n.clone()))).collect();
        while let Some((what, name)) = open.pop() {
            if self.area(what.folder(), &name) != Some(area) || !out.insert((what, name.clone())) {
                continue;
            }
            let traits: Vec<String> = match what {
                What::Trait => {
                    open.extend(self.traits.get(&name).and_then(|t| t.master.as_ref()).map(|m| (What::Table, m.0.clone())));
                    Vec::new()
                }
                What::Table => self.tables.get(&name).filter(|t| t.kind != Kind::Raw).map_or(Vec::new(), columns),
                What::View => self.view_columns(&name).traits,
                What::Structure => self.structures.get(&name).map_or(Vec::new(), |s| s.needs().into_iter().map(String::from).collect()),
                _ => Vec::new(),
            };
            open.extend(traits.into_iter().map(|t| (What::Trait, t)));
        }
        out
    }
}

/// `alle` in a role of an area means all of that area.
pub fn limit_roles(p: &mut Project) {
    let all = |p: &Project, names: Vec<&String>, folder: &str, area: &str, line: usize| {
        Selection::Every(line, names.into_iter().filter(|n| p.area(folder, n) == Some(area)).cloned().collect())
    };
    let mut roles = std::mem::take(&mut p.roles);
    for (name, r) in &mut roles {
        let Some(area) = p.area(What::Role.folder(), name).map(String::from) else { continue };
        if let Selection::All(line) = r.reports {
            r.reports = all(p, p.reports.keys().collect(), What::Report.folder(), &area, line);
        }
        if let Selection::All(line) = r.uploads {
            r.uploads = all(p, p.tables.keys().collect(), What::Table.folder(), &area, line);
        }
        for s in [&mut r.plannings, &mut r.views] {
            if let Selection::All(line) = *s {
                *s = all(p, p.plannings.keys().collect(), What::Planning.folder(), &area, line);
            }
        }
    }
    p.roles = roles;
}

/// Mistakes in the files of the areas, and parts that use what they may not.
pub fn check(p: &Project) -> Vec<Problem> {
    let mut out = Vec::new();
    for ((folder, name), (area, line)) in p.belongs.iter().filter(|(_, (a, _))| !p.areas.contains_key(a)) {
        let known = hint(area, p.areas.keys().map(String::as_str).chain([SHARED]));
        out.push(Problem { file: format!("{folder}/{name}.yaml"), line: *line, message: format!(
            "den Bereich '{area}' gibt es nicht{known} Einen neuen beschreibt {}/{area}.yaml", AREAS.0) });
    }
    for (name, a) in &p.areas {
        let file = format!("{}/{name}.yaml", AREAS.0);
        if name == SHARED {
            out.push(Problem { file: file.clone(), line: a.line, message: format!(
                "'{SHARED}' ist, was zu keinem Bereich gehört. Dafür braucht es keine Datei") });
        }
        let own: BTreeSet<&str> = p.belongs.iter().filter(|(_, (a, _))| a == name).map(|((_, n), _)| n.as_str()).collect();
        for (n, line) in a.released.iter().filter(|(n, _)| !own.contains(n.as_str())) {
            let there = p.belongs.iter().find(|((_, m), _)| m == n).map(|(_, (a, _))| a.clone());
            let shared = What::ALL.iter().flat_map(|w| p.names(*w)).any(|m| m == n);
            let message = match there {
                Some(a) => format!("'{n}' gehört zum Bereich '{a}'. Nur der kann es freigeben"),
                None if shared => format!("'{n}' gehört zu keinem Bereich, ist also gemeinsam und braucht keine Freigabe"),
                None => format!("im Bereich '{name}' heißt nichts '{n}'{}", hint(n, own.iter().copied())),
            };
            out.push(Problem { file: file.clone(), line: *line, message });
        }
    }
    if p.belongs.is_empty() {
        return out;
    }
    let released: BTreeMap<&str, BTreeSet<(What, String)>> = p.areas.keys().map(|a| (a.as_str(), p.released(a))).collect();
    let mut said = BTreeSet::new();
    for (of, by, file, line) in Uses::of(p).direct() {
        // Reports name columns of views, and those are the Merkmale of somebody.
        let column = of.column.as_ref().filter(|c| of.what == What::View && by.what != What::View && p.traits.contains_key(*c));
        for of in std::iter::once(of.whole()).chain(column.map(|c| Part::new(What::Trait, c))) {
            let (Some(theirs), ours) = (p.area_of(&of), p.area_of(by)) else { continue };
            // A view shows what follows from its Merkmale by itself. That only counts once somebody uses it.
            let by_itself = by.what == What::View && of.what == What::Trait && p.traits.get(&of.name).is_some_and(|t| t.derived.is_some() || t.attribute.is_some());
            // Shared roles are for people who work with several areas.
            if ours == Some(theirs) || by_itself || ours.is_none() && by.what == What::Role || !said.insert((of.clone(), by.whole())) {
                continue;
            }
            let what = format!("{} '{}'", of.what.name(), of.name);
            let message = match ours {
                None => format!(
                    "{what} gehört zum Bereich '{theirs}'. Was gemeinsam ist, darf nicht davon abhängen. Mach es auch gemeinsam (ohne 'bereich'), oder gib \
                     {} '{}' einen Bereich", by.what.name(), by.name),
                Some(_) if released.get(theirs).is_some_and(|r| r.contains(&(of.what, of.name.clone()))) => continue,
                Some(_) => format!(
                    "{what} gehört zum Bereich '{theirs}' und ist nicht freigegeben. Bau es nicht nach: Nimm '{}' in {}/{theirs}.yaml unter 'freigabe' auf, wenn der \
                     Bereich das zusagen will, oder mach es gemeinsam (ohne 'bereich')", of.name, AREAS.0),
            };
            out.push(Problem { file: file.into(), line, message });
        }
    }
    out
}

/// The files of an area: its own one, those of its parts and their queries.
pub fn files_of(p: &Project, area: &str) -> BTreeSet<String> {
    let shared = area == SHARED;
    let mut out: BTreeSet<String> = if shared { BTreeSet::new() } else { [format!("{}/{area}.yaml", AREAS.0)].into() };
    for what in What::ALL {
        for name in p.names(what) {
            let own = p.area(what.folder(), name);
            if if shared { own.is_some() } else { own != Some(area) } {
                continue;
            }
            out.insert(format!("{}/{name}.yaml", what.folder()));
            let sql = match what {
                What::Table => Some(p.tables[name].origin.as_ref().map_or(&p.tables[name].sql.0, |o| &o.sql.0)),
                What::View => p.views[name].query.as_ref().map(|q| &q.sql.0),
                What::Function => Some(&p.functions[name].sql.0),
                _ => None,
            };
            out.extend(sql.filter(|s| !s.is_empty()).cloned());
        }
    }
    out
}

/// The files of a model in which one area takes the place of the old one.
pub fn replaced(area: &str, (old, old_files): (&Project, &Files), (new, new_files): (&Project, &Files)) -> Result<Files, String> {
    if area != SHARED && !new.areas.contains_key(area) {
        return Err(format!("den Bereich '{area}' gibt es nicht{}", hint(area, new.areas.keys().map(String::as_str))));
    }
    // A query can serve several areas.
    let others = |p: &Project| p.areas.keys().map(String::as_str).chain([SHARED]).filter(|a| *a != area).flat_map(|a| files_of(p, a)).collect::<BTreeSet<_>>();
    let (gone, stay) = (files_of(old, area), others(old));
    let mut out: Files = old_files.iter().filter(|(n, _)| !gone.contains(*n) || stay.contains(*n)).map(|(n, t)| (n.clone(), t.clone())).collect();
    // Whoever moves a part from one area to another has to ship both.
    out.extend(part(area, new, new_files));
    Ok(out)
}

/// Everything that goes along when this area is shipped.
pub fn part(area: &str, p: &Project, files: &Files) -> Files {
    let general = [SCHEDULE, LOOKS, TestRules::FILE].into_iter().filter(|_| area == SHARED).map(String::from);
    files_of(p, area).into_iter().chain(general).filter_map(|n| files.get(&n).map(|t| (n.clone(), t.clone()))).collect()
}

/// The project as a proposal for an area should see it: new tables cannot go into views of others.
pub fn within(p: &Project, area: Option<&str>) -> Project {
    let mut p = p.clone();
    let belongs = std::mem::take(&mut p.belongs);
    let of = |name: &str| belongs.get(&(What::View.folder().to_string(), name.to_string())).map(|a| a.0.as_str());
    p.views.retain(|name, _| of(name) == area.filter(|a| *a != SHARED));
    p.belongs = belongs;
    p
}

/// Put what `vorschlag` creates into an area. `Merkmale` stay shared, because other areas shall find
/// and use them, and so do the tables that describe them.
pub fn put(p: &Project, s: &mut Suggestion, area: Option<&str>) {
    let Some(area) = area.filter(|a| *a != SHARED) else {
        if area.is_none() && !p.areas.is_empty() && !s.files.is_empty() {
            let known: Vec<&str> = p.areas.keys().map(String::as_str).collect();
            s.questions.push(format!("Zu welchem Bereich gehört das? Es gibt: {}. Jetzt ist es gemeinsam. Sonst fehlt den neuen Tabellen, Sichten und Berichten die Zeile 'bereich'", known.join(", ")));
        }
        return;
    };
    let master = |text: &str| text.lines().find_map(|l| l.strip_prefix("stammdaten: ")).map(String::from);
    let masters: Vec<String> = s.files.iter().filter(|f| f.0.starts_with(TRAITS.0)).filter_map(|f| master(&f.1))
        .chain(s.changes.iter().filter(|c| c.file.starts_with(TRAITS.0)).filter_map(|c| master(&c.new)))
        .chain(p.traits.values().filter_map(|t| t.master.as_ref()).map(|m| m.0.clone())).collect();
    // Shared master data can only read from shared tables.
    let joined: Vec<&String> = s.changes.iter().filter(|c| c.file.ends_with(".sql")).map(|c| &c.new).collect();
    let stays = |file: &str| {
        let name = file.rsplit('/').next().unwrap_or(file).trim_end_matches(".yaml");
        let name = name.strip_suffix("_roh").unwrap_or(name);
        file.starts_with(TABLES.0) && (masters.iter().any(|m| m == name) || joined.iter().any(|q| q.contains(&format!("\"{name}\""))))
    };
    let mut kept = Vec::new();
    for (file, text) in s.files.iter_mut().chain(&mut s.planning).filter(|f| f.0.ends_with(".yaml") && !f.0.starts_with(TRAITS.0)) {
        if stays(file) {
            kept.push(file.clone());
        } else {
            text.push_str(&format!("bereich: {area}\n"));
        }
    }
    if !kept.is_empty() {
        s.questions.push(format!("{} gehören zu keinem Bereich, denn sie beschreiben gemeinsame Merkmale. Jeder Bereich kann sie nutzen. Ist das recht?", kept.join(" und ")));
    }
    let others: BTreeSet<&str> = s.changes.iter().filter_map(|c| {
        let (folder, name) = c.file.strip_suffix(".yaml")?.split_once('/')?;
        p.area(folder, name).filter(|a| *a != area)
    }).collect();
    if !others.is_empty() {
        s.questions.push(format!("Die ergänzten Tabellen gehören zum Bereich {}. Weiß man dort davon, und sind sie für '{area}' freigegeben?", others.into_iter().collect::<Vec<_>>().join(", ")));
    }
    if let Some(o) = &mut s.otherwise {
        put(p, o, Some(area));
    }
    if !p.areas.contains_key(area) && !s.files.iter().any(|f| f.0.starts_with(AREAS.0)) {
        s.files.push((format!("{}/{area}.yaml", AREAS.0), format!("bereich: {area}\nbezeichnung: {area}\nfreigabe: []\n")));
    }
}
