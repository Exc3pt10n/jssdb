//! Points in time and time zones, against results worked out by hand.

mod common;
use common::{added, changed, db, defined, run};
use jssdb_sql::ErrorKind::{self, *};
use jssdb_sql::{compile, compile_statement};
use jssdb_storage::{Database, load_csv};

fn zoned() -> Database {
    let mut d = db();
    // The two hours around each change of the clocks in Berlin, and a time in the south.
    let z = "id:i64,at:timestamptz?,ts:timestamp?\n1,2027-03-28 01:59:59+01,2027-03-28 01:59:59\n2,2027-03-28T03:00+02:00,2027-03-28 02:30\n\
             3,2027-10-31 00:30Z,2027-10-31 02:30\n4,2027-10-31 01:30:00.25,2027-10-31 03:00\n5,,\n6,2027-07-01 08:00-0330,2027-07-01 00:00\n";
    d.insert("z", load_csv(z).unwrap());
    d
}

fn rows(d: &Database, sql: &str) -> Vec<String> {
    let r = run(d, sql).unwrap();
    let meanings = compile(sql, d).unwrap().meanings;
    let fields: Vec<_> = r.schema.fields.iter().zip(meanings).map(|(f, m)| f.clone().meaning(m)).collect();
    r.rows.iter().map(|r| fields.iter().zip(r).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|")).collect()
}

#[test]
fn points_in_time_show_what_clocks_did() {
    let d = zoned();
    assert_eq!(rows(&d, "SELECT id, at, at AT TIME ZONE 'Europe/Berlin' AS b, timezone('America/St_Johns', at) AS s FROM z ORDER BY id"), [
        "1|2027-03-28 00:59:59+00|2027-03-28 01:59:59|2027-03-27 22:29:59",
        "2|2027-03-28 01:00:00+00|2027-03-28 03:00:00|2027-03-27 22:30:00",
        "3|2027-10-31 00:30:00+00|2027-10-31 02:30:00|2027-10-30 22:00:00",
        "4|2027-10-31 01:30:00.25+00|2027-10-31 02:30:00.25|2027-10-30 23:00:00.25",
        "5|NULL|NULL|NULL",
        "6|2027-07-01 11:30:00+00|2027-07-01 13:30:00|2027-07-01 09:00:00",
    ]);
    // The other way. 02:30 was skipped in March and shown twice in October.
    assert_eq!(rows(&d, "SELECT id, ts AT TIME ZONE 'europe/berlin' AS u FROM z WHERE id <> 5 ORDER BY id"), [
        "1|2027-03-28 00:59:59+00", "2|2027-03-28 01:30:00+00", "3|2027-10-31 01:30:00+00", "4|2027-10-31 02:00:00+00", "6|2027-06-30 22:00:00+00",
    ]);
    // The day on which something happened depends on the place.
    assert_eq!(rows(&d, "SELECT CAST(at AT TIME ZONE 'Asia/Tokyo' AS DATE) AS d, count(*) AS n FROM z GROUP BY CAST(at AT TIME ZONE 'Asia/Tokyo' AS DATE) ORDER BY 1"),
        ["2027-03-28|2", "2027-07-01|1", "2027-10-31|2", "NULL|1"]);
}

#[test]
fn without_a_zone_utc_is_meant() {
    let d = zoned();
    for (condition, want) in [
        ("at = TIMESTAMPTZ '2027-03-28 02:00+01'", "2"), ("at = '2027-03-28 03:00:00+02'", "2"), ("at = TIMESTAMP WITH TIME ZONE '2027-03-28 01:00Z'", "2"),
        ("at = TIMESTAMP '2027-03-28 01:00:00'", "2"), ("at >= DATE '2027-07-02'", "3,4"), ("at BETWEEN '2027-03-28' AND '2027-07-01 13:30+02'", "1,2,6"),
        ("CAST(at AS DATE) = DATE '2027-07-01'", "6"), ("at = CAST('2027-10-31 00:30+00' AS TIMESTAMPTZ)", "3"), ("EXTRACT(HOUR FROM at) = 11", "6"),
        ("EXTRACT(EPOCH FROM at) = 1806195600", "2"), ("at < ts", "1,2,3,4"), ("DATE_DIFF('minute', at, ts) = 90", "2,4"), ("at::text = '2027-10-31 01:30:00.25+00'", "4"),
        ("at = '2027-07-01 13:30' AT TIME ZONE 'Europe/Berlin' AT TIME ZONE 'UTC'", ""), ("at = TIMESTAMP '2027-07-01 13:30' AT TIME ZONE 'Europe/Berlin'", "6"),
        ("at + INTERVAL '1' DAY = '2027-07-02 11:30'", "6"), ("COALESCE(at, TIMESTAMPTZ '2000-01-01') = '2000-01-01Z'", "5"),
    ] {
        let sql = format!("SELECT id FROM z WHERE {condition} ORDER BY id");
        assert_eq!(rows(&d, &sql).join(","), want, "{condition}");
    }
    assert_eq!(rows(&d, "SELECT DATE_TRUNC('hour', at) AS h, DATE_TRUNC('month', at) AS m, DATE_TRUNC('day', ts) AS t, CAST(at AS TIMESTAMP) AS p FROM z WHERE id = 4"),
        ["2027-10-31 01:00:00+00|2027-10-01 00:00:00+00|2027-10-31 00:00:00|2027-10-31 01:30:00.25"]);
    // An hour before 01:30:00.25 is later than 00:30.
    assert_eq!(rows(&d, "SELECT id, count(*) OVER (ORDER BY at RANGE INTERVAL '1' HOUR PRECEDING) AS n FROM z WHERE id <> 5 ORDER BY id"), ["1|1", "2|2", "3|1", "4|1", "6|1"]);
    assert_eq!(rows(&d, "SELECT max(at) AS a, min(at) AS b FROM z"), ["2027-10-31 01:30:00.25+00|2027-03-28 00:59:59+00"]);
}

#[test]
fn columns_of_this_type() {
    let mut d = zoned();
    let (name, done) = defined(&d, "CREATE TABLE n (at TIMESTAMPTZ UNIQUE DEFAULT '2027-01-01 01:00+01', b TIMESTAMP WITH TIME ZONE, c TIMESTAMP WITHOUT TIME ZONE)").unwrap();
    done.switches(&name).into_iter().for_each(|(n, o)| d.put(&n, o));
    let fields: Vec<_> = d.table("n").unwrap().schema().fields.iter().map(|f| f.type_name().to_string()).collect();
    assert_eq!(fields, ["timestamptz", "timestamptz", "timestamp"]);
    for sql in ["INSERT INTO n (b, c) VALUES ('2027-01-01 12:00-01', '2027-01-01 12:00')", "INSERT INTO n SELECT at, ts, at FROM z WHERE id = 2"] {
        let (_, t) = added(&d, sql).unwrap();
        d.replace_rows("n", &[], &t).unwrap();
    }
    assert_eq!(rows(&d, "SELECT * FROM n ORDER BY at"), [
        "2027-01-01 00:00:00+00|2027-01-01 13:00:00+00|2027-01-01 12:00:00", "2027-03-28 01:00:00+00|2027-03-28 02:30:00+00|2027-03-28 01:00:00",
    ]);
    let new = changed(&d, "MERGE INTO n USING z ON n.at = z.at WHEN MATCHED THEN UPDATE SET b = z.ts AT TIME ZONE 'Europe/Berlin', c = z.at AT TIME ZONE 'Europe/Berlin'
        WHEN NOT MATCHED AND z.id = 6 THEN INSERT (at, b) VALUES (DEFAULT, z.at)").unwrap();
    d.insert("n", new);
    assert_eq!(rows(&d, "SELECT * FROM n ORDER BY at, b"), [
        "2027-01-01 00:00:00+00|2027-01-01 13:00:00+00|2027-01-01 12:00:00", "2027-01-01 00:00:00+00|2027-07-01 11:30:00+00|NULL",
        "2027-03-28 01:00:00+00|2027-03-28 01:30:00+00|2027-03-28 03:00:00",
    ]);
}

#[test]
fn what_is_refused() {
    let d = zoned();
    let check = |kind: ErrorKind, sql: &str, part: &str| {
        let e = compile_statement(sql, &d).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
    };
    check(Semantic, "SELECT at AT TIME ZONE 'Berlin' FROM z", "unknown time zone 'Berlin'");
    check(Semantic, "SELECT at AT TIME ZONE '+02' FROM z", "unknown time zone '+02'");
    check(Unsupported, "SELECT at AT TIME ZONE id FROM z", "no text literal");
    check(Semantic, "SELECT id AT TIME ZONE 'UTC' FROM z", "needs a timestamp, found i64");
    check(Semantic, "SELECT id FROM z WHERE at = '2027-01-01 12:00 CET'", "is not a timestamptz of the form");
    check(Semantic, "SELECT at + 1 FROM z", "cannot combine");
    // Still a name.
    assert_eq!(rows(&d, "SELECT at at FROM z WHERE id = 2"), ["2027-03-28 01:00:00+00"]);
}
