//! Tables that hold changes instead of rows: which columns say what became of a row, as the data
//! services and the replication server of SAP write them.

use crate::csv::Record;
use crate::odata::{COUNTER, MODE};
use std::collections::BTreeSet;

/// What follows from the columns that say something about the change, not about the thing.
pub struct Changes {
    /// Those columns: heading, field of the `Rohdaten` and its type. They are no part of the model.
    pub columns: Vec<(String, &'static str, &'static str)>,
    /// When a row says that something is gone, in SQL.
    pub gone: String,
    /// Which rows count at all.
    pub only: Option<String>,
    /// The field with the time of the change, if only later ones can be asked for.
    pub since: Option<&'static str>,
    pub questions: Vec<String>,
}

const FLAG: &str = "aenderung";
const TIME: &str = "geaendert_am";

/// `numbers` says whether a column holds whole numbers, dates or times.
pub fn find(records: &[Record], numbers: impl Fn(usize) -> bool) -> Option<Changes> {
    let head: Vec<String> = records.first()?.values.iter().map(|h| h.trim().to_uppercase()).collect();
    let heading = |i: usize| records[0].values[i].trim().to_string();
    let values = |i: usize| records[1..].iter().map(|r| r.values[i].trim()).filter(|v| !v.is_empty()).collect::<BTreeSet<_>>();
    if let Some(i) = head.iter().position(|h| h == MODE) {
        let counter = head.iter().position(|h| h == COUNTER);
        let mut columns = vec![(heading(i), FLAG, "text")];
        columns.extend(counter.map(|c| (heading(c), "aenderung_zaehler", "ganzzahl")));
        let mut questions = vec!["Jede Änderung ersetzt die alte Zeile mit demselben Schlüssel, und gelöschte fallen weg. Das passt, wenn die Quelle nach einer Änderung die ganze \
                                  neue Zeile liefert. Liefert sie nur den Unterschied (additives Delta), dann gehören die Kennzahlen auf 'aktualisieren: addieren'. Welches ist es?".to_string()];
        if counter.is_none() {
            questions.push(format!("Die Spalte {COUNTER} fehlt. Kommt vor einer Änderung auch die alte Zeile, dann lässt sie sich so nicht erkennen"));
        }
        return Some(Changes {
            columns,
            gone: format!("COALESCE(\"{FLAG}\", '') = 'D'"),
            // The old row, before the new one.
            only: counter.map(|_| format!("COALESCE(\"{FLAG}\", '') <> 'U' OR COALESCE(\"aenderung_zaehler\", 1) <> -1")),
            since: None,
            questions,
        });
    }
    // The names are up to whoever sets up the replication, so the values must fit too.
    const LETTERS: [&str; 6] = ["I", "U", "D", "N", "A", "M"];
    let named = |h: &str| h.contains("OPERAT") || h.contains("SLT") && h.contains("FLAG");
    let flag = head.iter().enumerate().position(|(i, h)| named(h) && values(i).iter().all(|v| LETTERS.contains(v)))?;
    let time = head.iter().position(|h| (h.contains("SLT") || h.contains("IUUC")) && ["TIMESTAMP", "TIMESTMP", "TSTMP", "_TS"].iter().any(|t| h.contains(t)));
    let mut columns = vec![(heading(flag), FLAG, "text")];
    let mut questions = vec![format!("Sagt die Spalte {} , ob eine Zeile in der Quelle gelöscht wurde (D)? Dann fehlt sie auch hier", head[flag]).replace(" ,", ",")];
    if values(flag).contains("A") {
        questions.push("Zeilen mit A wurden in der Quelle archiviert. Sie bleiben hier. Sollen sie wegfallen?".into());
    }
    let mut since = None;
    if let Some(t) = time {
        if numbers(t) {
            since = Some(TIME);
            columns.push((heading(t), TIME, ""));
            questions.push(format!("Setzt die Replikation {} bei jeder Änderung neu, auch beim Löschen? Nur dann sieht 'neu_ab' alles. Ein Index darauf macht es schnell", head[t]));
        } else {
            // Such as 20261231080000.1234567, which is too long for a number here.
            columns.push((heading(t), TIME, "text"));
            questions.push(format!("Wandle {0} in der Abfrage in eine ganze Zahl oder einen Zeitpunkt um, dann geht 'neu_ab: {TIME}' und jeder Lauf liest nur Änderungen", head[t]));
        }
    }
    Some(Changes { columns, gone: format!("COALESCE(\"{FLAG}\", '') = 'D'"), only: None, since, questions })
}
