//! `Rohdaten` that came from a server as test data. They stand in the place of the sources, which
//! this computer often does not even have.

use super::*;
use crate::runs::now;
use std::collections::BTreeSet;

/// Which tables these are, and where they came from.
pub const TESTS: &str = "plattform_testdaten";

fn schema() -> Vec<Field> {
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    vec![Type::TEXT.field("tabelle", false), Type::TEXT.field("server", false), time.field("geholt", false)]
}

/// Name, server and time of each.
pub fn read(db: &Database) -> Vec<(String, String, i64)> {
    let Some(t) = db.table(TESTS).filter(|t| t.schema().fields == schema()) else { return Vec::new() };
    let row = |r: usize| match [0, 1, 2].map(|c| t.columns()[c].get(r)) {
        [Value::Utf8(name), Value::Utf8(server), Value::Int64(time)] => Some((name, server, time)),
        _ => None,
    };
    (0..t.rows()).filter_map(row).collect()
}

pub fn names(db: &Database) -> BTreeSet<String> {
    read(db).into_iter().map(|t| t.0).collect()
}

/// The rows of `TESTS` and `STATE` when these tables get other content than any run gave them.
fn other(db: &Database, tests: Vec<(String, String, i64)>, changed: &BTreeSet<String>) -> [(Vec<Field>, Vec<Vec<Value>>); 2] {
    let mut bases = read_bases(db);
    for name in changed {
        if let Some(b) = bases.get_mut(name) {
            *b = Basis { definition: String::new(), version: b.version + 1, delivery: 0, rows: 0, ..b.clone() };
        }
    }
    let row = |(name, server, time)| vec![Value::Utf8(name), Value::Utf8(server), Value::Int64(time)];
    [(schema(), tests.into_iter().map(row).collect()), (state_schema(), base_rows(&bases))]
}

/// Put test data in the place of what the `Rohdaten` had.
pub fn put(tables: Vec<(String, Stored)>, server: &str, to: &mut Store) -> Result<(), String> {
    load_own(to.database())?;
    let db = to.database();
    let new: BTreeSet<String> = tables.iter().map(|t| t.0.clone()).collect();
    let mut tests: Vec<_> = read(db).into_iter().filter(|t| !new.contains(&t.0)).collect();
    tests.extend(new.iter().map(|n| (n.clone(), server.to_string(), now())));
    let [tests, state] = other(db, tests, &new);
    let mut changes = vec![own_table(TESTS, tests.0, &tests.1, db, "")?, own_table(STATE, state.0, &state.1, db, "")?];
    changes.extend(tables.into_iter().map(|(table, t)| {
        let before = db.table(&table).map(Stored::rows);
        Change { table, before, after: t.rows(), note: String::new(), warnings: Vec::new(), work: Work::default(), what: What::All(t) }
    }));
    super::store(changes, to)
}

/// Take all test data away, so that the next run reads the sources again.
pub fn remove(to: &mut Store) -> Result<BTreeSet<String>, String> {
    load_own(to.database())?;
    let db = to.database();
    let gone = names(db);
    let [_, state] = other(db, Vec::new(), &gone);
    let state = Stored::from_rows(state.0, &state.1).map_err(storage)?;
    let there: Vec<_> = gone.iter().filter(|n| db.table(n).is_some()).map(|n| (n.clone(), None)).collect();
    let marks = db.table(TESTS).map(|_| (TESTS.to_string(), None));
    to.switch_tables(there.into_iter().chain(marks).chain([(STATE.to_string(), Some(state))]).collect()).map_err(|e| format!("nicht gespeichert: {e}"))?;
    Ok(gone)
}

/// Test data stay as they are, whatever the sources say, but follow the columns of the model.
pub(super) fn load(p: &Project, name: &str, t: &Table, old: Option<&Stored>, bases: &mut Bases, room: Room) -> Result<Change, String> {
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let old = old.ok_or_else(|| format!("{name}: die Testdaten fehlen in der Datenbank. Hole sie noch einmal"))?;
    let new_definition = definition(t, &fields);
    let basis = bases.get(name).cloned();
    let same = old.schema().fields == fields && basis.as_ref().is_some_and(|b| b.definition == new_definition && b.rows == old.rows() as i64);
    let version = basis.map_or(1, |b| b.version);
    let delivery = deliveries(old)?.iter().map(|d| d.1).max().unwrap_or(0);
    let mut c = Change {
        table: name.into(), before: Some(old.rows()), after: old.rows(), note: "Testdaten vom Server".into(), warnings: Vec::new(), work: Work::default(), what: What::Nothing,
    };
    if !same {
        // They came for another model, or are new.
        let (kept, columns): (Vec<_>, Vec<_>) = old.schema().fields.iter().cloned().zip(old.columns().iter().cloned()).filter(|(f, _)| fields.contains(f)).unzip();
        let lacks: Vec<&str> = fields.iter().filter(|f| !kept.contains(f)).map(|f| f.name.as_str()).collect();
        if !lacks.is_empty() {
            c.warnings.push(format!("{name}: {} ist in den Testdaten leer, denn das Modell auf dem Server hatte das noch nicht", lacks.join(", ")));
        }
        if old.schema().fields != fields {
            let mut all = Gather::new(fields, room);
            all.stored(&Stored::new(Schema::new(kept), columns).map_err(storage)?, Range { start: 0, end: old.rows() })?;
            c.what = What::All(all.finish()?);
        }
    }
    bases.insert(name.into(), Basis { definition: new_definition, version: version + i64::from(!same), delivery, reads: String::new(), rows: old.rows() as i64 });
    Ok(c)
}
