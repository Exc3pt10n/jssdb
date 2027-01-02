//! Changes from the log of PostgreSQL.
use super::*;
use std::time::{Duration, Instant};

/// A server whose log can be read, with a table and a project that follows it.
fn follow(name: &str, sql: &str) -> Option<(Server, Project)> {
    let s = Server::start(name)?;
    s.append("postgresql.conf", "wal_level = logical\nmax_prepared_transactions = 5\n");
    s.control(&["restart", "-w", "-m", "fast"]);
    s.sql("ALTER ROLE leser REPLICATION; GRANT pg_read_all_data TO leser");
    s.sql(sql);
    let p = Project::new(name);
    p.ok(&["quelle", "PROJEKT", "erp", &s.address("127.0.0.1")]);
    Some((s, p))
}

const ORDERS: &str = "
CREATE TABLE auftrag (id bigint PRIMARY KEY, kunde text NOT NULL, betrag numeric(12,2), vermerk text, tag date, zeit timestamptz, offen boolean, geloescht int);
ALTER TABLE auftrag ALTER vermerk SET STORAGE EXTERNAL;
INSERT INTO auftrag VALUES (1, 'a', 10.50, repeat('lang ', 2000), '2027-01-05', '2027-01-05 12:00+01', true, 0), (2, 'b', 20, '', NULL, NULL, false, 1), (3, 'a', 5, NULL, '2027-01-07', NULL, NULL, NULL);
CREATE PUBLICATION jssdb FOR TABLE auftrag;";

const ALL: &str = "SELECT id, kunde, betrag, STRLEN(vermerk) AS laenge, offen FROM auftrag ORDER BY id";

fn propose(p: &Project) {
    p.ok(&["vorschlag", "PROJEKT", "public.auftrag", "--quelle", "erp", "--aus-log"]);
}

#[track_caller]
fn slots(s: &Server) -> i64 {
    s.client().query_one("SELECT count(*) FROM pg_replication_slots", &[]).unwrap().get(0)
}

#[test]
fn changes_come_from_the_log() {
    let Some((s, p)) = follow("log", ORDERS) else { return };
    propose(&p);
    let raw = p.read("tabellen/auftrag_roh.yaml");
    assert!(raw.contains("quelle: erp\naenderungen_von: \"public.auftrag\"\n") && raw.contains("nummer: {typ: ganzzahl, aus_nachricht: nummer}"), "{raw}");
    // The table has a column of that name itself.
    assert!(raw.contains("aenderung_geloescht: {typ: ja_nein, aus_nachricht: geloescht}"), "{raw}");
    let table = p.read("tabellen/auftrag.yaml");
    assert!(table.contains("schluessel: [id]") && table.contains("reihenfolge: nummer\ngeloescht: weg\n"), "{table}");
    // Looking must not make the server keep anything.
    assert!(p.ok(&["vorschau", "PROJEKT"]).contains("auftrag_roh: 3 Zeilen (neu)"));
    assert_eq!(slots(&s), 0);

    let out = p.load();
    assert!(out.contains("vollständig gelesen, 3 Zeilen") && out.contains("max_slot_wal_keep_size"), "{out}");
    assert_eq!(p.query(ALL), ["1|a|10.50|10000|true", "2|b|20.00|0|false", "3|a|5.00|NULL|NULL"]);
    assert_eq!(slots(&s), 1);
    let out = p.load();
    assert!(out.contains("keine neuen Änderungen") && !out.contains("Achtung"), "{out}");

    // A long value that stays as it is, a new key, an empty text, and something that is taken back.
    s.sql("UPDATE auftrag SET betrag = 11 WHERE id = 1");
    s.sql("UPDATE auftrag SET id = 4, vermerk = NULL WHERE id = 2");
    s.sql("BEGIN; DELETE FROM auftrag; ROLLBACK");
    s.sql("BEGIN; INSERT INTO auftrag VALUES (5, 'c', 1, 'x'); SAVEPOINT x; DELETE FROM auftrag WHERE id = 1; ROLLBACK TO x; DELETE FROM auftrag WHERE id = 3; COMMIT");
    // Seen, but not taken.
    for _ in 0..2 {
        assert!(p.ok(&["vorschau", "PROJEKT"]).contains("Lieferung 2: 5 Änderungen"));
    }
    let out = p.load();
    assert!(out.contains("Lieferung 2: 5 Änderungen"), "{out}");
    assert_eq!(p.query(ALL), ["1|a|11.00|10000|true", "4|b|20.00|NULL|false", "5|c|1.00|1|NULL"]);
    assert!(p.load().contains("keine neuen Änderungen"));

    // A prepared transaction that was there before counts once it is done.
    s.sql("BEGIN; UPDATE auftrag SET kunde = 'z' WHERE id = 5; PREPARE TRANSACTION 'p'");
    assert!(p.load().contains("keine neuen Änderungen"));
    s.sql("COMMIT PREPARED 'p'");
    p.load();
    assert_eq!(p.query("SELECT kunde FROM auftrag WHERE id = 5"), ["z"]);

    // Emptied, and filled with something else.
    s.sql("INSERT INTO auftrag VALUES (6, 'd'); TRUNCATE auftrag; INSERT INTO auftrag VALUES (7, 'e', 7)");
    assert!(p.load().contains("geleert (TRUNCATE)"));
    assert_eq!(p.query(ALL), ["7|e|7.00|NULL|NULL"]);
    s.sql("UPDATE auftrag SET betrag = 8");
    p.load();
    assert_eq!(p.query(ALL), ["7|e|8.00|NULL|NULL"]);

    // What is in the log for a run that did not store it comes again.
    s.sql("UPDATE auftrag SET betrag = 9");
    fs::rename(p.0.join("datenbank"), p.0.join("weg")).unwrap();
    copy(&p.0.join("weg"), &p.0.join("datenbank"));
    p.load();
    fs::remove_dir_all(p.0.join("datenbank")).unwrap();
    fs::rename(p.0.join("weg"), p.0.join("datenbank")).unwrap();
    assert!(p.load().contains(": 1 Änderungen"));
    assert_eq!(p.query(ALL), ["7|e|9.00|NULL|NULL"]);

    // A table that is no longer followed is no longer kept for us.
    for f in ["tabellen/auftrag.yaml", "tabellen/auftrag_roh.yaml", "sichten/auftrag_sicht.yaml", "umrechnungen/auftrag.sql"] {
        fs::remove_file(p.0.join(f)).unwrap();
    }
    fs::remove_dir_all(p.0.join("berichte")).unwrap();
    let _ = fs::remove_dir_all(p.0.join("uebersichten"));
    fs::remove_dir_all(p.0.join("merkmale")).unwrap();
    p.write("klein.csv", "konto\na\n");
    p.write("tabellen/klein_roh.yaml", "tabelle: klein_roh\nart: rohdaten\ndatei: klein.csv\nfelder: {konto: text}\n");
    p.load();
    assert_eq!(slots(&s), 0);
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy(&e.path(), &to) } else { let _ = fs::copy(e.path(), to).unwrap(); }
    }
}

/// Whatever keeps a table from being followed is said with what to do about it.
#[test]
fn what_an_administrator_has_to_do_is_said() {
    let Some(s) = Server::start("log-admin") else { return };
    s.sql("CREATE TABLE auftrag (id int, x text, y int GENERATED ALWAYS AS (id * 2) STORED); INSERT INTO auftrag VALUES (1, 'a'); GRANT SELECT ON auftrag TO leser");
    let p = Project::new("log-admin");
    p.ok(&["quelle", "PROJEKT", "erp", &s.address("127.0.0.1")]);
    let no = |with: &str| p.fails(&["vorschlag", "PROJEKT", "auftrag", "--quelle", "erp", "--aus-log"], with);
    no("ALTER SYSTEM SET wal_level = 'logical'");
    s.append("postgresql.conf", "wal_level = logical\n");
    s.control(&["restart", "-w", "-m", "fast"]);
    no("hat keinen Primärschlüssel");
    s.sql("ALTER TABLE auftrag ADD PRIMARY KEY (id)");
    no("CREATE PUBLICATION jssdb FOR TABLE public.auftrag;");
    s.sql("CREATE PUBLICATION jssdb WITH (publish = 'insert')");
    no("ALTER PUBLICATION jssdb ADD TABLE public.auftrag;");
    s.sql("ALTER PUBLICATION jssdb ADD TABLE auftrag WHERE (id > 1)");
    no("SET (publish = 'insert, update, delete, truncate')");
    s.sql("ALTER PUBLICATION jssdb SET (publish = 'insert, update, delete, truncate')");
    no("nur bestimmte Zeilen");
    s.sql("ALTER PUBLICATION jssdb SET TABLE auftrag");
    p.ok(&["vorschlag", "PROJEKT", "auftrag", "--quelle", "erp", "--aus-log"]);
    assert!(!p.read("tabellen/auftrag_roh.yaml").contains("\"y\""));
    p.fails(&["ausfuehren", "PROJEKT"], "ALTER ROLE leser REPLICATION;");
    // Nobody may wait for a transaction without end, and nothing may be left behind.
    s.sql("ALTER ROLE leser REPLICATION");
    p.load();
    assert_eq!(slots(&s), 1);

    p.write("tabellen/auftrag_roh.yaml", &p.read("tabellen/auftrag_roh.yaml").replace("spalte: \"x\"", "spalte: \"y\""));
    p.fails(&["ausfuehren", "PROJEKT"], "rechnet die Datenbank selbst aus");
    p.write("tabellen/auftrag_roh.yaml", &p.read("tabellen/auftrag_roh.yaml").replace("aus_nachricht: nummer", "aus_nachricht: inhalt"));
    p.fails(&["pruefen", "PROJEKT"], "Bei 'aenderungen_von' gehen nummer, zeit und geloescht");
    let out = p.ok(&["quelle", "PROJEKT", "erp", "--loeschen"]);
    assert!(out.contains("nicht länger für JSSDB"), "{out}");
    assert_eq!(slots(&s), 0);
}

/// Nothing is missing after the log was lost, tables were made anew, or another table came.
#[test]
fn what_the_log_no_longer_has_is_read_anew() {
    let Some((s, p)) = follow("log-lost", ORDERS) else { return };
    propose(&p);
    p.load();
    let count = |n: &str| assert_eq!(p.query("SELECT COUNT(*) AS n FROM auftrag"), [n]);
    s.client().query("SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots", &[]).unwrap();
    s.sql("DELETE FROM auftrag WHERE id = 1");
    assert!(p.load().contains("nicht mehr vollständig da"));
    count("2");
    // What happened while the table was not published is not in the log.
    s.sql("ALTER PUBLICATION jssdb DROP TABLE auftrag");
    s.sql("DELETE FROM auftrag WHERE id = 2");
    s.sql("ALTER PUBLICATION jssdb ADD TABLE auftrag");
    assert!(p.load().contains("neu angelegt"));
    count("1");
    s.sql("ALTER TABLE auftrag RENAME TO alt; CREATE TABLE auftrag (LIKE alt INCLUDING ALL); INSERT INTO auftrag SELECT n, 'n' FROM generate_series(1, 10) n; ALTER PUBLICATION jssdb SET TABLE auftrag");
    assert!(p.load().contains("neu angelegt"));
    count("10");
    s.sql("DROP PUBLICATION jssdb; DELETE FROM auftrag WHERE id < 3; CREATE PUBLICATION jssdb FOR ALL TABLES");
    assert!(p.load().contains("neu gelesen"));
    count("8");

    // Another table begins later, and both go on. One has no primary key and a type of its own, one has parts.
    s.sql("CREATE DOMAIN geld AS numeric(12,2); CREATE TABLE ohne (konto char(6), wert geld, ja boolean); ALTER TABLE ohne REPLICA IDENTITY FULL;
        INSERT INTO ohne VALUES ('a', 1, true), ('a', 1, true), ('b', 2.50, false);
        CREATE TABLE teil (id int PRIMARY KEY, wert int) PARTITION BY RANGE (id);
        CREATE TABLE teil_1 PARTITION OF teil FOR VALUES FROM (0) TO (10); CREATE TABLE teil_2 PARTITION OF teil FOR VALUES FROM (10) TO (20);
        INSERT INTO teil VALUES (1, 1), (11, 11)");
    p.write("tabellen/ohne_roh.yaml", "tabelle: ohne_roh\nart: rohdaten\nquelle: erp\naenderungen_von: ohne\nfelder:\n  konto: text\n  wert: dezimal(12,2)\n  ja: ja_nein\n  \
        weg: {typ: ja_nein, aus_nachricht: geloescht}\n  nr: {typ: ganzzahl, aus_nachricht: nummer}\n  wann: {typ: zeitpunkt, aus_nachricht: zeit}\n");
    p.write("tabellen/teil_roh.yaml", "tabelle: teil_roh\nart: rohdaten\nquelle: erp\naenderungen_von: teil\nfelder:\n  id: ganzzahl\n  wert: ganzzahl\n  weg: {typ: ja_nein, aus_nachricht: geloescht}\n");
    p.fails(&["ausfuehren", "PROJEKT"], "publish_via_partition_root = true");
    s.sql("ALTER PUBLICATION jssdb SET (publish_via_partition_root = true)");
    p.load();
    s.sql("UPDATE ohne SET wert = 3, ja = NULL WHERE konto = 'b'; DELETE FROM auftrag WHERE id = 3; UPDATE teil SET id = 12 WHERE id = 1; DELETE FROM teil WHERE id = 11");
    p.load();
    count("7");
    assert_eq!(p.query("SELECT konto, wert, ja, weg FROM ohne_roh ORDER BY nr"), ["a|1.00|true|false", "a|1.00|true|false", "b|2.50|false|false", "b|2.50|false|true", "b|3.00|NULL|false"]);
    assert_eq!(p.query("SELECT COUNT(*) AS n FROM ohne_roh WHERE wann >= TIMESTAMP '2026-12-01 00:00:00'"), ["5"]);
    assert_eq!(p.query("SELECT SUM(CASE WHEN weg THEN -id ELSE id END) AS n FROM teil_roh"), ["12"]);
    assert_eq!(slots(&s), 1);

    // A column that is gone stops the run, and a new one in the model reads everything.
    s.sql("ALTER TABLE auftrag RENAME kunde TO name; UPDATE auftrag SET name = 'neu'");
    p.fails(&["ausfuehren", "PROJEKT"], "die Spalte \"kunde\" gibt es in public.auftrag nicht");
    p.write("tabellen/auftrag_roh.yaml", &p.read("tabellen/auftrag_roh.yaml").replace("spalte: \"kunde\"", "spalte: \"name\""));
    p.load();
    assert_eq!(p.query("SELECT DISTINCT kunde FROM auftrag"), ["neu"]);

    // A copy of the project has a place of its own in the log, and the two do not disturb each other.
    let copies = Project::new("log-lost-backup");
    p.ok(&["sichern", "PROJEKT", copies.0.to_str().unwrap()]);
    let other = Project(fs::read_dir(&copies.0).unwrap().next().unwrap().unwrap().path());
    other.ok(&["quelle", "PROJEKT", "erp", &s.address("127.0.0.1")]);
    let out = other.load();
    assert!(out.contains("nicht mehr vollständig da") && out.contains("für das frühere") && out.contains("pg_drop_replication_slot('jssdb_"), "{out}");
    assert_eq!(slots(&s), 2);
    s.sql("DELETE FROM auftrag WHERE id = 4");
    for p in [&p, &other] {
        assert!(!p.load().contains("Achtung"));
        assert_eq!(p.query("SELECT COUNT(*) AS n FROM auftrag"), ["6"]);
    }
}

/// What changes all values without a change of any row in the log.
#[test]
fn another_type_or_name_of_a_column_is_noticed() {
    let Some((s, p)) = follow("log-types", "CREATE TABLE auftrag (id int PRIMARY KEY, a bigint, b bigint); INSERT INTO auftrag VALUES (1, 1, 2);
        CREATE PUBLICATION jssdb FOR TABLE auftrag") else { return };
    propose(&p);
    p.load();
    for sql in ["ALTER TABLE auftrag ADD c int", "VACUUM FULL auftrag", "ANALYZE auftrag"] {
        s.sql(sql);
    }
    assert!(p.load().contains("keine neuen Änderungen"));
    for (sql, want) in [
        ("ALTER TABLE auftrag ALTER a TYPE numeric USING a * 100", "1|100|2"),
        ("ALTER TABLE auftrag ALTER a TYPE numeric USING a * 2", "1|200|2"),
        ("ALTER TABLE auftrag RENAME a TO x; ALTER TABLE auftrag RENAME b TO a; ALTER TABLE auftrag RENAME x TO b", "1|2|200"),
    ] {
        s.sql(sql);
        assert!(p.load().contains("geändert oder neu angelegt"), "{sql}");
        assert_eq!(p.query("SELECT id, a, b FROM auftrag"), [want]);
    }
}

/// A commit that is in the log but that nobody sees yet, because it waits for a standby.
#[test]
fn a_commit_that_is_not_done_is_waited_for() {
    let Some((s, p)) = follow("log-commit", "CREATE TABLE auftrag (id int PRIMARY KEY); CREATE TABLE b (id int PRIMARY KEY);
        INSERT INTO auftrag VALUES (1); INSERT INTO b VALUES (1); CREATE PUBLICATION jssdb FOR TABLE auftrag, b") else { return };
    propose(&p);
    // Making the slot waits by itself, but a second table finds it there.
    p.load();
    p.write("tabellen/b_roh.yaml", "tabelle: b_roh\nart: rohdaten\nquelle: erp\naenderungen_von: b\nfelder:\n  id: ganzzahl\n");
    s.sql("ALTER SYSTEM SET synchronous_standby_names = 'fehlt'");
    s.sql("SELECT pg_reload_conf()");
    std::thread::sleep(Duration::from_secs(1));
    let mut c = s.client();
    let writer = std::thread::spawn(move || c.batch_execute("INSERT INTO b VALUES (2)").unwrap());
    std::thread::sleep(Duration::from_secs(1));
    std::thread::scope(|all| {
        let run = all.spawn(|| p.load());
        std::thread::sleep(Duration::from_secs(3));
        assert!(!run.is_finished());
        let mut c = s.client();
        c.batch_execute("SET synchronous_commit = local").unwrap();
        c.batch_execute("ALTER SYSTEM RESET synchronous_standby_names").unwrap();
        c.batch_execute("SELECT pg_reload_conf()").unwrap();
        run.join().unwrap();
    });
    writer.join().unwrap();
    p.load();
    assert_eq!(p.query("SELECT id FROM b_roh ORDER BY id"), ["1", "2"]);
}

/// Several people write at once while runs look again and again. In the end both sides are the same, and no row was
/// ever there twice.
#[test]
fn nothing_is_lost_or_doubled_beside_many_writers() {
    let Some((s, p)) = follow("log-many", "
        CREATE TABLE auftrag (id int PRIMARY KEY, kunde text, betrag numeric(12,2), vermerk text);
        ALTER TABLE auftrag ALTER vermerk SET STORAGE EXTERNAL;
        INSERT INTO auftrag SELECT n, 'k' || n % 7, n, repeat('x', 3000 + n) FROM generate_series(1, 200) n;
        CREATE PUBLICATION jssdb FOR TABLE auftrag;") else { return };
    propose(&p);
    let end = Instant::now() + Duration::from_secs(12);
    let writer = |seed: u64| {
        let mut c = s.client();
        move || {
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut next = |n: u64| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x % n };
            while Instant::now() < end {
                let Ok(mut t) = c.transaction() else { continue };
                let mut good = true;
                for _ in 0..=next(5) {
                    let (a, b) = (next(300) + 1, next(300) + 1);
                    let sql = match next(6) {
                        0 => format!("DELETE FROM auftrag WHERE id = {a}"),
                        1 => format!("UPDATE auftrag SET id = {b} WHERE id = {a} AND NOT EXISTS (SELECT FROM auftrag WHERE id = {b})"),
                        2 => format!("UPDATE auftrag SET vermerk = repeat('y', {}) WHERE id = {a}", 2500 + b),
                        3 => format!("INSERT INTO auftrag VALUES ({a}, 'neu', {b}, repeat('z', {})) ON CONFLICT DO NOTHING", 2000 + b),
                        _ => format!("UPDATE auftrag SET betrag = betrag + 1, kunde = 'k{}' WHERE id BETWEEN {a} AND {}", b % 7, a + 3),
                    };
                    // Two may wait for each other, and one of them is stopped.
                    good = t.batch_execute(&sql).is_ok();
                    if !good { break; }
                }
                let _ = if good && next(8) > 0 { t.commit() } else { t.rollback() };
            }
        }
    };
    let writers: Vec<_> = (1..=4).map(|n| std::thread::spawn(writer(n))).collect();
    let mut runs = 0;
    while Instant::now() < end {
        p.load();
        runs += 1;
    }
    writers.into_iter().for_each(|w| w.join().unwrap());
    p.load();
    let there: Vec<String> = s.client().query("SELECT concat_ws('|', id, kunde, betrag, length(vermerk), left(vermerk, 1)) FROM auftrag ORDER BY id", &[]).unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(p.query("SELECT id, kunde, betrag, STRLEN(vermerk) AS l, SUBSTRING(vermerk, 1, 1) AS z FROM auftrag ORDER BY id"), there);
    assert!(runs > 3 && there.len() > 50, "{runs} runs, {} rows", there.len());
}

/// With `alle_sekunden`, changes are there within seconds.
#[test]
fn the_platform_follows_the_log_by_itself() {
    let Some((s, p)) = follow("log-live", ORDERS) else { return };
    propose(&p);
    p.load();
    p.write("zeitplan.yaml", "alle_sekunden: 5\n");
    let running = Running::start(&p);
    running.until("/api/laeufe", "auftrag_roh");
    s.sql("DELETE FROM auftrag WHERE id = 1; INSERT INTO auftrag VALUES (9, 'sofort', 1)");
    running.until("/api/laeufe", ": 2 Änderungen");
    drop(running);
    assert_eq!(p.query("SELECT id FROM auftrag ORDER BY id"), ["2", "3", "9"]);
}

/// A copy that the server may use as its own folder.
fn copy_server(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    #[cfg(unix)]
    let like = |from: &Path, to: &Path| {
        use std::os::unix::fs::{MetadataExt, chown};
        let m = fs::metadata(from).unwrap();
        fs::set_permissions(to, m.permissions()).unwrap();
        chown(to, Some(m.uid()), Some(m.gid())).unwrap();
    };
    #[cfg(not(unix))]
    let like = |_: &Path, _: &Path| {};
    for e in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() {
            copy_server(&e.path(), &to);
        } else {
            fs::copy(e.path(), &to).unwrap();
            like(&e.path(), &to);
        }
    }
    like(from, to);
}

#[test]
fn a_server_that_was_set_back_is_noticed() {
    let Some((s, p)) = follow("log-back", ORDERS) else { return };
    propose(&p);
    p.load();
    s.sql("INSERT INTO auftrag VALUES (4, 'd', 4)");
    p.load();
    p.load();
    let (data, old) = (s.dir.join("data"), s.dir.join("old"));
    s.control(&["stop", "-w", "-m", "fast"]);
    copy_server(&data, &old);
    s.control(&["start", "-w"]);
    // Only one run reads these, and a new start alone takes nothing away.
    s.sql("INSERT INTO auftrag VALUES (5, 'lost', 5); DELETE FROM auftrag WHERE id = 1; UPDATE auftrag SET betrag = 99");
    assert!(p.load().contains(": 6 Änderungen"));
    for how in ["fast", "immediate"] {
        s.control(&["restart", "-w", "-m", how]);
        s.sql("INSERT INTO auftrag VALUES (6, 'f', 6) ON CONFLICT (id) DO UPDATE SET betrag = 7");
        assert!(p.load().contains(": 1 Änderungen"), "{how}");
    }

    s.control(&["stop", "-w", "-m", "fast"]);
    fs::remove_dir_all(&data).unwrap();
    fs::rename(&old, &data).unwrap();
    s.control(&["start", "-w"]);
    // It goes on until its log is longer than it was before.
    s.sql("INSERT INTO auftrag VALUES (7, 'new', 7); CREATE TABLE much AS SELECT repeat('x', 500) AS x FROM generate_series(1, 5000)");
    s.sql("INSERT INTO auftrag VALUES (8, 'new', 8)");
    assert!(p.load().contains("vollständig gelesen, 6 Zeilen"));
    assert_eq!(p.query("SELECT id, betrag FROM auftrag ORDER BY id"), ["1|10.50", "2|20.00", "3|5.00", "4|4.00", "7|7.00", "8|8.00"]);
    assert!(p.load().contains("keine neuen Änderungen"));
}

#[test]
fn another_replica_identity_is_noticed() {
    let Some((s, p)) = follow("log-identity", ORDERS) else { return };
    propose(&p);
    p.load();
    // What is in the log says less about old rows than it would now.
    s.sql("UPDATE auftrag SET id = 10 WHERE id = 1; ALTER TABLE auftrag REPLICA IDENTITY FULL");
    assert!(p.load().contains("deshalb wurde alles neu gelesen"));
    assert_eq!(p.query(ALL), ["2|b|20.00|0|false", "3|a|5.00|NULL|NULL", "10|a|10.50|10000|true"]);
    s.sql("UPDATE auftrag SET id = 11 WHERE id = 10");
    p.load();
    assert_eq!(p.query(ALL), ["2|b|20.00|0|false", "3|a|5.00|NULL|NULL", "11|a|10.50|10000|true"]);
}
