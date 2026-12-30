//! Differential tests against the DuckDB command line. They need its path in
//! `JSSDB_DUCKDB` and otherwise only say that they were skipped. `JSSDB_SEED` and
//! `JSSDB_CASES` steer the random queries, which stay where semantics match:
//! no integer division, no integer errors, exactly summable floats, total orders.

mod common;
use common::{Rng, run};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType::*, Field, Value};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

const T: [(&str, jssdb_types::DataType); 6] =
    [("id", Int64), ("k", Int64), ("n", Int64), ("x", Float64), ("g", Utf8), ("b", Bool)];

fn table(r: &mut Rng, rows: usize) -> Vec<Vec<Value>> {
    (0..rows as i64)
        .map(|id| {
            let null = |r: &mut Rng, v| if r.below(6) == 0 { Value::Null } else { v };
            let n = Value::Int64(r.below(21) as i64 - 10);
            let x = match r.below(25) {
                0 => f64::NAN,
                1 => f64::INFINITY,
                _ => r.below(41) as f64 / 4.0 - 5.0,
            };
            let g = Value::Utf8(r.pick(&["", "a", "b", "B", "ä", "z z"]).to_string());
            let b = Value::Bool(r.below(2) == 0);
            let k = Value::Int64(r.below(12) as i64);
            vec![Value::Int64(id), k, null(r, n), null(r, Value::Float64(x)), null(r, g), null(r, b)]
        })
        .collect()
}

fn setup(r: &mut Rng) -> (Database, String) {
    let mut db = Database::default();
    let mut script = ".mode csv\n.nullvalue NULL\n".to_string();
    for (name, rows) in [("t", 60), ("u", 25)] {
        let data = table(r, rows);
        script += &format!("CREATE TABLE {name}(id BIGINT, k BIGINT, n BIGINT, x DOUBLE, g VARCHAR, b BOOLEAN);\n");
        for row in &data {
            let cells: Vec<_> = row
                .iter()
                .map(|v| match v {
                    Value::Utf8(_) | Value::Float64(_) => format!("'{v}'"),
                    v => v.to_string(),
                })
                .collect();
            script += &format!("INSERT INTO {name} VALUES ({});\n", cells.join(","));
        }
        let fields = T.iter().map(|(n, t)| Field::new(*n, *t, true)).collect();
        db.insert(name, Table::from_rows(fields, &data).unwrap());
    }
    (db, script)
}

/// Run all queries in one process; `None` if DuckDB is not configured.
fn duckdb(mut script: String, queries: &[String]) -> Option<Vec<Vec<String>>> {
    let Ok(exe) = std::env::var("JSSDB_DUCKDB") else {
        println!("skipped: JSSDB_DUCKDB is not set");
        return None;
    };
    for q in queries {
        script += &format!(".print @@@\n{q};\n");
    }
    let mut child = Command::new(&exe)
        .args(["-no-agent", "-batch", "-bail"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{exe}: {e}"));
    let mut stdin = child.stdin.take().unwrap();
    // If DuckDB stops early the write fails; its error message is shown below.
    let writer = std::thread::spawn(move || drop(stdin.write_all(script.as_bytes())));
    let mut stderr = child.stderr.take().unwrap();
    let errors = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    writer.join().unwrap();
    let errors = errors.join().unwrap();
    let ok = child.wait().unwrap().success();
    let results: Vec<Vec<String>> = out
        .split("@@@")
        .skip(1)
        .map(|s| s.trim_start_matches(['\r', '\n']).lines().skip(1).map(str::to_string).collect())
        .collect();
    assert!(ok && results.len() == queries.len(), "{errors}\n{:?}", queries.get(results.len().max(1) - 1));
    Some(results)
}

fn compare(db: &Database, script: String, queries: &[String]) {
    let Some(theirs) = duckdb(script, queries) else { return };
    let mut nonempty = 0;
    for (sql, theirs) in queries.iter().zip(theirs) {
        let ours = run(db, sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
        let parse = |line: &String| -> Vec<Value> {
            let cells: Vec<&str> = line.split(',').collect();
            assert_eq!(cells.len(), ours.schema.fields.len(), "{sql}\n{line}");
            let cell = |(c, f): (&str, &Field)| match f.ty {
                _ if c == "NULL" => Value::Null,
                Bool => Value::Bool(c.parse().unwrap()),
                Int64 => Value::Int64(c.parse().unwrap_or_else(|_| panic!("{sql}\n{c}"))),
                Float64 => Value::Float64(c.parse().unwrap()),
                Utf8 => Value::Utf8(c.trim_matches('"').into()),
            };
            cells.into_iter().zip(&ours.schema.fields).map(cell).collect()
        };
        let mut theirs: Vec<_> = theirs.iter().map(parse).collect();
        let mut rows = ours.rows.clone();
        if !ours.ordered {
            theirs.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
            rows.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
        }
        assert_eq!(rows, theirs, "ours, then DuckDB's\n{sql}");
        nonempty += usize::from(!rows.is_empty());
    }
    println!("{} queries agree with DuckDB, {nonempty} with a non-empty result", queries.len());
}

struct Gen<'a> {
    r: &'a mut Rng,
    /// Qualified column names by type; all from tables shaped like `t`.
    tables: Vec<&'static str>,
}

impl Gen<'_> {
    fn col(&mut self, names: &[&str]) -> String {
        let c = self.r.pick(names).to_string();
        match self.tables.len() {
            1 if self.r.below(2) == 0 => c,
            _ => format!("{}.{c}", self.r.pick(&self.tables)),
        }
    }
    fn int(&mut self, depth: usize) -> String {
        match self.r.below(if depth == 0 { 4 } else { 10 }) {
            8 => format!("strlen({})", self.text()),
            9 => format!("CASE {} WHEN 1 THEN {} WHEN 2 THEN 5 ELSE {} END", self.col(&["n", "k"]), self.int(0), self.int(0)),
            0..3 => self.col(&["id", "k", "n"]),
            3 => (self.r.below(15) as i64 - 5).to_string(),
            4 => format!("-{}", self.col(&["id", "n"])),
            _ => {
                let op = self.r.pick(&["+", "-", "*"]);
                format!("({} {op} {})", self.int(depth - 1), self.int(depth - 1))
            }
        }
    }
    fn float(&mut self, depth: usize) -> String {
        match self.r.below(if depth == 0 { 3 } else { 7 }) {
            0..2 => self.col(&["x"]),
            2 => self.r.pick(&["2.5e-1", "-3e0", "1.5e0"]).into(),
            3 => format!("CAST({} AS DOUBLE)", self.int(depth - 1)),
            4 => format!("({} / {})", self.float(depth - 1), self.r.pick(&["2", "4e0", "-5e-1"])),
            5 => format!("({} - {})", self.int(depth - 1), self.float(depth - 1)),
            _ => format!("({} + {})", self.float(depth - 1), self.float(depth - 1)),
        }
    }
    fn number(&mut self, depth: usize) -> String {
        if self.r.below(2) == 0 { self.int(depth) } else { self.float(depth) }
    }
    fn text(&mut self) -> String {
        match self.r.below(6) {
            0 => {
                let g = self.col(&["g"]);
                format!("CASE WHEN {} THEN {g} ELSE {} END", self.bool(0), self.r.pick(&["''", "'a'", &g]))
            }
            1 => {
                let (p, w) = [("a", "xy"), ("^(.)(.?)", "\\\\2\\1"), (" ?z$", "\\0\\0"), ("[^a-z]", ""), ("", "-")][self.r.below(5)];
                format!("regexp_replace({}, '{p}', '{w}')", self.col(&["g"]))
            }
            _ => self.col(&["g"]),
        }
    }
    fn any(&mut self) -> String {
        match self.r.below(5) {
            0 => self.text(),
            1 => self.bool(1),
            _ => self.number(2),
        }
    }
    fn bool(&mut self, depth: usize) -> String {
        let not = if self.r.below(3) == 0 { "NOT " } else { "" };
        match self.r.below(if depth == 0 { 7 } else { 10 }) {
            6 => format!("{} {not}LIKE '{}'", self.text(), self.r.pick(&["%", "", "_", "a%", "%z", "%_z%", "ä", "z_z"])),
            0 => self.col(&["b"]),
            1 => {
                let op = self.r.pick(&["=", "<>", "<", "<=", ">", ">="]);
                format!("{} {op} {}", self.number(1), self.number(1))
            }
            2 => format!("{} {} '{}'", self.col(&["g"]), self.r.pick(&["=", "<", ">="]), self.r.pick(&["a", "b", ""])),
            3 => format!("{} {not}BETWEEN {} AND {}", self.number(1), self.number(0), self.number(1)),
            4 => format!("{} IS {not}NULL", self.col(&["n", "x", "g", "b"])),
            5 => format!("{} {not}IN (1, {}, -2)", self.number(1), self.r.pick(&["3", "NULL", "5e-1", "0"])),
            7 => format!("NOT ({})", self.bool(depth - 1)),
            8 => format!("({} OR {})", self.bool(depth - 1), self.bool(depth - 1)),
            _ => format!("({} AND {})", self.bool(depth - 1), self.bool(depth - 1)),
        }
    }
    fn aggregate(&mut self) -> String {
        match self.r.below(8) {
            7 => format!("count(DISTINCT {})", self.any()),
            0 => "count(*)".into(),
            1 => format!("COUNT({})", self.any()),
            2 => format!("SUM({})", self.number(1)),
            3 => format!("avg({})", self.number(1)),
            4 => format!("sum({}) + count(*)", self.int(1)),
            _ => format!("{}({})", self.r.pick(&["min", "max"]), self.any()),
        }
    }

    fn from(&mut self) -> String {
        match self.r.below(5) {
            0 => {
                self.tables = vec!["a", "b"];
                let extra = self.r.pick(&["", " AND a.g = b.g", " AND b.x = a.n", " AND a.n + 1 = b.id"]);
                format!("t a {}JOIN u b ON {}{extra}", self.r.pick(&["", "INNER "]), self.r.pick(&["a.k = b.k", "b.k = a.n", "a.id = b.id"]))
            }
            1 => {
                self.tables = vec!["a", "b", "c"];
                "t a JOIN u b ON a.k = b.k JOIN t c ON c.id = b.id AND a.g = c.g".into()
            }
            2 => {
                self.tables = vec!["s"];
                let inner = Gen { r: &mut *self.r, tables: vec!["t"] }.bool(1);
                format!("(SELECT * FROM t WHERE {inner} ORDER BY n DESC, id LIMIT 30) AS s")
            }
            _ => {
                self.tables = vec!["t"];
                "t".into()
            }
        }
    }

    fn query(&mut self) -> String {
        let from = self.from();
        let mut tail = String::new();
        if self.r.below(3) > 0 {
            tail += &format!(" WHERE {}", self.bool(2));
            if self.r.below(3) == 0 {
                tail += &format!(" AND {}", self.bool(1));
            }
        }
        let mut items = Vec::new();
        let mut order = String::new();
        if self.r.below(2) == 0 {
            let keys: Vec<_> = (0..self.r.below(3))
                .map(|_| match self.r.below(3) {
                    0 => format!("{} + 1", self.col(&["n", "k"])),
                    _ => self.col(&["k", "g", "b", "x"]),
                })
                .collect();
            items.extend(keys.iter().cloned());
            items.extend((0..1 + self.r.below(3)).map(|_| self.aggregate()));
            if !keys.is_empty() {
                tail += &format!(" GROUP BY {}", keys.join(", "));
            }
            if self.r.below(3) == 0 {
                tail += &format!(" HAVING {} > {}", self.aggregate_number(), self.r.below(4));
            }
            if self.r.below(2) == 0 {
                order = format!("{} DESC, ", self.aggregate_number());
            }
        } else {
            items.extend((0..1 + self.r.below(4)).map(|_| self.any()));
            if self.r.below(2) == 0 {
                order = format!("{} + 1 {}, ", self.col(&["id", "n", "x"]), self.r.pick(&["", "ASC", "DESC", "NULLS FIRST", "DESC NULLS LAST"]));
            }
        }
        if self.r.below(2) == 0 {
            // Ties broken by every output column, so that both sides agree.
            let all: Vec<_> = (1..=items.len())
                .map(|i| format!("{i} {}", self.r.pick(&["", "DESC", "ASC NULLS FIRST", "DESC NULLS LAST"])))
                .collect();
            tail += &format!(" ORDER BY {order}{}", all.join(", "));
            if self.r.below(2) == 0 {
                tail += &format!(" LIMIT {}", self.r.below(12));
                if self.r.below(3) == 0 {
                    tail += &format!(" OFFSET {}", self.r.below(9));
                }
            }
        }
        let items: Vec<_> = items.iter().enumerate().map(|(i, e)| format!("{e} AS c{i}")).collect();
        format!("SELECT {} FROM {from}{tail}", items.join(", "))
    }
    fn aggregate_number(&mut self) -> String {
        format!("{}({})", self.r.pick(&["sum", "count", "max", "avg"]), self.number(1))
    }
}

fn random(offset: u64) {
    let env = |n: &str| std::env::var(n).ok().and_then(|v| v.parse::<u64>().ok());
    let seed = env("JSSDB_SEED").unwrap_or(0x5EED) * 4 + offset;
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    println!("seed {seed}");
    let (db, script) = setup(&mut r);
    let cases = env("JSSDB_CASES").unwrap_or(1000);
    let queries: Vec<_> = (0..cases).map(|_| Gen { r: &mut r, tables: vec![] }.query()).collect();
    compare(&db, script, &queries);
}

#[test]
fn random_queries_1() {
    random(0);
}
#[test]
fn random_queries_2() {
    random(1);
}

#[test]
fn fixed_queries() {
    let (db, script) = setup(&mut Rng(7));
    let queries = [
        "SELECT * FROM t",
        "SELECT id, id, n AS id_1 FROM t",
        "SELECT * FROM t JOIN u ON t.id = u.id",
        "SELECT id_1 FROM (SELECT id, n AS id FROM t)",
        "SELECT g AS key, count(*) FROM t GROUP BY key",
        "SELECT g, count(*) FROM t GROUP BY 1 HAVING count(*) > 2 AND max(x) > 1.5",
        "SELECT -id AS id FROM t ORDER BY id LIMIT 5",
        "SELECT -id AS id FROM t ORDER BY id + 0 LIMIT 5",
        "SELECT -id AS id FROM t ORDER BY t.id LIMIT 5",
        "SELECT n FROM t ORDER BY n DESC",
        "SELECT n FROM t ORDER BY n",
        "SELECT x FROM t ORDER BY x DESC NULLS FIRST",
        "SELECT g FROM t ORDER BY g",
        "SELECT id FROM t WHERE n = 3 IS NULL",
        "SELECT id FROM t WHERE NOT n = 3 AND b OR x > 0.5",
        "SELECT id FROM t WHERE n > 2.5 AND x * 2 < 7.25",
        "SELECT count(*), count(n), sum(n), avg(n), min(g), max(b) FROM t WHERE id < 0",
        "SELECT -9223372036854775808 AS a, 9223372036854775807 AS b, 1e-300 AS c FROM t LIMIT 1",
        "SELECT CAST(-7 AS DOUBLE) / 2, x / 0, 7 - 2 - 1, 2 + 3 * 4 FROM t",
        "SELECT id FROM t WHERE n NOT IN (1, NULL)",
        "SELECT sum(n), avg(x) FROM t HAVING count(*) > 1000",
        "SELECT a.id, s.m FROM t a JOIN (SELECT k, max(n) AS m FROM u GROUP BY k) s ON s.k = a.k ORDER BY s.m, 1",
    ];
    compare(&db, script, &queries.map(String::from));
}
