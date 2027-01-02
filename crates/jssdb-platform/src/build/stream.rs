//! `Rohdaten` that are a stream: each run adds the messages that came since the last one.

use super::*;
use crate::stream::{NUMBER, Positions, rows};

/// How far each table has read its stream.
pub const POSITIONS: &str = "plattform_positionen";

/// So many messages are taken at once, because they are in memory until they are stored.
const MOST: usize = 500_000;

const FROM_STREAM: &str = "strom:";

/// By table: the source and topic, and the positions there.
pub type AllPositions = BTreeMap<String, (String, Positions)>;

pub fn schema() -> Vec<Field> {
    ["tabelle", "strom", "teil", "position"].map(|n| Type::TEXT.field(n, false)).to_vec()
}

pub fn read_positions(db: &Database) -> AllPositions {
    let mut out = AllPositions::new();
    let Some(t) = db.table(POSITIONS).filter(|t| t.schema().fields == schema()) else { return out };
    for r in 0..t.rows() {
        let mut text = t.columns().iter().map(|c| if let Value::Utf8(s) = c.get(r) { s } else { String::new() });
        let mut next = || text.next().unwrap_or_default();
        let (table, stream, part, position) = (next(), next(), next(), next());
        out.entry(table).or_insert((stream, Positions::new())).1.insert(part, position);
    }
    out
}

pub fn position_rows(all: &AllPositions) -> Vec<Vec<Value>> {
    let row = |cells: [&String; 4]| cells.map(|c| Value::Utf8(c.clone())).to_vec();
    all.iter().flat_map(|(t, (s, parts))| parts.iter().map(move |(p, at)| row([t, s, p, at]))).collect()
}

/// Where a run keeps what it knows about all tables.
pub(super) struct Known<'a> {
    pub bases: &'a mut Bases,
    pub errors: &'a mut Errors,
    pub links: &'a mut Links,
    pub positions: &'a mut AllPositions,
}

pub(super) fn load_stream(p: &Project, (name, t): (&str, &Table), o: &Origin, topic: &Topic, old: Option<&Stored>, notes: &mut Notes, known: Known) -> Result<Change, String> {
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let new_definition = definition(t, &fields);
    let basis = known.bases.get(name).cloned();
    let (mut version, last) = basis.as_ref().map_or((1, 0), |b| (b.version, b.delivery));
    let same = basis.is_some_and(|b| b.definition == new_definition && old.is_some_and(|t| t.rows() as i64 == b.rows));
    let stream = format!("{}/{}", o.source, topic.name);
    let before_all = known.positions.get(name).filter(|(s, _)| *s == stream).map(|p| p.1.clone()).unwrap_or_default();
    // Another topic begins at its beginning, but the numbers go on.
    let number = known.positions.get(name).and_then(|(_, p)| p.get(NUMBER)).and_then(|n| n.parse().ok());
    let mut number: i64 = number.unwrap_or(0);
    let failed = |e: String| format!("Quelle '{}': {e}", o.source);
    let link = known.links.stream(&o.source).map_err(|e| format!("tabellen/{name}.yaml: {e}"))?;
    let again = link.read_again();
    let (is, not) = (link.word(), o.word());
    if is != not {
        return Err(format!("tabellen/{name}.yaml: die Quelle '{}' braucht '{is}' statt '{not}'", o.source));
    }
    if !again && old.is_some_and(|t| t.rows() > 0) && !known.positions.contains_key(name) {
        return Err(format!(
            "{name}: in der Datenbank steht nicht mehr, bis wohin der Strom gelesen ist ({POSITIONS}). Von vorn gelesen käme alles noch einmal dazu. \
             Nichts wurde gespeichert. Hol den letzten Stand aus der Sicherung, oder gib der Tabelle einen neuen Namen, dann liest sie den Strom von Anfang an"));
    }
    link.prepare(name, o, &t.fields);
    let mut from = before_all.clone();
    from.remove(NUMBER);
    if again && !same {
        from.clear();
    }

    let next = last + 1;
    let own = [Value::Int64(next), Value::Utf8(format!("{FROM_STREAM}{next}"))];
    let mut added = Stored::from_rows(fields.clone(), &[]).map_err(storage)?;
    let (mut bad, mut count, mut whole) = (Vec::new(), 0, None);
    let more = loop {
        let r = link.read(name, &topic.name, &from, MOST).map_err(failed)?;
        whole.get_or_insert(r.whole);
        count += r.messages.len();
        notes.warnings.extend(r.warnings.into_iter().map(failed));
        let mut new = Vec::new();
        for m in r.messages {
            let (good, wrong) = rows(&m, topic, &t.fields, &mut number);
            new.extend(good.into_iter().map(|r| own.iter().cloned().chain(r).collect::<Vec<_>>()));
            bad.extend(wrong);
        }
        added.append(&Stored::from_rows(fields.clone(), &new).map_err(storage)?).map_err(storage)?;
        from = r.positions;
        // Part of a copy would look like all of it.
        if !r.more || !again {
            break r.more;
        }
    };
    let whole = whole == Some(true) && again;
    let before = old.map(Stored::rows);
    let mut done = |note: String, version: i64, delivery: i64, what: What| {
        let after = match &what {
            What::Nothing => before.unwrap_or(0),
            What::All(t) => t.rows(),
            What::Part(_, t) => before.unwrap_or(0) + t.rows(),
        };
        known.bases.insert(name.into(), Basis { definition: new_definition.clone(), version, delivery, reads: String::new(), rows: after as i64 });
        Ok(Change { table: name.into(), before, after, note, warnings: Vec::new(), work: Work::default(), what })
    };
    if whole && same && before_all.iter().filter(|p| p.0 != NUMBER).eq(&from) {
        return done("die Quelle ist unverändert".into(), version, last, What::Nothing);
    }

    let aside = !bad.is_empty();
    if whole {
        // What was wrong before may be right by now.
        known.errors.retain(|k, _| k.0 != name);
    }
    set_aside((name, t), &o.title(topic), next, bad, added.rows(), known.errors, notes)?;
    from.insert(NUMBER.into(), number.to_string());
    known.positions.insert(name.into(), (stream, from));

    if whole {
        if old.is_some() {
            version += 1;
        }
        if added.rows() == 0 && before.is_some_and(|n| n > 0) {
            notes.warnings.push(failed(format!("die Quelle liefert keine Zeilen mehr, deshalb ist {name} jetzt leer")));
        }
        return done(format!("Lieferung {next}: vollständig gelesen, {count} Zeilen"), version, next, What::All(added));
    }
    // Messages may be gone from the broker by now, so what is here is never read anew.
    let kept = match old {
        Some(old) if !same => Some(keep(name, old, &fields)?),
        _ => None,
    };
    if kept.is_some() {
        version += 1;
    }
    let delivery = if added.rows() == 0 && !aside { last } else { next };
    let what = if again { "Änderungen" } else { "Nachrichten" };
    let mut note = match count {
        0 => format!("keine neuen {what}"),
        n => format!("Lieferung {next}: {n} {what}"),
    };
    if more {
        note += ", weitere holt der nächste Lauf";
        notes.warnings.push(format!("{name}: im Thema '{}' sind mehr als {MOST} neue Nachrichten. Der nächste Lauf holt weitere", topic.name));
    }
    let what = match (kept, old) {
        (Some(mut all), _) => {
            all.append(&added).map_err(storage)?;
            What::All(all)
        }
        (None, None) => What::All(added),
        _ if added.rows() == 0 => What::Nothing,
        _ => What::Part(Vec::new(), added),
    };
    done(note, version, delivery, what)
}

/// The rows that are here, with the columns that the model has now.
fn keep(name: &str, old: &Stored, fields: &[Field]) -> Result<Stored, String> {
    old.load().map_err(storage)?;
    if deliveries(old)?.iter().any(|d| !d.2.starts_with(FROM_STREAM)) {
        return Err(format!("{name}: in der Tabelle stehen Lieferungen aus einer anderen Quelle. Gib der Tabelle für den Strom einen neuen Namen"));
    }
    if let Some(f) = old.schema().fields.iter().find(|f| !fields.contains(f) && old.rows() > 0) {
        return Err(format!(
            "{name}: die Spalte '{}' ({}) wurde entfernt oder geändert, aber was darin steht, kommt aus dem Strom nicht noch einmal. \
             Lass die Spalte, wie sie war, oder gib der Tabelle einen neuen Namen", f.name, Type::of(f).name()));
    }
    let places: Vec<_> = fields.iter().map(|f| old.schema().index_of(&f.name)).collect();
    let cell = |r: usize| places.iter().map(|p| p.map_or(Value::Null, |c| old.columns()[c].get(r))).collect();
    Stored::from_rows(fields.to_vec(), &(0..old.rows()).map(cell).collect::<Vec<_>>()).map_err(storage)
}
