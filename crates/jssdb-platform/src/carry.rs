//! What was entered in a planning stays when its `merkmale` change.
//!
//! The journal keeps the columns of `Merkmale` that the planning no longer has behind its own. Nobody reads them there, so
//! the entries add up without them, and they are back in full once the model is as it was.

use crate::locks;
use crate::access::{Gate, Reach};
use crate::allowed;
use crate::check::Attributes;
use crate::database::LOAD;
use crate::model::{Journal, Limit, Planning, Project};
use crate::planning::base;
use crate::report::today;
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// An end to the message, so that whoever reads it knows what it costs.
const KEPT: &str = "Die Aufteilung bleibt gespeichert und ist wieder da, sobald das Modell wieder ist wie vorher";

/// A journal for the present model, and what to say about it.
pub struct Carried {
    pub table: Table,
    pub note: String,
    pub warnings: Vec<String>,
    /// The `Merkmale` of before, and the values that entries get for those that they did not have.
    pub before: Vec<Field>,
    pub filled: BTreeMap<String, String>,
}

/// Whether the journal is as `wanted` says. Whatever stands behind is from before.
pub fn fits(table: &Table, wanted: &[Field]) -> bool {
    table.schema().fields.starts_with(wanted)
}

fn names(all: &[String]) -> String {
    all.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ")
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn column(ty: DataType, values: Vec<Value>) -> Result<Column, String> {
    let rows: Vec<_> = values.into_iter().map(|v| vec![v]).collect();
    Table::from_rows(vec![Field::new("wert", ty, true)], &rows).map(|t| t.columns()[0].clone()).map_err(|e| e.to_string())
}

/// What one sees in some versions, whose entries are added up, for each value of some columns. What was taken back is not there.
fn cells(rows: &[usize], by: &[&Column], sums: &Column) -> HashMap<Vec<String>, (usize, i128)> {
    let mut out: HashMap<Vec<String>, (usize, i128)> = HashMap::new();
    for &row in rows {
        let key = by.iter().map(|c| key(&c.get(row))).collect();
        let cell = out.entry(key).or_insert((row, 0));
        if let Value::Int64(v) = sums.get(row) {
            cell.1 += i128::from(v);
        }
    }
    out.retain(|_, c| c.1 != 0);
    out
}

/// The rows of each version that people can look at, drafts included. A scenario has those of its base as well.
fn versions(plan: &Planning, old: &Table) -> Vec<(String, Vec<usize>)> {
    let mut stored: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for row in 0..old.rows() {
        if let Value::Utf8(v) = old.columns()[0].get(row) {
            stored.entry(v).or_default().push(row);
        }
    }
    let mut names: Vec<String> = plan.writable().map(String::from).collect();
    names.extend(stored.keys().filter(|v| !plan.writable().any(|w| w == *v)).cloned());
    let rows = |v: &str| {
        let mut layers = plan.layers(base(v));
        if v != base(v) {
            layers.push(v);
        }
        layers.iter().filter_map(|l| stored.get(*l)).flatten().copied().collect()
    };
    names.into_iter().map(|v| { let r = rows(&v); (v, r) }).collect()
}

/// The `Merkmale` of before, and the values that entries get for those that the planning did not have.
pub fn places(plan: &Planning, wanted: &[Field], old: &[Field]) -> (Vec<Field>, BTreeMap<String, String>) {
    let traits = |all: &[Field]| all.iter().skip(1).take_while(|f| f.name != Journal::DIFFERENCE).cloned().collect::<Vec<_>>();
    let before = traits(old);
    let value = |f: &Field| plan.earlier.iter().find(|e| e.0 == f.name).map(|e| f.show(&e.2)).unwrap_or_default();
    let filled = traits(wanted).iter().filter(|f| !before.iter().any(|b| b.name == f.name)).map(|f| (f.name.clone(), value(f))).collect();
    (before, filled)
}

/// Whether the data know the present model of a planning. Before a run they may not, and entries would get into wrong columns.
pub fn is_current<'a>(name: &str, traits: impl Iterator<Item = &'a str>, db: &Database) -> Result<(), String> {
    let wanted = std::iter::once(Journal::VERSION).chain(traits).chain([Journal::DIFFERENCE, Journal::USER, Journal::TIME]);
    let table = db.table(&Journal::table(name));
    let mut fields = table.iter().flat_map(|t| &t.schema().fields).map(|f| f.name.as_str());
    if table.is_none() || wanted.into_iter().all(|w| fields.next() == Some(w)) {
        return Ok(());
    }
    Err(format!("die Merkmale dieser Planung wurden geändert, aber die Daten sind noch von vorher. {LOAD}. Was schon eingegeben ist, bleibt gespeichert"))
}

/// Tells no value from a text that looks like it.
fn key(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { format!("={v}") }
}

/// Put the entries of `old` into the columns `wanted`. Refuses what would hide some of them or add some up that nobody has agreed to.
pub fn carry(p: &Project, name: &str, plan: &Planning, wanted: Vec<Field>, old: &Table, db: &Database) -> Result<Carried, String> {
    let refused = |why: String| format!("planungen/{name}.yaml: {why}");
    let storage = |e: jssdb_types::Error| e.to_string();
    old.load().map_err(storage)?;
    let (had, rows) = (&old.schema().fields, old.rows());
    let at = |n: &str| had.iter().position(|f| f.name == n);
    let (Some(end), Some(now)) = (at(Journal::DIFFERENCE), wanted.iter().position(|f| f.name == Journal::DIFFERENCE)) else {
        return Err(refused("die gespeicherten Eingaben sind nicht lesbar".into()));
    };
    if had[end] != wanted[now] {
        return Err(refused(format!("der Typ der Kennzahl passt nicht mehr zu den {rows} Eingaben, die es schon gibt. Nimm die Änderung zurück oder gib der Planung einen neuen Namen")));
    }
    let (before, traits) = (&had[1..end], &wanted[1..now]);
    let (mut fields, mut columns, mut filled) = (Vec::new(), Vec::new(), BTreeMap::new());
    let (mut new, mut back) = (Vec::new(), Vec::new());
    for f in &wanted {
        let found = at(&f.name);
        if let Some(i) = found && had[i] != *f {
            return Err(refused(format!("das Merkmal '{}' hat einen anderen Typ als in den {rows} Eingaben, die es schon gibt. Nimm die Änderung zurück oder gib der Planung einen neuen Namen", f.name)));
        }
        fields.push(f.clone());
        let was_there = found.is_some_and(|i| i < end) || !traits.contains(f);
        let given = plan.earlier.iter().find(|e| e.0 == f.name).filter(|_| !was_there).map(|e| &e.2);
        columns.push(match (found, given) {
            (Some(i), None) => old.columns()[i].clone(),
            (None, None) => Column::nulls(f.ty, rows).map_err(storage)?,
            (i, Some(v)) => {
                let value = |row| i.map(|i| old.columns()[i].get(row)).filter(|v| *v != Value::Null).unwrap_or_else(|| v.clone());
                column(f.ty, (0..rows).map(value).collect())?
            }
        });
        if !was_there {
            filled.insert(f.name.clone(), given.map(|v| f.show(v)).unwrap_or_default());
            if found.is_some() { back.push(f.name.clone()) } else { new.push(f.name.clone()) }
        }
    }
    let gone: Vec<String> = before.iter().filter(|f| !traits.contains(f)).map(|f| f.name.clone()).collect();

    for (n, v) in plan.earlier.iter().filter(|e| filled.contains_key(&e.0)).map(|e| (&e.0, &e.2)) {
        if let Some(v) = allowed::refused(p, n, [v.clone()], db)?.first() {
            return Err(refused(format!("'bisher': {}", allowed::reason(p, n, v, true, db))));
        }
    }

    // What can no longer be told apart. The new columns count as well, since one value of before may be divided by a
    // `Merkmal` that is back.
    let (own, new_own) = (&old.columns()[1..end], &columns[1..now]);
    let by: Vec<_> = own.iter().chain(new_own).collect();
    let (mut joined, mut seen) = (Vec::new(), HashSet::new());
    for (version, rows) in versions(plan, old) {
        let mut all: BTreeMap<Vec<String>, Vec<(Vec<String>, usize)>> = BTreeMap::new();
        for (key, (row, _)) in cells(&rows, &by, &old.columns()[end]) {
            all.entry(key[own.len()..].to_vec()).or_default().push((key[..own.len()].to_vec(), row));
        }
        for (to, mut from) in all.into_iter().filter(|(_, from)| from.len() > 1) {
            from.sort_unstable();
            let example = (from.len(), from[0].1);
            // Where a scenario or a draft changes nothing, it only repeats what stands below it.
            let same = (to, from.into_iter().map(|f| f.0).collect::<Vec<_>>());
            if !plan.layers(base(&version)).iter().any(|l| *l != version && seen.contains(&(l.to_string(), same.clone()))) {
                joined.push((version.clone(), example));
            }
            seen.insert((version.clone(), same));
        }
    }
    let mut warnings = Vec::new();
    if let Some((version, (n, row))) = joined.iter().rev().max_by_key(|j| j.1.0) {
        let shown = |(f, c): (&Field, &Column)| match c.get(*row) {
            Value::Null => format!("{} {}", f.name, Limit::NOTHING),
            v => format!("{} {}", f.name, f.show(&v)),
        };
        // Nobody but its owner knows whose draft it is.
        let draft = if version == base(version) { "" } else { " in einem Entwurf" };
        let place: Vec<String> = std::iter::once(format!("version {}{draft}", base(version))).chain(fields[1..now].iter().zip(new_own).map(shown)).collect();
        let all: usize = joined.iter().map(|j| j.1.0).sum();
        let effect = format!("{} fallen zu {} zusammen, zum Beispiel {n} bei {}", count(all, "geplanter Wert", "geplante Werte"), joined.len(), place.join(", "));
        let open: Vec<String> = gone.iter().filter(|g| !plan.dropped.iter().any(|d| d.0 == **g)).cloned().collect();
        if !open.is_empty() {
            return Err(refused(format!(
                "ohne {} in 'merkmale': {effect}. Soll das so sein, dann ergänze dort 'entfallen: [{}]'. {KEPT}", names(&open), gone.join(", "))));
        }
        warnings.push(format!("ohne {}: {effect}. {KEPT}", names(&gone)));
    }

    // Entries that the form does not show because of a new `Merkmal`, or of what follows from it, would look as if they were lost.
    if !filled.is_empty() {
        let names_of = |all: &[Field]| all.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        let traits_now = names_of(traits);
        let kept: Vec<&str> = traits_now.iter().map(String::as_str).filter(|t| !filled.contains_key(*t)).collect();
        let known = Attributes::read(p, &kept, today(), db)?;
        let limits: Vec<_> = plan.filters.iter().filter(|(t, ..)| !known.names().any(|k| k == t)).cloned().collect();
        let gate = Gate::new(&Reach::All, &limits, p, &traits_now.iter().map(String::as_str).collect::<Vec<_>>(), today(), db)?;
        let across = traits.len() > 1 && traits.last().is_some_and(|f| filled.contains_key(&f.name));
        let is_shown = |row: usize| {
            let key: Vec<Value> = new_own.iter().map(|c| c.get(row)).collect();
            gate.holds(&key) && (!across || plan.shows(&key))
        };
        let all: Vec<usize> = (0..rows).collect();
        let by: Vec<_> = old.columns()[..1].iter().chain(by).collect();
        let hidden = cells(&all, &by, &old.columns()[end]).values().filter(|(row, _)| !is_shown(*row)).count();
        if hidden > 0 {
            let to: Vec<String> = filled.values().map(|v| format!("'{}'", if v.is_empty() { Limit::NOTHING } else { v })).collect();
            let all: Vec<String> = filled.keys().cloned().collect();
            let wanted: Vec<String> = all.iter().map(|n| format!("{n}: WERT")).collect();
            return Err(refused(format!(
                "{} {} neu in 'merkmale'. {} von vorher {} dort unter {}, und das zeigt die Planung nicht. Nenne mit 'bisher: {{{}}}' {}, \
                 den sie zeigt", names(&all), if all.len() == 1 { "ist" } else { "sind" }, count(hidden, "geplanter Wert", "geplante Werte"), if hidden == 1 { "stünde" } else { "stünden" }, to.join(", "),
                wanted.join(", "), if all.len() == 1 { "einen Wert" } else { "je einen Wert" })));
        }
    }

    // The old ones come last. Those without any value have nothing to keep.
    for (f, c) in had.iter().zip(old.columns()).filter(|(f, _)| !wanted.contains(f)) {
        if (0..rows).any(|r| c.get(r) != Value::Null) {
            fields.push(f.clone());
            columns.push(c.clone());
        }
    }
    let mut said = Vec::new();
    for (all, one, many) in [(&new, "ist neu", "sind neu"), (&back, "ist wieder da", "sind wieder da"), (&gone, "entfällt", "entfallen")] {
        if !all.is_empty() {
            said.push(format!("{} {}", names(all), if all.len() == 1 { one } else { many }));
        }
    }
    for n in &new {
        let to = if filled[n].is_empty() { Limit::NOTHING } else { &filled[n] };
        said.push(format!("die bisherigen Eingaben stehen bei '{n}' unter '{to}'"));
    }
    if said.is_empty() {
        said.push("andere Reihenfolge".into());
    }
    let last = |all: &[Field]| all.last().filter(|_| all.len() > 1).map(|f| f.name.clone());
    if let Some(across) = last(before).filter(|a| Some(a) != last(traits).as_ref()) {
        let locked = locks::values(name, &across, db);
        if locked > 0 {
            warnings.push(format!("{} von '{across}' {} nicht mehr, weil '{across}' nicht mehr in den Spalten steht. Sperre bei Bedarf die ganze Version",
                count(locked, "gesperrter Wert", "gesperrte Werte"), if locked == 1 { "gilt" } else { "gelten" }));
        }
    }
    let table = Table::new(Schema::new(fields), columns).map_err(storage)?;
    Ok(Carried { table, note: format!("Merkmale geändert: {}", said.join(", ")), warnings, before: before.to_vec(), filled })
}
