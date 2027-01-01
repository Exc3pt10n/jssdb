//! What was entered in a planning stays when its `merkmale` change.
//!
//! The journal keeps the columns of `Merkmale` that the planning no longer has behind its own. Nobody reads them there, so
//! the entries add up without them, and they are back in full once the model is as it was.

use crate::locks;
use crate::model::{Journal, Limit, Planning};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::collections::{BTreeMap, HashMap};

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

/// What is entered for each value of some columns, without what was taken back.
fn cells(rows: usize, by: &[&Column], sums: &Column) -> HashMap<Vec<String>, (usize, i128)> {
    let mut out: HashMap<Vec<String>, (usize, i128)> = HashMap::new();
    for row in 0..rows {
        let key = by.iter().map(|c| key(&c.get(row))).collect();
        let cell = out.entry(key).or_insert((row, 0));
        if let Value::Int64(v) = sums.get(row) {
            cell.1 += i128::from(v);
        }
    }
    out.retain(|_, c| c.1 != 0);
    out
}

/// Tells no value from a text that looks like it.
fn key(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { format!("={v}") }
}

/// Put the entries of `old` into the columns `wanted`. Refuses what would hide some of them or add some up that nobody has agreed to.
pub fn carry(name: &str, plan: &Planning, wanted: Vec<Field>, old: &Table, db: &Database) -> Result<Carried, String> {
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

    // What can no longer be told apart.
    // The new columns count as well, since one value of before may be divided by a `Merkmal` that is back.
    let parts = cells(rows, &old.columns()[..end].iter().chain(&columns[..now]).collect::<Vec<_>>(), &old.columns()[end]);
    let mut joined: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
    for (row, _) in parts.values() {
        joined.entry(columns[..now].iter().map(|c| key(&c.get(*row))).collect()).or_default().push(*row);
    }
    joined.retain(|_, all| all.len() > 1);
    let mut warnings = Vec::new();
    if let Some(example) = joined.values().max_by_key(|all| (all.len(), std::cmp::Reverse(all.iter().min().copied()))) {
        let row = example[0];
        let shown = |(f, c): (&Field, &Column)| match c.get(row) {
            Value::Null => format!("{} {}", f.name, Limit::NOTHING),
            v => format!("{} {}", f.name, f.show(&v)),
        };
        let place: Vec<String> = fields[..now].iter().zip(&columns).map(shown).collect();
        let all: usize = joined.values().map(Vec::len).sum();
        let effect = format!("{} fallen zu {} zusammen, zum Beispiel {} bei {}", count(all, "geplanter Wert", "geplante Werte"), joined.len(), example.len(), place.join(", "));
        let open: Vec<String> = gone.iter().filter(|g| !plan.dropped.iter().any(|d| d.0 == **g)).cloned().collect();
        if !open.is_empty() {
            return Err(refused(format!(
                "ohne {} in 'merkmale': {effect}. Soll das so sein, dann ergänze dort 'entfallen: [{}]'. {KEPT}", names(&open), gone.join(", "))));
        }
        warnings.push(format!("ohne {}: {effect}. {KEPT}", names(&gone)));
    }

    // Entries that the form does not show would look as if they were lost.
    for (i, f) in traits.iter().enumerate().filter(|(_, f)| filled.contains_key(&f.name)) {
        let ty = crate::model::Type { ty: f.ty, meaning: f.meaning };
        let limits: Vec<&Limit> = plan.filters.iter().filter(|(t, ..)| *t == f.name).map(|(.., l)| l).collect();
        let across = i + 1 == traits.len() && traits.len() > 1;
        let is_shown = |v: &Value| limits.iter().all(|l| l.has(Some(v).filter(|v| **v != Value::Null), ty)) && (!across || plan.shows(std::slice::from_ref(v)));
        let hidden = parts.values().filter(|(row, _)| !is_shown(&columns[i + 1].get(*row))).count();
        if hidden > 0 {
            let to = if filled[&f.name].is_empty() { Limit::NOTHING } else { &filled[&f.name] };
            return Err(refused(format!(
                "'{0}' ist neu in 'merkmale'. {1} von vorher stünden dort unter '{to}', und das zeigt die Planung nicht. Nenne mit 'bisher: {{{0}: WERT}}' einen Wert, \
                 den sie zeigt", f.name, count(hidden, "geplanter Wert", "geplante Werte"))));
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
