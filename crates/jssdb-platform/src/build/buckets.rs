//! Large deliveries for a `Bestand`. Rows with the same key go into the same of several buckets, which may be on disk,
//! and then one bucket after the other is worked on as a small delivery would be.

use super::*;
use jssdb_storage::{Part as Piece, Spool, parallel};
use std::hash::{DefaultHasher, Hash, Hasher};

/// Rows looked at together.
const AT_ONCE: usize = 1 << 16;
/// So many rows always fit, and more threads would not help them much.
const FEW: usize = 1 << 18;
const MOST_BUCKETS: usize = 256;
/// So many ranges of removed rows are always listed.
const LISTED: usize = if cfg!(test) { 100 } else { 350_000 };

/// What new deliveries make of a `Bestand`.
pub struct Outcome {
    /// Where the rows are that `added` replaces.
    pub removed: Vec<Range<usize>>,
    pub added: Stored,
    /// The whole new content instead, if too many rows in too many places would have to be removed.
    pub whole: Option<Stored>,
    pub seen: Vec<Seen>,
}

/// How many bytes one row takes while it is a list of values with its key in a map.
fn row_bytes(t: &Stored) -> usize {
    let text = |c: &Column| if c.data_type() == DataType::Utf8 { 24 } else { 0 };
    240 + t.columns().iter().map(|c| 2 * size_of::<Value>() + text(c)).sum::<usize>()
}

/// Apply the deliveries `new` to the rows of `old`, if there are any already.
pub fn apply(t: &Table, schema: &[Field], series: bool, old: Option<&Stored>, new: Vec<Stored>, room: Room) -> Result<Outcome, String> {
    let rows: usize = new.iter().map(Stored::rows).sum();
    let threads = parallel::available().min(4);
    // Each new row may replace an old one.
    let bytes = new.iter().map(row_bytes).max().unwrap_or(0) * if old.is_some() { 2 } else { 1 };
    let most = (room.bytes / 2 / threads / bytes.max(1)).clamp(1 << 12, FEW);
    if rows <= most {
        return at_once(t, schema, series, old, &new);
    }
    in_buckets(t, schema, series, old, new, room, rows.div_ceil(most).clamp(2, MOST_BUCKETS))
}

fn at_once(t: &Table, schema: &[Field], series: bool, old: Option<&Stored>, new: &[Stored]) -> Result<Outcome, String> {
    let (mut state, mut removed) = (State::new(t, schema, series), Vec::new());
    if let Some(old) = old {
        let (places, rows) = affected(old, t.key.len(), new)?;
        removed = places;
        state = state.with(rows);
    }
    for (i, rows) in new.iter().enumerate() {
        state.add(rows, i)?;
    }
    let seen = std::mem::take(&mut state.seen);
    let added = Stored::from_rows(schema.to_vec(), &state.rows()).map_err(storage)?;
    Ok(Outcome { removed, added, whole: None, seen })
}

fn hash(key: &[Part]) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// The hashes of the keys of all rows. Keys are the first columns.
fn hashes(t: &Stored, keys: usize) -> Vec<u64> {
    let one = |r: usize| hash(&t.columns()[..keys].iter().map(|c| part(&c.get(r))).collect::<Vec<_>>());
    (0..t.rows()).map(one).collect()
}

/// Which hashes occur. Sometimes it says so of others, too.
struct Known(Vec<u64>);

impl Known {
    fn of(rows: usize) -> Known {
        // At most 256 MB. With more rows it only says more often that a hash occurs.
        Known(vec![0; (rows / 4).next_power_of_two().min(1 << 25)])
    }
    fn at(&self, hash: u64) -> (usize, u64) {
        // Its lower bits choose the bucket.
        ((hash >> 38) as usize & (self.0.len() - 1), 1 << (hash >> 32 & 63))
    }
    fn insert(&mut self, hash: u64) {
        let (word, bit) = self.at(hash);
        self.0[word] |= bit;
    }
    fn contains(&self, hash: u64) -> bool {
        let (word, bit) = self.at(hash);
        self.0[word] & bit != 0
    }
}

/// For each column its parts.
type Pieces = Vec<Vec<Piece>>;
/// The content of one bucket.
type Filled = (Vec<Field>, Pieces);

/// Rows that are spread over buckets.
struct Buckets {
    fields: Vec<Field>,
    /// Of each bucket.
    parts: Vec<Pieces>,
}

impl Buckets {
    fn new(fields: Vec<Field>, count: usize) -> Buckets {
        let parts = (0..count).map(|_| fields.iter().map(|_| Vec::new()).collect()).collect();
        Buckets { fields, parts }
    }

    /// Put each row of `t` into the bucket that `of` names, if it names any. Says how many rows each got.
    fn put(&mut self, t: &Stored, of: impl Iterator<Item = Option<usize>>, spool: &Spool) -> Result<Vec<usize>, String> {
        let mut places: Vec<Vec<usize>> = vec![Vec::new(); self.parts.len()];
        for (r, bucket) in of.enumerate() {
            if let Some(b) = bucket {
                places[b].push(r);
            }
        }
        for (rows, parts) in places.iter().zip(&mut self.parts).filter(|p| !p.0.is_empty()) {
            let some = t.select(&steps::ranges(rows.iter().copied())).map_err(storage)?;
            spool.put_table(&some, parts).map_err(storage)?;
        }
        Ok(places.iter().map(Vec::len).collect())
    }
}

/// Some rows of a table, in memory.
fn piece(t: &Stored, rows: &Range<usize>) -> Result<Stored, String> {
    if rows.is_empty() { t.select(&[]) } else { at(t, std::slice::from_ref(rows)) }.map_err(storage)
}

fn in_buckets(t: &Table, schema: &[Field], series: bool, old: Option<&Stored>, new: Vec<Stored>, room: Room, count: usize) -> Result<Outcome, String> {
    let (keys, threads) = (t.key.len(), parallel::available().min(4));
    // Half of the room is for the buckets that are being worked on.
    let (waiting, done) = (Spool::new(Room { bytes: room.bytes / 4, ..room }), Spool::new(Room { bytes: room.bytes / 4, ..room }));
    let mut known = Known::of(if old.is_some() { new.iter().map(Stored::rows).sum() } else { 0 });
    let mut fresh = Buckets::new(new[0].schema().fields.clone(), count);
    // For each delivery how many of its rows are in each bucket.
    let mut sizes = Vec::new();
    for table in &new {
        let mut size = vec![0; count];
        for rows in ranges(table.rows()) {
            let some = piece(table, &rows)?;
            let hashes = hashes(&some, keys);
            if old.is_some() {
                hashes.iter().for_each(|h| known.insert(*h));
            }
            let more = fresh.put(&some, hashes.iter().map(|h| Some(*h as u32 as usize % count)), &waiting)?;
            size.iter_mut().zip(more).for_each(|(s, m)| *s += m);
        }
        sizes.push(size);
    }
    // It is in the buckets now.
    drop(new);

    // Old rows that may have to be replaced, with their places.
    let mut stale = None;
    if let Some(old) = old {
        let mut fields = old.schema().fields.clone();
        fields.push(Field::new("", DataType::Int64, false));
        let mut buckets = Buckets::new(fields.clone(), count);
        let all: Vec<usize> = (0..keys).collect();
        for rows in ranges(old.rows()) {
            let columns = old.read_rows(&all, std::slice::from_ref(&rows)).map_err(storage)?;
            let some = Stored::new(Schema::new(schema[..keys].to_vec()), columns).map_err(storage)?;
            let hashes = hashes(&some, keys);
            let bucket = |h: &u64| known.contains(*h).then_some(*h as u32 as usize % count);
            if hashes.iter().all(|h| !known.contains(*h)) {
                continue;
            }
            let mut columns = piece(old, &rows)?.columns().to_vec();
            columns.push(Column::from_values(DataType::Int64, rows.map(|r| Value::Int64(r as i64))).map_err(storage)?);
            let some = Stored::new(Schema::new(fields.clone()), columns).map_err(storage)?;
            buckets.put(&some, hashes.iter().map(bucket), &waiting)?;
        }
        stale = Some(buckets);
    }

    let stale: Vec<_> = match stale {
        Some(b) => b.parts.into_iter().map(|p| Some((b.fields.clone(), p))).collect(),
        None => (0..count).map(|_| None).collect(),
    };
    let names = &fresh.fields;
    let work = |((b, parts), stale): ((usize, Pieces), Option<Filled>)| {
        let fresh = Stored::of_parts(names.clone(), parts).map_err(storage)?;
        let (mut state, mut gone) = (State::new(t, schema, series), Vec::new());
        if let Some((fields, parts)) = stale {
            let stale = Stored::of_parts(fields, parts).map_err(storage)?;
            let all: Vec<usize> = (0..keys).collect();
            let wanted = follow::keys(&fresh, &all).map_err(storage)?;
            let places = follow::rows_with(&stale, &all, &wanted).map_err(storage)?;
            let mut rows = rows_at(&stale, &places)?;
            gone = rows.iter_mut().filter_map(Vec::pop).filter_map(|v| if let Value::Int64(n) = v { Some(n as usize) } else { None }).collect();
            state = state.with(rows);
        }
        let mut from = 0;
        for (i, size) in sizes.iter().enumerate() {
            let rows = from..from + size[b];
            from = rows.end;
            // If all rows have the same key, they are all in this bucket.
            let step = if t.order.is_some() { rows.len().max(1) } else { AT_ONCE };
            for from in rows.clone().step_by(step) {
                state.add(&piece(&fresh, &(from..rows.end.min(from + step)))?, i)?;
            }
        }
        let seen = std::mem::take(&mut state.seen);
        let added = Stored::from_rows(schema.to_vec(), &state.rows()).map_err(storage)?;
        let mut parts: Pieces = schema.iter().map(|_| Vec::new()).collect();
        done.put_table(&added, &mut parts).map_err(storage)?;
        Ok::<_, String>((parts, gone, seen))
    };
    let results = parallel::map(fresh.parts.into_iter().enumerate().zip(stale), threads, work);

    let mut parts: Pieces = schema.iter().map(|_| Vec::new()).collect();
    let mut seen = vec![Seen::default(); sizes.len()];
    let mut stays = vec![true; old.map_or(0, Stored::rows)];
    for r in results {
        let (more, gone, s) = r?;
        parts.iter_mut().zip(more).for_each(|(p, m)| p.extend(m));
        gone.into_iter().for_each(|r| stays[r] = false);
        for (all, s) in seen.iter_mut().zip(s) {
            *all = Seen { rows: all.rows + s.rows, met: all.met + s.met, others: all.others + s.others };
        }
    }
    drop(waiting);
    let added = done.table(schema.to_vec(), parts, threads).map_err(storage)?;
    let removed = steps::ranges((0..stays.len()).filter(|r| !stays[*r]));
    let mut whole = None;
    // The database keeps a list of what was removed in memory.
    if let Some(old) = old && removed.len() > (room.bytes / 4 / 48).max(LISTED) {
        let rest = Spool::new(Room { bytes: 0, ..room });
        let mut parts: Pieces = schema.iter().map(|_| Vec::new()).collect();
        for rows in ranges(old.rows()) {
            let kept = steps::ranges(rows.filter(|r| stays[*r]));
            if !kept.is_empty() {
                rest.put_table(&at(old, &kept).map_err(storage)?, &mut parts).map_err(storage)?;
            }
        }
        let mut all = rest.table(schema.to_vec(), parts, threads).map_err(storage)?;
        all.append(&added).map_err(storage)?;
        whole = Some(all);
    }
    Ok(Outcome { removed, added, whole, seen })
}

fn ranges(rows: usize) -> impl Iterator<Item = Range<usize>> {
    (0..rows).step_by(AT_ONCE).map(move |r| r..rows.min(r + AT_ONCE))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Buckets, with and without room, make the same of deliveries as one map of all keys.
    #[test]
    fn buckets_change_nothing() {
        let root = std::env::temp_dir().join(format!("jssdb-buckets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |file: &str, text: &str| {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), text).unwrap();
        };
        write("merkmale/kunde.yaml", "merkmal: kunde\ntyp: text\n");
        write("merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\n");
        write("merkmale/ort.yaml", "merkmal: ort\ntyp: text\n");
        let model = |name: &str, more: &str| {
            write(&format!("tabellen/{name}.yaml"), &format!("tabelle: {name}\nart: bestand\nschluessel: [kunde, monat]\nfelder: [ort]\n{more}\
                kennzahlen: {{menge: {{typ: ganzzahl, aktualisieren: addieren}}, preis: {{typ: ganzzahl, aktualisieren: ueberschreiben}}}}\naus: {name}.sql\n"));
            write(&format!("{name}.sql"), &format!("SELECT kunde, monat, ort, menge, preis{} FROM roh", if more.is_empty() { "" } else { ", nr, weg" }));
        };
        write("tabellen/roh.yaml", "tabelle: roh\nart: rohdaten\ndatei: a.csv\nfelder: {kunde: text, monat: ganzzahl, ort: text, menge: ganzzahl, preis: ganzzahl, nr: ganzzahl, weg: ja_nein}\n");
        model("ohne", "");
        model("mit", "reihenfolge: nr\ngeloescht: weg\n");
        let p = crate::command::read(&root).unwrap();
        let mut seed = 5u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (seed >> 33) % n
        };
        for name in ["ohne", "mit"] {
            let t = &p.tables[name];
            let schema = table_schema(&p, t).unwrap();
            let guided = name == "mit";
            let mut fields = schema.clone();
            if guided {
                fields.extend([Field::new("nr", DataType::Int64, true), Field::new("weg", DataType::Bool, true)]);
            }
            for case in 0..6 {
                let mut delivery = |size: usize, keys: u64| {
                    let mut met = HashSet::new();
                    let rows = (0..size).filter_map(|i| {
                        let (k, m) = (next(keys), next(3) as i64);
                        // Without an order, a key that comes twice is a contradiction.
                        if !guided && !met.insert((k, m)) {
                            return None;
                        }
                        let customer = Value::Utf8(if k == 0 { String::new() } else { format!("K{k}") });
                        let mut row = vec![customer, Value::Int64(m), Value::Utf8(format!("O{}", next(9))), Value::Int64(next(100) as i64), Value::Int64(next(1000) as i64)];
                        if guided {
                            row.extend([Value::Int64(i as i64), Value::Bool(next(5) == 0)]);
                        }
                        Some(row)
                    });
                    Stored::from_rows(fields.clone(), &rows.collect::<Vec<_>>()).unwrap()
                };
                let base = at_once(t, &schema, true, None, &[delivery(3000, 2000)]).unwrap().added;
                let new = vec![delivery(4000, 3000), delivery(1, 10), delivery(2000, if case == 5 { 1 << 40 } else { 2500 })];
                let old = (case % 2 == 1).then_some(&base);
                let bytes = [0, usize::MAX, 0, 1 << 16, 1 << 20, usize::MAX][case];
                let one = at_once(t, &schema, true, old, &new).unwrap();
                let two = in_buckets(t, &schema, true, old, new, Room { bytes, dir: None }, [2, 3, 7, 64, 256, 5][case]).unwrap();
                let rows = |t: &Stored| {
                    let mut rows: Vec<_> = rows_at(t, &pieces(t.rows()).collect::<Vec<_>>()).unwrap().iter().map(|r| format!("{r:?}")).collect();
                    rows.sort();
                    rows
                };
                assert!(one.added.rows() > 1000);
                assert_eq!((rows(&one.added), &one.removed), (rows(&two.added), &two.removed), "{name} {case}");
                assert_eq!(restarted(t, true, &one.seen), restarted(t, true, &two.seen));
                assert_eq!(two.whole.is_some(), matches!(case, 3));
                if let Some(whole) = &two.whole {
                    let mut all = base.clone();
                    all.remove(&one.removed).unwrap();
                    all.append(&one.added).unwrap();
                    assert_eq!(rows(&all), rows(whole));
                }
            }
            // The same key with two values.
            if !guided {
                let twice = |n: i64| vec![Value::Utf8("K1".into()), Value::Int64(1), Value::Utf8("O".into()), Value::Int64(1), Value::Int64(n)];
                let new = Stored::from_rows(fields.clone(), &[twice(1), twice(2)]).unwrap();
                let [a, b] = [at_once(t, &schema, true, None, std::slice::from_ref(&new)), in_buckets(t, &schema, true, None, vec![new], Room { bytes: 0, dir: None }, 4)];
                assert!(a.as_ref().is_err_and(|e| e.contains("zwei Werte")) && a.err() == b.err());
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
