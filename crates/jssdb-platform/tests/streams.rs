//! Streams of messages as sources, against a broker that speaks the protocol of Kafka inside the
//! test. How it was tried with real ones is in `docs/streams.md`.

use krafka::testing::{ApiKey, FakeBroker};
use krafka::{Kafka, Record};
use std::fs;
use std::path::PathBuf;
use tokio::runtime::Runtime;

struct Broker {
    run: Runtime,
    broker: FakeBroker,
    client: Kafka,
}

impl Broker {
    fn start() -> Broker {
        let run = Runtime::new().unwrap();
        let (broker, client) = run.block_on(async {
            let broker = FakeBroker::start().await.unwrap();
            let client = Kafka::builder(broker.bootstrap_servers()).connect().await.unwrap();
            (broker, client)
        });
        Broker { run, broker, client }
    }

    /// Partition, key and content.
    fn send(&self, topic: &str, all: &[(i32, &str, Option<&str>)]) {
        self.run.block_on(async {
            // A client that is older than the topic does not know its partitions.
            let client = Kafka::builder(self.broker.bootstrap_servers()).connect().await.unwrap();
            let p = client.producer().build().await.unwrap();
            for (partition, key, content) in all {
                let record = content.map_or(Record::tombstone(topic, key.to_string()), |c| Record::new(topic, c.to_string()).key(key.to_string()));
                let _ = p.send(record.partition(*partition).timestamp(1_798_718_400_000)).await.unwrap();
            }
            p.close().await.unwrap();
        });
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str, b: &Broker) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-streams-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let f = Folder(dir);
        f.write("zugang/quellen.yaml", &format!("{{\"werk\": {{adresse: \"kafka://{}\"}}}}", b.broker.bootstrap_servers()));
        f
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.0.join(file)).unwrap();
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, &text.replacen(from, to, 1));
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    #[track_caller]
    fn run(&self) -> String {
        self.app(&["ausfuehren"]).unwrap_or_else(|e| panic!("{e}"))
    }
    #[track_caller]
    fn holds(&self, sql: &str, rows: &[&str]) {
        let store = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        let show = |row: &Vec<_>| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|");
        assert_eq!(r.rows.iter().map(show).collect::<Vec<_>>(), rows, "{sql}");
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Orders with their present state, where a message without content deletes one.
fn orders(name: &str, b: &Broker) -> Folder {
    b.broker.create_topic("auftraege", 2);
    let f = Folder::new(name, b);
    for name in ["auftrag", "kunde"] {
        f.write(&format!("merkmale/{name}.yaml"), &format!("merkmal: {name}\ntyp: text\n"));
    }
    f.write("tabellen/roh.yaml", "tabelle: roh\nart: rohdaten\nquelle: werk\nthema: auftraege\nfelder:\n  \
        nr: {typ: ganzzahl, aus_nachricht: nummer}\n  auftrag: {typ: text, aus_nachricht: schluessel}\n  \
        zeit: {typ: zeitpunkt, aus_nachricht: zeit}\n  kunde: {typ: text, spalte: kunde.name}\n  menge: ganzzahl\n  roh: {typ: text, aus_nachricht: inhalt}\n");
    f.write("tabellen/auftraege.yaml", "tabelle: auftraege\nart: bestand\nschluessel: auftrag\nfelder: kunde\nkennzahlen: {menge: ganzzahl}\n\
        reihenfolge: nr\ngeloescht: weg\naus: auftraege.sql\n");
    f.write("auftraege.sql", "SELECT auftrag, kunde, menge, nr, roh IS NULL AS weg FROM roh");
    f
}

const NOW: &str = "SELECT * FROM auftraege ORDER BY auftrag";

#[test]
fn each_message_counts_once() {
    let b = Broker::start();
    let f = orders("once", &b);
    b.send("auftraege", &[
        (0, "a", Some(r#"{"kunde": {"name": "Kim"}, "menge": 5}"#)),
        (0, "a", Some(r#"{"kunde": {"name": "Kim"}, "menge": 7}"#)),
        (1, "b", Some(r#"{"kunde": {"name": "Lee"}, "menge": 1, "mehr": [1]}"#)),
        (1, "c", Some("kaputt")),
        (1, "c", Some(r#"{"menge": "viel"}"#)),
        (1, "c", Some(r#"{"anderes": 1}"#)),
    ]);
    let out = f.run();
    assert!(out.contains("Lieferung 1: 6 Nachrichten") && out.contains("3 von 6 Zeilen aussortiert"), "{out}");
    f.holds(NOW, &["a|Kim|7", "b|Lee|1"]);
    f.holds("SELECT zeit, COUNT(*) AS n FROM roh GROUP BY zeit", &["2026-12-31 12:00:00|3"]);
    let bad = f.app(&["laeufe", "roh"]).unwrap();
    for part in ["'kaputt': die Nachricht ist kein JSON", "menge: 'viel': ist kein Wert vom Typ ganzzahl (Partition 1, Position 2)", "hat keines der Felder kunde.name, menge"] {
        assert!(bad.contains(part), "{part}: {bad}");
    }

    assert!(f.run().contains("roh: 3 Zeilen (vorher 3), keine neuen Nachrichten"));
    b.send("auftraege", &[(0, "a", None), (1, "b", Some(r#"{"kunde": {"name": "Lee"}, "menge": 2}"#))]);
    f.run();
    f.holds(NOW, &["b|Lee|2"]);
    // What is here is not read again, because the broker may have forgotten it.
    let before = b.broker.request_count(ApiKey::Fetch);
    f.app(&["ausfuehren", "--neu"]).unwrap();
    assert_eq!(b.broker.request_count(ApiKey::Fetch), before);
    f.holds(NOW, &["b|Lee|2"]);
    f.holds("SELECT COUNT(*) AS n, COUNT(DISTINCT nr) AS v, MAX(nr) AS m FROM roh", &["5|5|8"]);
}

#[test]
fn a_model_that_changes_keeps_what_the_broker_may_have_forgotten() {
    let b = Broker::start();
    let f = orders("changed", &b);
    b.send("auftraege", &[(0, "a", Some(r#"{"kunde": {"name": "Kim"}, "menge": 5}"#))]);
    f.run();
    f.change("tabellen/roh.yaml", "  menge: ganzzahl\n", "  menge: ganzzahl\n  ort: text\n");
    b.send("auftraege", &[(0, "b", Some(r#"{"menge": 1, "ort": "Ulm"}"#))]);
    f.run();
    f.holds("SELECT nr, auftrag, ort FROM roh ORDER BY nr", &["1|a|NULL", "2|b|Ulm"]);
    f.change("tabellen/roh.yaml", "  ort: text\n", "");
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("die Spalte 'ort' (text) wurde entfernt oder geändert"), "{e}");
    f.change("tabellen/roh.yaml", "  menge: ganzzahl\n", "  menge: ganzzahl\n  ort: text\n");

    // Another topic begins at its beginning.
    b.broker.create_topic("neue", 1);
    b.send("neue", &[(0, "c", Some(r#"{"menge": 3}"#))]);
    f.change("tabellen/roh.yaml", "thema: auftraege", "thema: neue");
    f.run();
    f.holds("SELECT nr, auftrag FROM roh ORDER BY nr", &["1|a", "2|b", "3|c"]);
}

#[test]
fn what_happens_to_a_topic_is_noticed() {
    let b = Broker::start();
    let f = orders("topic", &b);
    let one = |key: &str, partition| b.send("auftraege", &[(partition, key, Some(r#"{"menge": 1}"#))]);
    let all = |keys: &str| f.holds("SELECT auftrag FROM roh ORDER BY nr", &keys.split_terminator(' ').collect::<Vec<_>>());
    one("a", 0);
    one("b", 0);
    f.run();
    b.broker.add_partitions("auftraege", 3);
    one("c", 2);
    f.run();
    all("a b c");

    b.broker.truncate("auftraege", 0, 1);
    let out = f.run();
    assert!(out.contains("dem Broker fehlen in Partition 0 1 Nachrichten, die schon gelesen sind"), "{out}");
    one("d", 0);
    f.run();
    all("a b c d");

    b.broker.delete_topic("auftraege");
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("das Thema 'auftraege' gibt es dort nicht"), "{e}");
    b.broker.create_topic("auftraege", 1);
    one("e", 0);
    let out = f.run();
    assert!(out.contains("wurde neu angelegt und wird von vorn gelesen"), "{out}");
    all("a b c d e");
    assert!(!f.run().contains("Achtung"));
}

#[test]
fn what_a_transaction_took_back_never_happened() {
    let b = Broker::start();
    let f = orders("transaction", &b);
    let send = |keep: bool, key: &'static str| b.run.block_on(async {
        let p = b.client.producer().build_transactional("t").await.unwrap();
        p.begin().unwrap();
        let _ = p.send(Record::new("auftraege", r#"{"menge": 1}"#).key(key).partition(0)).await.unwrap();
        if keep { p.commit().await.unwrap() } else { p.abort().await.unwrap() }
        p.close().await.unwrap();
    });
    send(false, "weg");
    send(true, "da");
    send(false, "auch weg");
    f.run();
    f.holds("SELECT auftrag FROM roh", &["da"]);
    assert!(f.run().contains("keine neuen Nachrichten"));
}

#[test]
fn lists_in_messages_become_rows() {
    let b = Broker::start();
    b.broker.create_topic("bons", 1);
    let f = Folder::new("lists", &b);
    b.send("bons", &[
        (0, "", Some(r#"{"bon": 1, "zeit": "2026-12-31T10:00:00+01:00", "posten": [{"artikel": "A", "menge": 2}, {"artikel": "B", "menge": 1.5}]}"#)),
        (0, "", Some(r#"{"bon": 2, "zeit": "2026-12-31T11:00:00+01:00", "posten": [{"artikel": "A", "menge": 1}]}"#)),
        (0, "", Some(r#"{"bon": 3, "zeit": "2026-12-31T12:00:00+01:00", "posten": []}"#)),
    ]);
    let out = f.app(&["quelle", "werk"]).unwrap();
    assert!(out.contains("bons: etwa 3 Nachrichten"), "{out}");
    let out = f.app(&["vorschlag", "bons", "--quelle", "werk"]).unwrap();
    assert!(out.contains("Soll nur der letzte Stand je Schlüssel gelten"), "{out}");
    f.run();
    f.holds("SELECT zeit, bon, artikel, menge FROM bons ORDER BY bon, artikel",
        &["2026-12-31 09:00:00|1|A|2.00", "2026-12-31 09:00:00|1|B|1.50", "2026-12-31 10:00:00|2|A|1.00"]);
}

#[test]
fn wrong_descriptions_are_found() {
    let b = Broker::start();
    let f = orders("wrong", &b);
    f.change("tabellen/auftraege.yaml", "reihenfolge: nr\n", "");
    f.change("tabellen/roh.yaml", "nr: {typ: ganzzahl", "nr: {typ: text");
    f.change("tabellen/roh.yaml", "aus_nachricht: zeit", "aus_nachricht: uhr");
    let e = f.app(&["pruefen"]).unwrap_err();
    for part in ["'nr' ist mit 'aus_nachricht: nummer' vom Typ ganzzahl, nicht text", "'aus_nachricht' muss nummer, zeit, thema"] {
        assert!(e.contains(part), "{e}");
    }
    let f = orders("order", &b);
    f.change("tabellen/auftraege.yaml", "reihenfolge: nr\n", "");
    f.change("auftraege.sql", "nr, ", "");
    let e = f.app(&["pruefen"]).unwrap_err();
    assert!(e.contains("'roh' ist ein Strom") && e.contains("'reihenfolge' muss sagen"), "{e}");
    f.write("tabellen/roh.yaml", "tabelle: roh\nart: rohdaten\nquelle: werk\nabfrage: x.sql\nfelder: {auftrag: text, kunde: text, menge: ganzzahl, roh: text}\n");
    f.write("x.sql", "SELECT 1");
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("ist ein Strom von Nachrichten. Die Tabelle braucht 'thema' statt 'abfrage'"), "{e}");
}

#[test]
fn two_topics_of_a_broker_are_not_the_same_data() {
    let b = Broker::start();
    let f = Folder::new("twice", &b);
    let table = |name: &str, topic: &str| f.write(&format!("tabellen/{name}.yaml"), &format!(
        "tabelle: {name}\nart: rohdaten\nquelle: werk\nthema: {topic}\nfelder:\n  auftrag: ganzzahl\n  menge: ganzzahl\n"));
    table("eins", "a");
    table("zwei", "b");
    let apart = f.app(&["pruefen"]).unwrap();
    table("zwei", "a");
    let same = f.app(&["pruefen"]).unwrap();
    assert!(!apart.contains("zwei") && same.contains("zwei"), "{apart}\n{same}");
}

#[test]
fn computing_anew_changes_nothing() {
    let b = Broker::start();
    let f = orders("anew", &b);
    // Computed for all messages of a run together, so these must stay apart.
    f.write("tabellen/laeufe.yaml", "tabelle: laeufe\nart: bestand\nschluessel: auftrag\nkennzahlen: {menge: ganzzahl}\nreihenfolge: nr\naus: laeufe.sql\n");
    f.write("laeufe.sql", "SELECT auftrag, MAX(menge) AS menge, MAX(nr) AS nr FROM roh GROUP BY auftrag");
    let send = |menge: i32| b.send("auftraege", &[(0, "a", Some(&format!(r#"{{"kunde": {{"name": "Kim"}}, "menge": {menge}}}"#)))]);
    for menge in [10, 5, 7] {
        send(menge);
        f.run();
    }
    let both = "SELECT a.menge AS m, l.menge AS n FROM auftraege a JOIN laeufe l ON a.auftrag = l.auftrag";
    f.holds(both, &["7|7"]);
    f.app(&["ausfuehren", "--neu"]).unwrap();
    f.holds(both, &["7|7"]);
    // A time says something else than the order in which they came.
    f.change("auftraege.sql", "nr, roh", "zeit AS nr, roh");
    let e = f.app(&["pruefen"]).unwrap_err();
    assert!(e.contains("geht dort nur ein Feld mit 'aus_nachricht: nummer'"), "{e}");
}

#[test]
fn a_lost_place_in_the_stream_does_not_double_it() {
    let b = Broker::start();
    let f = orders("place", &b);
    b.send("auftraege", &[(0, "a", Some(r#"{"menge": 1}"#))]);
    f.run();
    jssdb_persist::Store::open(f.0.join("datenbank")).unwrap().drop_table("plattform_positionen").unwrap();
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("bis wohin der Strom gelesen ist"));
}
