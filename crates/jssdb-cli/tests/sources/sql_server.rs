//! Changes that SQL Server takes from its log.
use super::*;
use std::time::Duration;

const ALL: &str = "SELECT id, kunde, betrag, STRLEN(vermerk) AS laenge, offen FROM auftrag ORDER BY id";

/// A SQL Server that runs already, with its agent, such as
/// `Driver={ODBC Driver 18 for SQL Server};Server=127.0.0.1;Encrypt=yes;TrustServerCertificate=yes;UID=sa;PWD=...`.
/// Uses a database and a user `jssdb_test` of its own.
#[test]
fn sql_server_tells_its_changes() {
    let Ok(all) = std::env::var("JSSDB_ODBC_SQLSERVER") else {
        eprintln!("SKIPPED: JSSDB_ODBC_SQLSERVER does not name a SQL Server");
        return;
    };
    let (address, _) = all.split_once(";UID=").unwrap();
    let admin = jssdb_odbc::Connection::new(&all, 15).unwrap();
    let sql = |text: &str| admin.execute(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
    let drop_all = || {
        sql("USE master");
        sql("IF DB_ID('jssdb_test') IS NOT NULL ALTER DATABASE jssdb_test SET SINGLE_USER WITH ROLLBACK IMMEDIATE");
        sql("DROP DATABASE IF EXISTS jssdb_test");
        sql("IF SUSER_ID('jssdb_test') IS NOT NULL DROP LOGIN jssdb_test");
    };
    drop_all();
    sql("CREATE DATABASE jssdb_test");
    sql("ALTER DATABASE jssdb_test SET ALLOW_SNAPSHOT_ISOLATION ON");
    sql("CREATE LOGIN jssdb_test WITH PASSWORD = 'Lesen-2027x', DEFAULT_DATABASE = jssdb_test");
    sql("USE jssdb_test");
    sql("CREATE USER jssdb_test");
    sql("CREATE TABLE dbo.auftrag (id int PRIMARY KEY, kunde nvarchar(50) NOT NULL, betrag decimal(12,2), vermerk nvarchar(max), tag date, zeit datetimeoffset, offen bit, doppelt AS (betrag * 2))");
    sql("INSERT INTO dbo.auftrag VALUES (1, N'ä', 10.5, REPLICATE(CONVERT(nvarchar(max), N'lang '), 4000), '2027-01-05', '2027-01-05 12:00 +01:00', 1), (2, 'b', 20, '', NULL, NULL, 0), (3, 'a', 5, NULL, '2027-01-07', NULL, NULL)");

    let p = Project::new("sql-server");
    let app = |args: &[&str]| p.run("Lesen-2027x", &[&["app"], args].concat());
    let ok = |args: &[&str]| app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    let load = || ok(&["ausfuehren", "PROJEKT"]);
    ok(&["quelle", "PROJEKT", "erp", &format!("odbc:{address};UID=jssdb_test")]);
    let propose = ["vorschlag", "PROJEKT", "dbo.auftrag", "--quelle", "erp", "--aus-log"];

    // Whatever is missing is said with what to do about it.
    let no = |want: &str| {
        let e = app(&propose).unwrap_err();
        assert!(e.contains(want), "{e}");
    };
    no("EXEC sys.sp_cdc_enable_db;");
    sql("EXEC sys.sp_cdc_enable_db");
    no("GRANT SELECT ON SCHEMA::cdc TO [jssdb_test];");
    sql("GRANT SELECT ON SCHEMA::cdc TO jssdb_test");
    no("gibt es dort nicht, oder der Nutzer darf sie nicht lesen");
    sql("GRANT SELECT ON dbo.auftrag TO jssdb_test");
    no("EXEC sys.sp_cdc_enable_table @source_schema = N'dbo', @source_name = N'auftrag', @role_name = NULL;");
    no("max text repl size");
    sql("EXEC sys.sp_cdc_enable_table @source_schema = N'dbo', @source_name = N'auftrag', @role_name = NULL");
    ok(&propose);
    let raw = p.read("tabellen/auftrag_roh.yaml");
    assert!(raw.contains("aenderungen_von: \"dbo.auftrag\"\n") && !raw.contains("doppelt") && raw.contains("zeit: {typ: \"zeitpunkt\""), "{raw}");
    assert!(p.read("tabellen/auftrag.yaml").contains("schluessel: [id]"));
    assert!(load().contains("vollständig gelesen, 3 Zeilen"));
    let first = ["1|ä|10.50|20000|true", "2|b|20.00|0|false", "3|a|5.00|NULL|NULL"];
    assert_eq!(p.query(ALL), first);

    // From here on the test itself reads the log of the server, not its agent.
    let patiently = |text: &str| {
        let again = |_| admin.execute(text).inspect_err(|_| std::thread::sleep(Duration::from_millis(500))).is_ok();
        assert!((0..40).any(again), "{:?}", admin.execute(text));
    };
    patiently("EXEC sys.sp_cdc_stop_job 'capture'");
    std::thread::sleep(Duration::from_secs(2));
    let scan = || patiently("EXEC sys.sp_cdc_scan");
    let out = load();
    assert!(out.contains("keine neuen Änderungen"), "{out}");
    sql("UPDATE dbo.auftrag SET betrag = 11 WHERE id = 1");
    sql("UPDATE dbo.auftrag SET id = 4, vermerk = NULL WHERE id = 2");
    sql("BEGIN TRAN; DELETE FROM dbo.auftrag; ROLLBACK");
    sql("BEGIN TRAN; INSERT INTO dbo.auftrag (id, kunde, betrag, vermerk) VALUES (5, 'c', 1, 'x'); SAVE TRAN x; DELETE FROM dbo.auftrag WHERE id = 1; ROLLBACK TRAN x; DELETE FROM dbo.auftrag WHERE id = 3; COMMIT");
    assert!(load().contains("keine neuen Änderungen"));
    scan();
    for _ in 0..2 {
        let out = ok(&["vorschau", "PROJEKT"]);
        assert!(out.contains("Lieferung 2: 5 Änderungen"), "{out}");
    }
    assert!(load().contains("Lieferung 2: 5 Änderungen"));
    // Also the long value that did not change and that does not fit beside the others.
    assert_eq!(p.query(ALL), ["1|ä|11.00|20000|true", "4|b|20.00|NULL|false", "5|c|1.00|1|NULL"]);
    assert!(load().contains("keine neuen Änderungen"));

    // Keys that move to where others were, in one command.
    sql("UPDATE dbo.auftrag SET id = id + 1");
    scan();
    load();
    assert_eq!(p.query("SELECT id, kunde FROM auftrag ORDER BY id"), ["2|ä", "5|b", "6|c"]);

    // What the server has thrown away cannot be caught up with.
    sql("UPDATE dbo.auftrag SET betrag = 7");
    scan();
    sql("DECLARE @l binary(10) = sys.fn_cdc_get_max_lsn(); EXEC sys.sp_cdc_cleanup_change_table @capture_instance = 'dbo_auftrag', @low_water_mark = @l");
    let out = load();
    assert!(out.contains("nicht mehr vollständig da"), "{out}");
    assert_eq!(p.query("SELECT COUNT(*) AS n, SUM(betrag) AS s FROM auftrag"), ["3|21.00"]);

    // Another type can change what all rows say.
    sql("ALTER TABLE dbo.auftrag ALTER COLUMN zeit datetime2(0)");
    assert!(load().contains("wurde geändert"));

    // A new column needs a second recording.
    sql("ALTER TABLE dbo.auftrag ADD neu int");
    let raw = p.read("tabellen/auftrag_roh.yaml");
    p.write("tabellen/auftrag_roh.yaml", &raw.replacen("felder:\n", "felder:\n  neu: ganzzahl\n", 1));
    let e = app(&["ausfuehren", "PROJEKT"]).unwrap_err();
    assert!(e.contains("\"neu\"") && e.contains("@capture_instance"), "{e}");
    sql("EXEC sys.sp_cdc_enable_table @source_schema = N'dbo', @source_name = N'auftrag', @role_name = NULL, @capture_instance = 'zweite'");
    scan();
    assert!(load().contains("vollständig gelesen, 3 Zeilen"));
    drop_all();
}
