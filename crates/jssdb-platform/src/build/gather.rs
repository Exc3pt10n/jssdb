//! Collects the rows of a new content of `Rohdaten`. What there is no room for in memory goes to a temporary file.

use super::*;
use jssdb_storage::{Part, Room, Spool};

/// So many rows wait as single values until they become part of columns.
const AT_ONCE: usize = 1 << 15;

pub struct Gather<'a> {
    /// All columns of the table. The first `OWN` say from which delivery a row is.
    fields: Vec<Field>,
    spool: Spool<'a>,
    parts: Vec<Vec<Part>>,
    /// Without the first `OWN` columns.
    waiting: Vec<Vec<Value>>,
    /// Rows since `delivered`, and all.
    new: usize,
    rows: usize,
}

const OWN: usize = 2;

impl<'a> Gather<'a> {
    pub fn new(fields: Vec<Field>, room: Room<'a>) -> Gather<'a> {
        let parts = fields.iter().map(|_| Vec::new()).collect();
        Gather { fields, spool: Spool::new(room), parts, waiting: Vec::new(), new: 0, rows: 0 }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Add a row of the delivery that `delivered` will name.
    pub fn push(&mut self, row: Vec<Value>) -> Result<(), String> {
        self.waiting.push(row);
        (self.new, self.rows) = (self.new + 1, self.rows + 1);
        if self.waiting.len() < AT_ONCE { Ok(()) } else { self.flush() }
    }

    fn flush(&mut self) -> Result<(), String> {
        if self.waiting.is_empty() {
            return Ok(());
        }
        let table = Stored::from_rows(self.fields[OWN..].to_vec(), &self.waiting).map_err(storage)?;
        self.waiting.clear();
        self.spool.put_table(&table, &mut self.parts[OWN..]).map_err(storage)
    }

    /// The rows since the last call are from this delivery.
    pub fn delivered(&mut self, number: i64, sum: &str) -> Result<(), String> {
        self.flush()?;
        let own = [Value::Int64(number), Value::Utf8(sum.into())];
        for ((f, v), parts) in self.fields.iter().zip(&own).zip(&mut self.parts) {
            parts.extend(self.spool.repeat(f.ty, v, self.new).map_err(storage)?);
        }
        self.new = 0;
        Ok(())
    }

    /// Add rows of a table as they are. Columns that it lacks are empty.
    pub fn stored(&mut self, t: &Stored, rows: Range<usize>) -> Result<(), String> {
        debug_assert_eq!(self.new, 0);
        for from in rows.clone().step_by(AT_ONCE) {
            let piece = from..rows.end.min(from + AT_ONCE);
            for (f, parts) in self.fields.iter().zip(&mut self.parts) {
                match t.schema().index_of(&f.name) {
                    None => parts.extend(self.spool.repeat(f.ty, &Value::Null, piece.len()).map_err(storage)?),
                    Some(i) => {
                        let one = Stored::new(jssdb_types::Schema::new(vec![f.clone()]), t.read_rows(&[i], std::slice::from_ref(&piece)).map_err(storage)?);
                        self.spool.put_table(&one.map_err(storage)?, std::slice::from_mut(parts)).map_err(storage)?;
                    }
                }
            }
        }
        self.rows += rows.len();
        Ok(())
    }

    pub fn finish(self) -> Result<Stored, String> {
        debug_assert_eq!(self.new, 0);
        self.spool.table(self.fields, self.parts, 4).map_err(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::read;
    use std::fs;

    /// Every step gives the same tables with and without room.
    #[test]
    fn deliveries_without_room_become_the_same_tables() {
        let root = std::env::temp_dir().join(format!("jssdb-gather-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |file: &str, text: &str| {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), text).unwrap();
        };
        write("merkmale/kunde.yaml", "merkmal: kunde\ntyp: text\n");
        write("merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\n");
        let raw = |more: &str| {
            format!("tabelle: roh\nart: rohdaten\ndatei: daten/a_*.csv\ntrennzeichen: ';'\ndezimalzeichen: ','\nfalsche_zeilen: aussortieren\n\
                felder: {{kunde: text, monat: ganzzahl, menge: 'dezimal(18,2)'{more}}}\n")
        };
        write("tabellen/roh.yaml", &raw(""));
        write("tabellen/ganz.yaml", "tabelle: ganz\nart: rohdaten\ndatei: daten/ganz.csv\nlieferung: vollstaendig\nfelder: {kunde: text, ort: text}\n");
        write("tabellen/umsatz.yaml", "tabelle: umsatz\nart: bewegungen\nmerkmale: [kunde, monat]\nkennzahlen: {menge: 'dezimal(18,2)'}\naus: umsatz.sql\n");
        write("umsatz.sql", "SELECT kunde, monat, menge FROM roh");
        write("tabellen/je_kunde.yaml", "tabelle: je_kunde\nart: bestand\nschluessel: kunde\nkennzahlen: {menge: 'dezimal(18,2)'}\naus: je_kunde.sql\n");
        write("je_kunde.sql", "SELECT kunde, SUM(menge) AS menge FROM umsatz WHERE kunde IS NOT NULL GROUP BY kunde");
        let delivery = |seed: usize, n: usize| {
            let row = |i: usize| match i % 1000 {
                7 => format!("Kunde {i};{};viel;x\n", seed),
                8 => format!("\"Mü;ller\n{}\";{seed};;\"\"\n", i % 5),
                9 => format!(";{seed};1.234,5;ä\n"),
                _ => format!("Kunde {};{seed};{},25;n{i}\n", i * 7 % 300, i % 97),
            };
            std::iter::once("kunde;monat;menge;notiz\n".to_string()).chain((0..n).map(row)).collect::<String>()
        };
        let mut stores = [0, usize::MAX].map(|room| {
            let mut s = Store::open(root.join(format!("db{room}"))).unwrap();
            s.set_room(room);
            s
        });
        let mut step = |what: &str, load: Load| {
            let p = read(&root).unwrap();
            let all = stores.each_mut().map(|s| {
                let changes = compute(&p, s.database(), load, &Progress::default()).unwrap();
                store(changes, s).unwrap();
                let names = ["roh", "ganz", "umsatz", "je_kunde", ERRORS, STATE];
                names.map(|n| {
                    let t = s.database().table(n).unwrap();
                    let mut rows = rows_at(t, &pieces(t.rows()).collect::<Vec<_>>()).unwrap();
                    if ["umsatz", "je_kunde"].contains(&n) {
                        // A query without ORDER BY yields them in any order.
                        rows.sort_by_key(|r| format!("{r:?}"));
                    }
                    (t.schema().clone(), rows)
                })
            });
            for (few, much) in all[0].iter().zip(&all[1]) {
                assert!(few == much, "{what}: {:?}", few.0);
            }
            let bad = all[0][4].1.len();
            (all[0][0].1.len(), bad)
        };
        write("daten/ganz.csv", "kunde,ort\nKunde 1,Köln\n");
        write("daten/a_1.csv", &delivery(1, 70_000));
        assert_eq!(step("first", Load::All), (69_930, 70));
        write("daten/a_2.csv", &delivery(2, 3000));
        write("daten/a_3.csv", &delivery(3, 40_000));
        write("daten/ganz.csv", "kunde,ort\nKunde 1,Bonn\nKunde 2,\n");
        assert_eq!(step("two more", Load::All), (69_930 + 2997 + 39_960, 113));
        assert_eq!(step("nothing new", Load::All).0, 112_887);
        // One file is gone, so its rows come from the table.
        fs::remove_file(root.join("daten/a_2.csv")).unwrap();
        write("tabellen/roh.yaml", &raw(", notiz: text"));
        write("daten/a_4.csv", &delivery(4, 10));
        assert_eq!(step("another column", Load::All).0, 112_887 + 7 + 2);
        assert_eq!(step("anew", Load::Anew).0, 112_896);
        drop(stores);
        fs::remove_dir_all(&root).unwrap();
    }
}
