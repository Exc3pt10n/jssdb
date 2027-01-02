//! `Ansichten`: what somebody chose for a report or an overview, kept under a name of their own. Nobody else sees them,
//! and whoever opens one gets the numbers of today with the rights of today.

use crate::build::{edit_own, store};
use crate::model::Type;
use crate::runs::now;
use jssdb_persist::Store;
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Meaning, Value};

pub const VIEWS: &str = "plattform_ansichten";

/// For one person.
const MOST: usize = 200;
/// In characters.
const LONGEST_NAME: usize = 80;
/// Long enough for some hundred values in a filter.
const LONGEST_CHOICE: usize = 20_000;

/// The names of what a reader can choose, as `choice` in web.rs reads them, and the chart.
const KNOWN: [&str; 17] = [
    "diagramm", "stichtag", "zeile", "spalte", "filter", "wert", "ausser", "von", "bis", "zeitraum", "vor", "letzte", "in", "sortiert", "sortspalte", "richtung",
    "hoechstens",
];

fn schema() -> Vec<Field> {
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    ["nutzer", "art", "seite", "ansicht", "auswahl"].iter().map(|n| Type::TEXT.field(n, false)).chain([time.field("zeit", false)]).collect()
}

/// A view that somebody saved.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    /// `bericht` or `uebersicht`.
    pub kind: String,
    pub page: String,
    pub name: String,
    /// Pairs as they are sent, as a JSON list.
    pub choice: String,
}

/// What of a request is a choice. Everything else in it is not kept.
pub fn choice_in(sent: &[(String, String)]) -> Vec<(String, String)> {
    sent.iter().filter(|(n, _)| KNOWN.contains(&n.as_str())).cloned().collect()
}

/// The pairs of a choice that was kept.
pub fn pairs(choice: &str) -> Vec<(String, String)> {
    serde_json::from_str(choice).unwrap_or_default()
}

fn rows(user: &str, db: &Database) -> Vec<(usize, Saved)> {
    let Some(t) = db.table(VIEWS).filter(|t| t.schema().fields == schema()) else { return Vec::new() };
    let get = |t: &Table, c: usize, row: usize| if let Value::Utf8(v) = t.columns()[c].get(row) { v } else { String::new() };
    let own = (0..t.rows()).filter(|r| matches!(t.columns()[0].get(*r), Value::Utf8(u) if u == user));
    own.map(|r| (r, Saved { kind: get(t, 1, r), page: get(t, 2, r), name: get(t, 3, r), choice: get(t, 4, r) })).collect()
}

/// The views of somebody, by page and name.
pub fn of(user: &str, db: &Database) -> Vec<Saved> {
    let mut all: Vec<Saved> = rows(user, db).into_iter().map(|r| r.1).collect();
    all.sort_by(|a, b| (&a.kind, &a.page, a.name.to_lowercase(), &a.name).cmp(&(&b.kind, &b.page, b.name.to_lowercase(), &b.name)));
    all
}

/// Keep a choice under a name. One with the same name for the same page is replaced.
pub fn save(user: &str, kind: &str, page: &str, name: &str, choice: &[(String, String)], db: &mut Store) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > LONGEST_NAME || name.contains(char::is_control) {
        return Err(format!("der Name einer Ansicht hat 1 bis {LONGEST_NAME} Zeichen"));
    }
    if choice.is_empty() {
        return Err("es ist nichts ausgewählt, was sich speichern ließe".into());
    }
    let choice = serde_json::to_string(choice).map_err(|e| e.to_string())?;
    if choice.chars().count() > LONGEST_CHOICE {
        return Err("die Auswahl ist zu lang zum Speichern. Mit 'alle außer angekreuzten' wird ein langer Filter oft kurz".into());
    }
    let all = rows(user, db.database());
    let old = all.iter().find(|(_, s)| s.kind == kind && s.page == page && s.name == name).map(|(r, _)| *r);
    if old.is_none() && all.len() >= MOST {
        return Err(format!("du hast schon {MOST} Ansichten. Lösche zuerst eine"));
    }
    let row = [user, kind, page, name, &choice].map(|t| Value::Utf8(t.into())).into_iter().chain([Value::Int64(now())]).collect();
    let line = edit_own(VIEWS, schema(), old.map(|r| r..r + 1).into_iter().collect(), &[row], db.database())?;
    store(vec![line], db)
}

pub fn delete(user: &str, kind: &str, page: &str, name: &str, db: &mut Store) -> Result<(), String> {
    let old = rows(user, db.database()).into_iter().find(|(_, s)| s.kind == kind && s.page == page && s.name == name);
    let (r, _) = old.ok_or_else(|| format!("die Ansicht '{name}' gibt es nicht"))?;
    #[allow(clippy::single_range_in_vec_init)]
    let gone = vec![r..r + 1];
    let line = edit_own(VIEWS, schema(), gone, &[], db.database())?;
    store(vec![line], db)
}
