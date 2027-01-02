//! `Rohdaten` that follow a table through the log of its database: all of its rows first, and what changed afterwards.

use super::*;
use super::stream::Known;
use std::collections::BTreeSet;
use crate::csv::Format;
use crate::log::{Reader, name_there};
use crate::stream::{About, NUMBER, Positions};

/// What the checksum of such a delivery begins with.
const FROM_LOG: &str = "log:";

/// What `plattform_positionen` calls the stream of changes of a table.
pub(super) fn stream_of(o: &Origin, relation: &str) -> String {
    format!("{}/{relation}", o.source)
}

/// All tables of the model that follow this source.
fn readers(p: &Project, source: &str, tests: &BTreeSet<String>, positions: &AllPositions) -> Vec<Reader> {
    let of = |(name, t): (&String, &Table)| {
        let o = t.origin.as_ref().filter(|o| o.source == source && !tests.contains(name))?;
        let relation = o.log.clone()?;
        let from = positions.get(name).filter(|p| p.0 == stream_of(o, &relation)).map(|p| p.1.clone());
        let columns = t.fields.iter().filter(|f| f.message.is_none()).map(|f| f.heading.clone()).collect();
        Some(Reader { table: name.clone(), relation, columns, from })
    };
    p.tables.iter().filter_map(of).collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn load_log(
    p: &Project, (name, t): (&str, &Table), o: &Origin, relation: &str, old: Option<&Stored>, notes: &mut Notes, known: Known, tests: &BTreeSet<String>, room: Room,
) -> Result<Change, String> {
    let fields = table_schema(p, t).ok_or("das Modell ist nicht gültig")?;
    let new_definition = definition(t, &fields);
    let basis = known.bases.get(name).cloned();
    let (version, last) = basis.as_ref().map_or((1, 0), |b| (b.version, b.delivery));
    let same = basis.is_some_and(|b| b.definition == new_definition && old.is_some_and(|t| t.rows() as i64 == b.rows));
    if old.map(deliveries).transpose()?.unwrap_or_default().iter().any(|d| !d.2.starts_with(FROM_LOG)) {
        return Err(format!("{name}: in der Tabelle stehen Lieferungen aus einer anderen Quelle, die ersetzt würden. Gib der Tabelle für das Log einen neuen Namen"));
    }
    let stream = stream_of(o, relation);
    let before_all = known.positions.get(name).filter(|(s, _)| *s == stream).map(|p| p.1.clone());
    // The numbers go on, whatever happens.
    let number = known.positions.get(name).and_then(|(_, p)| p.get(NUMBER)).and_then(|n| n.parse().ok());
    let mut number: i64 = number.unwrap_or(0);
    let positions = &*known.positions;
    let log = known.links.log(&o.source, || readers(p, &o.source, tests, positions)).map_err(|e| format!("tabellen/{name}.yaml: {e}"))?;

    let (mut new, mut bad, format) = (Gather::new(fields.clone(), room), Vec::new(), Format::default());
    let heard = log.read(name, !same, &mut |row| {
        number += 1;
        let mut values = row.values.into_iter();
        let one = |f: &crate::model::Field| match f.message {
            Some(About::Number) => Ok(Value::Int64(number)),
            Some(About::Time) => Ok(row.time.map_or(Value::Null, Value::Int64)),
            Some(About::Gone) => Ok(Value::Bool(row.gone)),
            _ => crate::connect::cell(f, values.next().flatten().as_deref(), number as usize, &format),
        };
        match t.fields.iter().map(one).collect() {
            Ok(row) => new.push(row),
            Err(b) => {
                bad.push(b);
                Ok(())
            }
        }
    }).map_err(|e| format!("tabellen/{name}.yaml: Quelle '{}': {e}", o.source))?;

    let (next, count) = (last + 1, new.rows() + bad.len());
    let aside = !bad.is_empty();
    notes.warnings.extend(heard.warnings.into_iter().map(|w| format!("Quelle '{}': {w}", o.source)));
    if heard.whole {
        // What was wrong before may be right by now.
        known.errors.retain(|k, _| k.0 != name);
    }
    if heard.whole || count > 0 {
        set_aside((name, t), &format!("Quelle '{}', {relation}", o.source), next, bad, new.rows(), known.errors, notes)?;
    }
    let mut place: Positions = heard.positions;
    place.insert(NUMBER.into(), number.to_string());
    if before_all.as_ref() != Some(&place) {
        known.positions.insert(name.into(), (stream, place));
    }
    new.delivered(next, &format!("{FROM_LOG}{next}"))?;
    let added = new.finish()?;

    let before = old.map(Stored::rows);
    let (after, version, delivery, note, what) = match old {
        Some(old) if !heard.whole => {
            let mut note = match count {
                0 => "keine neuen Änderungen".to_string(),
                n => format!("Lieferung {next}: {n} Änderungen"),
            };
            if heard.more {
                note += ", weitere holt der nächste Lauf";
                notes.warnings.push(format!("{name}: im Log stehen noch mehr Änderungen. Der nächste Lauf holt weitere"));
            }
            let delivery = if added.rows() == 0 && !aside { last } else { next };
            let what = if added.rows() == 0 { What::Nothing } else { What::Part(Vec::new(), added.clone()) };
            (old.rows() + added.rows(), version, delivery, note, what)
        }
        _ => {
            if !heard.why.is_empty() {
                notes.warnings.push(format!("{name}: {}", heard.why));
            }
            let note = format!("Lieferung {next}: vollständig gelesen, {count} Zeilen");
            (added.rows(), version + i64::from(old.is_some()), next, note, What::All(added))
        }
    };
    known.bases.insert(name.into(), Basis { definition: new_definition, version, delivery, reads: String::new(), rows: after as i64 });
    Ok(Change { table: name.into(), before, after, note, warnings: Vec::new(), work: Work::default(), what })
}

/// Tell sources that nobody follows any more that they need not keep their log, and forget the positions there. What
/// cannot be told is said, because it fills the disk of the source.
pub(super) fn let_go(p: &Project, tests: &BTreeSet<String>, before: &AllPositions, positions: &mut AllPositions, links: &Links) -> Vec<String> {
    let follows = |name: &String, stream: &String| {
        let o = p.tables.get(name).and_then(|t| t.origin.as_ref()).filter(|_| !tests.contains(name));
        o.is_some_and(|o| o.log.as_ref().is_some_and(|r| stream_of(o, r) == *stream))
    };
    let source = |stream: &str| stream.split('/').next().unwrap_or_default().to_string();
    let gone: Vec<(String, String)> = before.iter().filter(|(name, (stream, at))| at.contains_key(crate::postgres::log::SLOT) && !follows(name, stream))
        .map(|(name, (stream, _))| (name.clone(), source(stream))).collect();
    let still: HashSet<&str> = p.tables.iter().filter(|(n, _)| !tests.contains(*n)).filter_map(|(_, t)| t.origin.as_ref()).filter(|o| o.log.is_some()).map(|o| o.source.as_str()).collect();
    let mut warnings = Vec::new();
    for (name, source) in gone {
        let place = before.get(&name).and_then(|(_, at)| at.get(crate::postgres::log::SLOT)).cloned().unwrap_or_default();
        // Whoever copied the project must not end what belongs to the original.
        let ours = name_there(&p.root, &source, true).is_ok_and(|n| n == place);
        if ours && !still.contains(source.as_str()) && let Err(e) = links.access(&source).and_then(|a| crate::log::end(&a, &place)) {
            warnings.push(format!("keine Tabelle liest mehr Änderungen aus der Quelle '{source}', aber das ließ sich dort nicht abmelden: {e}. Die Datenbank hebt ihr Log weiter für JSSDB auf, \
                bis ihre Platte voll ist. Ein Verwalter der Datenbank führt dort aus: SELECT pg_drop_replication_slot('{place}');"));
        }
        if positions.get(&name) == before.get(&name) {
            positions.remove(&name);
        }
    }
    warnings
}
