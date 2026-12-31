//! The 43 queries of ClickBench on made-up rows, compared with DuckDB.
//!
//! The license of ClickBench forbids commercial use, so its files are not part of this
//! repository. `JSSDB_CLICKBENCH` names a directory with `create.sql` and `queries.sql`
//! from https://github.com/ClickHouse/ClickBench/tree/main/duckdb, and `JSSDB_DUCKDB`
//! the DuckDB command line program. Without both, the test only says that it was skipped.

mod common;
use common::{Rng, assert_agree, duckdb, run};
use jssdb_execution::QueryResult;
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Meaning, Value, time};

const ROWS: usize = 3000;

fn fields(create: &str) -> Vec<Field> {
    let body = &create[create.find('(').unwrap() + 1..create.rfind(')').unwrap()];
    let field = |line: &str| {
        let mut words = line.trim_matches([' ', ',', '\r']).split_whitespace();
        let (name, ty) = (words.next()?, words.next()?.to_ascii_uppercase());
        let (ty, meaning) = match ty.split('(').next()? {
            "SMALLINT" | "INTEGER" | "BIGINT" => (DataType::Int64, Meaning::Plain),
            "DATE" => (DataType::Int64, Meaning::Date),
            "TIMESTAMP" => (DataType::Int64, Meaning::Timestamp),
            "TEXT" | "VARCHAR" | "CHAR" => (DataType::Utf8, Meaning::Plain),
            t => panic!("unexpected type {t}"),
        };
        Some(Field::new(name, ty, !line.contains("NOT NULL")).meaning(meaning))
    };
    body.lines().filter_map(field).collect()
}

fn value(r: &mut Rng, f: &Field) -> Value {
    let day = time::parse_date("2013-07-01").unwrap() + r.below(31) as i64;
    let one_of = |r: &mut Rng, xs: &[i64]| Value::Int64(xs[r.below(xs.len())]);
    let text = |r: &mut Rng, xs: &[&str]| Value::Utf8(r.pick(xs).to_string());
    match (f.meaning, f.name.as_str()) {
        (Meaning::Date, _) => Value::Int64(day),
        (Meaning::Timestamp, _) => {
            let seconds = day * 86_400 + r.below(86_400) as i64;
            Value::Int64(seconds * time::MICROS_PER_SECOND)
        }
        _ if f.ty == DataType::Utf8 && f.nullable && r.below(50) == 0 => Value::Null,
        (_, "URL" | "Referer") => {
            let host = r.pick(&["http://www.google.com", "https://google.de", "http://a.google.ru", "https://www.example.org", "http://b.de"]);
            let path = r.pick(&["", "/", "/x", "/google/y", "/a/b?c=ü"]);
            Value::Utf8(if r.below(8) == 0 { String::new() } else { format!("{host}{path}") })
        }
        (_, "Title") => text(r, &["", "Google", "a Google b", "news", "Привет"]),
        (_, "SearchPhrase") => text(r, &["", "", "cat", "dog", "red car", "Кот"]),
        (_, "MobilePhoneModel") => text(r, &["", "", "iPad", "X 1"]),
        _ if f.ty == DataType::Utf8 => text(r, &["", "a", "b"]),
        // Values the queries ask for.
        (_, "UserID") => one_of(r, &[435090932899640449, -5, 7, 8, 9, 1 << 60, 12, 13]),
        (_, "CounterID") => one_of(r, &[62, 62, 62, 5]),
        (_, "RefererHash") => one_of(r, &[3594120000172545465, 1]),
        (_, "URLHash") => one_of(r, &[2868770270353813622, 2]),
        (_, "TraficSourceID") => one_of(r, &[-1, 6, 3]),
        (_, "WatchID") => Value::Int64(r.below(ROWS / 2) as i64),
        (_, "ResolutionWidth") => one_of(r, &[0, 1024, 1920]),
        (_, "DontCountHits" | "IsRefresh" | "IsDownload" | "AdvEngineID" | "SearchEngineID") => one_of(r, &[0, 0, 0, 2]),
        _ => Value::Int64(r.below(9) as i64),
    }
}

/// Order by all `columns` in the end, which is how JSSDB breaks ties. DuckDB returns any.
fn settled(sql: &str, columns: usize) -> String {
    let (body, limit) = sql.split_at(sql.rfind(" LIMIT ").unwrap_or(sql.len()));
    let all = (1..=columns).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    match (body.contains(" ORDER BY "), limit) {
        (true, _) => format!("{body}, {all}{limit}"),
        (false, "") => sql.to_string(),
        (false, _) => format!("{body} ORDER BY {all}{limit}"),
    }
}

#[test]
fn clickbench_queries() {
    let Ok(dir) = std::env::var("JSSDB_CLICKBENCH") else {
        println!("skipped: JSSDB_CLICKBENCH is not set");
        return;
    };
    let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).unwrap_or_else(|e| panic!("{dir}/{f}: {e}"));
    let create = read("create.sql");
    let queries = read("queries.sql");
    let queries: Vec<&str> = queries.lines().map(|q| q.trim().trim_end_matches(';')).filter(|q| !q.is_empty()).collect();
    assert_eq!(queries.len(), 43);

    let fields = fields(&create);
    assert_eq!(fields.len(), 105);
    let mut r = Rng(0xC11C);
    let rows: Vec<Vec<Value>> = (0..ROWS).map(|_| fields.iter().map(|f| value(&mut r, f)).collect()).collect();
    let mut db = Database::default();
    db.insert("hits", Table::from_rows(fields.clone(), &rows).unwrap());
    let mut encoded = db.clone();
    encoded.encode_text();
    encoded.narrow_numbers();

    // As written they must run, and give what the settled ones give. For DuckDB the thresholds,
    // made for 100M rows, are lowered so that something is left to compare.
    let small = |q: &str| {
        let q = q.replace("> 100000 ", "> 10 ");
        ["1000", "10000", "100"].iter().fold(q, |q, n| match q.strip_suffix(&format!(" OFFSET {n}")) {
            Some(q) => format!("{q} OFFSET 1"),
            None => q,
        })
    };
    let run = |db: &Database, q: &str| -> QueryResult { run(db, q).unwrap_or_else(|e| panic!("{q}\n{e}")) };
    let mut ours = Vec::new();
    let mut settled_queries = Vec::new();
    for q in &queries {
        run(&db, q);
        let q = small(q);
        let result = run(&db, &q);
        let same = settled(&q, result.schema.fields.len());
        assert!(run(&db, &same).rows == result.rows || !result.ordered, "{q}");
        assert!(run(&encoded, &q).same_as(&result), "{q}");
        assert!(!result.rows.is_empty(), "nothing to compare: {q}");
        ours.push(result);
        settled_queries.push(same);
    }

    let mut script = create;
    let cell = |(v, f): (&Value, &Field)| match v {
        Value::Null => "NULL".to_string(),
        v if f.ty == DataType::Utf8 || f.meaning != Meaning::Plain => format!("'{}'", f.show(v)),
        v => v.to_string(),
    };
    for some in rows.chunks(500) {
        let line = |r: &Vec<Value>| format!("({})", r.iter().zip(&fields).map(cell).collect::<Vec<_>>().join(","));
        script += &format!("\nINSERT INTO hits VALUES {};\n", some.iter().map(line).collect::<Vec<_>>().join(","));
    }
    let Some(theirs) = duckdb(script, &settled_queries) else { return };
    for ((q, ours), theirs) in settled_queries.iter().zip(&ours).zip(&theirs) {
        assert_agree(q, ours, theirs);
    }
    println!("all {} queries agree with DuckDB", queries.len());
}
