//! Turns deliveries into the tables of the model. Everything is computed first and stored last.

use crate::check::columns;
use crate::csv;
use crate::database::rows_for;
use crate::model::{Journal, Kind, Planning, Project, Table, Type, Update};
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Value};
use std::collections::HashMap;
use std::ops::Range;

/// Columns that `Rohdaten` have besides those of the file.
pub const DELIVERY: &str = "ladung";
pub const CHECKSUM: &str = "pruefsumme";

/// The columns of a table. `None` if it uses an unknown `Merkmal`.
pub fn table_schema(p: &Project, t: &Table) -> Option<Vec<Field>> {
    if t.kind == Kind::Raw {
        let own = [Type::INTEGER.field(DELIVERY, false), Type::TEXT.field(CHECKSUM, false)];
        return Some(own.into_iter().chain(t.fields.iter().map(|f| f.ty.field(&f.name, true))).collect());
    }
    let mut fields = Vec::new();
    for (names, nullable) in [(&t.key, t.kind == Kind::Movements), (&t.attributes, true)] {
        for (n, _) in names {
            fields.push(p.traits.get(n)?.ty.field(n, nullable));
        }
    }
    fields.extend(t.fields.iter().map(|f| f.ty.field(&f.name, true)));
    Some(fields)
}

/// The columns of the table with what was entered. `None` if the model is not valid.
pub fn journal_schema(p: &Project, plan: &Planning) -> Option<Vec<Field>> {
    let mut fields = vec![Type::TEXT.field(Journal::VERSION, false)];
    for (n, _) in &plan.traits {
        fields.push(p.traits.get(n)?.ty.field(n, true));
    }
    let measure = |t: &Table| t.fields.iter().find(|f| f.name == plan.measure.0).map(|f| f.ty);
    let mut tables = p.views.get(&plan.view.0)?.tables.iter().filter_map(|(t, _)| p.tables.get(t));
    fields.push(tables.find_map(measure)?.field(Journal::DIFFERENCE, false));
    fields.push(Type::TEXT.field(Journal::USER, false));
    let time = Type { ty: DataType::Int64, meaning: jssdb_types::Meaning::Timestamp };
    fields.push(time.field(Journal::TIME, false));
    Some(fields)
}

/// What a run does to one table.
#[derive(Debug)]
pub struct Change {
    pub table: String,
    /// Rows before, or `None` if the table is new.
    pub before: Option<usize>,
    pub after: usize,
    pub note: String,
    /// The new content, unless it stays the same.
    content: Option<jssdb_storage::Table>,
}

/// FNV-1a with 128 bits. Recognizes a file that was delivered before; it is no protection
/// against someone who makes up a file with the same sum.
fn checksum(bytes: &[u8]) -> String {
    let mix = |h: u128, b: &u8| (h ^ u128::from(*b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    format!("{:032x}", bytes.iter().fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d, mix))
}

/// Rows, delivery number and checksum of each delivery.
fn deliveries(t: &jssdb_storage::Table) -> Vec<(Range<usize>, i64, String)> {
    let column = |n| t.schema().index_of(n).map(|i| &t.columns()[i]);
    let (Some(numbers), Some(sums)) = (column(DELIVERY), column(CHECKSUM)) else { return Vec::new() };
    let mut out: Vec<(Range<usize>, i64, String)> = Vec::new();
    for row in 0..t.rows() {
        let Value::Int64(n) = numbers.get(row) else { continue };
        match out.last_mut() {
            Some((rows, last, _)) if *last == n => rows.end = row + 1,
            _ => out.push((row..row + 1, n, sums.get(row).to_string())),
        }
    }
    out
}

fn storage(e: jssdb_types::Error) -> String {
    e.to_string()
}

/// Add a delivery to the `Rohdaten`, if it is new, and follow changes of the model.
fn load_raw(p: &Project, name: &str, t: &Table, old: Option<&jssdb_storage::Table>) -> Result<Change, String> {
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let path = p.root.join(&t.file);
    let bytes = match std::fs::read(&path) {
        Ok(b) => Some(b),
        // Old deliveries remain usable when the file is gone.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && old.is_some() => None,
        Err(e) => return Err(format!("{}: nicht lesbar: {e}", t.file)),
    };
    let sum = bytes.as_ref().map(|b| checksum(b));
    let before = old.map(jssdb_storage::Table::rows);
    let done = |note: String, content: Option<jssdb_storage::Table>| {
        let after = content.as_ref().map_or(before.unwrap_or(0), jssdb_storage::Table::rows);
        Ok(Change { table: name.into(), before, after, note, content })
    };
    let known = old.map(deliveries).unwrap_or_default();
    let read = |number: i64| -> Result<Vec<Vec<Value>>, String> {
        let (Some(b), Some(s)) = (&bytes, &sum) else { return Ok(Vec::new()) };
        let rows = csv::read(b, &t.format, &t.fields).map_err(|e| format!("{}: {e}", t.file))?;
        let own = [Value::Int64(number), Value::Utf8(s.clone())];
        Ok(rows.into_iter().map(|r| own.iter().cloned().chain(r).collect()).collect())
    };
    let same = known.iter().find(|d| Some(&d.2) == sum.as_ref()).map(|d| d.1);
    let next = known.iter().map(|d| d.1).max().unwrap_or(0) + 1;
    let Some(old) = old else {
        return done("erste Lieferung".into(), Some(jssdb_storage::Table::from_rows(fields, &read(1)?).map_err(storage)?));
    };
    if old.schema().fields == fields {
        return match (&sum, same) {
            (None, _) => done("keine Datei da, bisherige Lieferungen bleiben".into(), None),
            (_, Some(n)) => done(format!("Datei ist schon Lieferung {n}"), None),
            _ => {
                let mut table = old.clone();
                table.append(&jssdb_storage::Table::from_rows(fields, &read(next)?).map_err(storage)?).map_err(storage)?;
                done(format!("Lieferung {next}"), Some(table))
            }
        };
    }
    // The model has changed. What the file still holds is read anew, the rest must fit.
    let mut rows = Vec::new();
    for (range, number, _) in &known {
        if same == Some(*number) {
            rows.extend(read(*number)?);
            continue;
        }
        for f in &old.schema().fields {
            if !fields.contains(f) {
                return Err(format!(
                    "{name}: die Spalte '{}' ({}) wurde entfernt oder geändert, aber Lieferung {number} liegt nur noch in \
                     der Datenbank und ginge verloren. Lass die Spalte, wie sie war, oder gib der Tabelle einen neuen Namen",
                    f.name, f.type_name()));
            }
        }
        let place = |f: &Field| old.schema().index_of(&f.name).map(|i| &old.columns()[i]);
        let places: Vec<_> = fields.iter().map(place).collect();
        rows.extend(range.clone().map(|r| places.iter().map(|c| c.map_or(Value::Null, |c| c.get(r))).collect()));
    }
    if same.is_none() && sum.is_some() {
        rows.extend(read(next)?);
    }
    done("Spalten geändert".into(), Some(jssdb_storage::Table::from_rows(fields, &rows).map_err(storage)?))
}

/// A value of a key. Keys hold no floating-point numbers.
#[derive(PartialEq, Eq, Hash)]
enum Part {
    Number(i64),
    Text(String),
    Bool(bool),
    Other,
}

fn part(v: &Value) -> Part {
    match v {
        Value::Int64(n) => Part::Number(*n),
        Value::Utf8(s) => Part::Text(s.clone()),
        Value::Bool(b) => Part::Bool(*b),
        _ => Part::Other,
    }
}

/// The rows of a `Bestand`, one per key.
struct State<'a> {
    t: &'a Table,
    schema: Vec<Field>,
    rows: Vec<Vec<Value>>,
    /// Row and the delivery that wrote it last.
    places: HashMap<Vec<Part>, (usize, usize)>,
}

impl State<'_> {
    fn add(&mut self, new: &jssdb_storage::Table, delivery: usize) -> Result<(), String> {
        let keys = self.t.key.len();
        let first_measure = keys + self.t.attributes.len();
        for r in 0..new.rows() {
            let row: Vec<Value> = new.columns().iter().map(|c| c.get(r)).collect();
            let key = row[..keys].iter().map(part).collect();
            let (at, last) = *self.places.entry(key).or_insert((self.rows.len(), delivery));
            if at == self.rows.len() {
                self.rows.push(row);
                continue;
            }
            let old = &mut self.rows[at];
            for (i, v) in row.into_iter().enumerate().skip(keys) {
                let adds = i >= first_measure && self.t.fields[i - first_measure].update == Update::Add;
                if adds {
                    old[i] = sum(&old[i], &v).ok_or_else(|| format!("'{}' wird zu groß", self.schema[i].name))?;
                } else if last == delivery && old[i] != v {
                    let show = |v: &Value, i: usize| self.schema[i].show(v);
                    let key: Vec<_> = (0..keys).map(|k| format!("{} {}", self.schema[k].name, show(&old[k], k))).collect();
                    return Err(format!(
                        "in einer Lieferung stehen zu {} zwei Werte für '{}': {} und {}. Entweder fehlt dem Schlüssel ein \
                         Merkmal, oder die Kennzahl gehört auf 'addieren'",
                        key.join(", "), self.schema[i].name, show(&old[i], i), show(&v, i)));
                } else {
                    old[i] = v;
                }
            }
            if let Some(p) = self.places.get_mut(&self.rows[at][..keys].iter().map(part).collect::<Vec<_>>()) {
                p.1 = delivery;
            }
        }
        Ok(())
    }
}

/// NULL counts as nothing. `None` on overflow.
fn sum(a: &Value, b: &Value) -> Option<Value> {
    Some(match (a, b) {
        (Value::Null, v) | (v, Value::Null) => v.clone(),
        (Value::Int64(a), Value::Int64(b)) => Value::Int64(a.checked_add(*b)?),
        (Value::Float64(a), Value::Float64(b)) => Value::Float64(a + b),
        _ => return None,
    })
}

/// Fill a table from its query, which runs once for each delivery in turn.
fn derive(p: &Project, name: &str, t: &Table, reads: &[String], db: &Database) -> Result<jssdb_storage::Table, String> {
    let schema = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let mut db = db.clone();
    db.insert(name, jssdb_storage::Table::from_rows(schema.clone(), &[]).map_err(storage)?);
    let (file, sql) = &t.sql;
    let wrong = |m: String| format!("{file}: {m}");
    let names = crate::database::describe(sql, &db).map_err(|e| wrong(e.to_string()))?.columns;
    debug_assert_eq!(names.len(), columns(t).len());
    let raw = reads.iter().find(|r| p.tables.get(*r).is_some_and(|t| t.kind == Kind::Raw));
    let mut all = db.table(name).cloned().ok_or("die Tabelle fehlt")?;
    let mut state = State { t, schema: schema.clone(), rows: Vec::new(), places: HashMap::new() };
    let mut run = |db: &Database, delivery: usize| -> Result<(), String> {
        let rows = rows_for(name, &names, sql, db).map_err(wrong)?;
        match t.kind {
            Kind::State => state.add(&rows, delivery).map_err(wrong),
            _ => all.append(&rows).map_err(storage),
        }
    };
    match raw.and_then(|r| db.table(r).cloned().map(|t| (r, t))) {
        None => run(&db, 0)?,
        Some((r, source)) => {
            for (i, (rows, ..)) in deliveries(&source).into_iter().enumerate() {
                db.insert(r, source.select(&[rows]).map_err(storage)?);
                run(&db, i)?;
            }
        }
    }
    match t.kind {
        Kind::State => jssdb_storage::Table::from_rows(schema, &state.rows).map_err(storage),
        _ => Ok(all),
    }
}

/// Compute what a run would change. The project must have passed `check`.
pub fn compute(p: &Project, db: &Database) -> Result<Vec<Change>, String> {
    let mut db = db.clone();
    let mut changes = Vec::new();
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
        changes.push(load_raw(p, name, t, db.table(name))?);
        if let Some(t) = changes.last().and_then(|c| c.content.clone()) {
            db.insert(name, t);
        }
    }
    for (name, reads) in p.order().map_err(|n| format!("diese Tabellen lesen sich im Kreis: {}", n.join(", ")))? {
        let table = derive(p, name, &p.tables[name], &reads, &db)?;
        let before = db.table(name).map(jssdb_storage::Table::rows);
        let after = table.rows();
        db.insert(name, table.clone());
        changes.push(Change { table: name.into(), before, after, note: "neu berechnet".into(), content: Some(table) });
    }
    for (name, plan) in &p.plannings {
        let (journal, schema) = (Journal::table(name), journal_schema(p, plan).ok_or("das Modell ist nicht gültig")?);
        match db.table(&journal) {
            None => {
                let content = Some(jssdb_storage::Table::from_rows(schema, &[]).map_err(storage)?);
                changes.push(Change { table: journal, before: None, after: 0, note: "für Eingaben".into(), content });
            }
            Some(t) if t.schema().fields != schema && t.rows() > 0 => {
                return Err(format!(
                    "planungen/{name}.yaml: die Merkmale oder der Typ der Kennzahl passen nicht mehr zu den {} Eingaben, die es \
                     schon gibt. Nimm die Änderung zurück oder gib der Planung einen neuen Namen", t.rows()));
            }
            Some(t) if t.schema().fields != schema => {
                let content = Some(jssdb_storage::Table::from_rows(schema, &[]).map_err(storage)?);
                changes.push(Change { table: journal, before: Some(0), after: 0, note: "Spalten geändert".into(), content });
            }
            Some(_) => {}
        }
    }
    Ok(changes)
}

/// Store what was computed, one table after the other. If that is interrupted, some tables are
/// new and some old, and the next run puts it right, because it starts from the deliveries.
pub fn store(changes: Vec<Change>, store: &mut Store) -> Result<(), String> {
    for c in changes {
        let Some(table) = c.content else { continue };
        let mut one = Database::default();
        one.insert(&c.table, table);
        one.encode_text();
        let table = one.remove(&c.table).ok_or("die Tabelle fehlt")?;
        let done = match store.database().table(&c.table) {
            None => store.create_table(&c.table, table),
            Some(_) => store.replace_table(&c.table, table),
        };
        done.map_err(|e| format!("{}: {e}", c.table))?;
    }
    Ok(())
}
