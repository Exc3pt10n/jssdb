//! Differential tests against the DuckDB command line. They need its path in
//! `JSSDB_DUCKDB` and otherwise only say that they were skipped. `JSSDB_SEED` and
//! `JSSDB_CASES` steer the random queries, which stay where semantics match:
//! no integer division, no integer errors, exactly summable floats, total orders.

mod common;
use common::{Rng, assert_agree, changed, defined, duckdb, run, table_rows};
use jssdb_execution::QueryResult;
use jssdb_sql::Defined;
use jssdb_storage::{Database, Object, Table};
use jssdb_types::{DataType::*, Field, Meaning, Value};

fn fields() -> Vec<Field> {
    let plain = [("id", Int64), ("k", Int64), ("n", Int64), ("x", Float64), ("g", Utf8), ("b", Bool)];
    let mut all: Vec<_> = plain.iter().map(|(n, t)| Field::new(*n, *t, true)).collect();
    all.push(Field::new("d", Int64, true).meaning(Meaning::Date));
    all.push(Field::new("p", Int64, true).meaning(Meaning::Decimal(2)));
    all.push(Field::new("ts", Int64, true).meaning(Meaning::Timestamp));
    all
}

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
            let d = Value::Int64(r.below(7) as i64 - 3);
            // Around 1970 and on both sides of full minutes, hours and days.
            let ts = (r.below(5) as i64 - 2) * [60, 3600, 43_200][r.below(3)] * 1_000_000 + r.below(3) as i64 - 1;
            let ts = Value::Int64(ts);
            let x = Value::Float64(x);
            let p = Value::Int64((r.below(9) as i64 - 4) * [1, 25, 50, 100][r.below(4)]);
            vec![Value::Int64(id), k, null(r, n), null(r, x), null(r, g), null(r, b), null(r, d), null(r, p), null(r, ts)]
        })
        .collect()
}

fn setup(r: &mut Rng) -> (Database, String) {
    let mut db = Database::default();
    let mut script = String::new();
    for (name, rows) in [("t", 60), ("u", 25)] {
        let data = table(r, rows);
        script += &format!("CREATE TABLE {name}(id BIGINT, k BIGINT, n BIGINT, x DOUBLE, g VARCHAR, b BOOLEAN, d DATE, p DECIMAL(9,2), ts TIMESTAMP);\n");
        for row in &data {
            let cells: Vec<_> = row
                .iter()
                .zip(fields())
                .map(|(v, f)| match v {
                    Value::Null => "NULL".into(),
                    v => format!("'{}'", f.show(v)),
                })
                .collect();
            script += &format!("INSERT INTO {name} VALUES ({});\n", cells.join(","));
        }
        db.insert(name, Table::from_rows(fields(), &data).unwrap());
    }
    (db, script)
}

fn compare(db: &Database, script: String, queries: &[String]) {
    let Some(theirs) = duckdb(script, queries) else { return };
    let mut nonempty = 0;
    for (sql, theirs) in queries.iter().zip(theirs) {
        let ours = run(db, sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
        assert_agree(sql, &ours, &theirs);
        nonempty += usize::from(!ours.rows.is_empty());
    }
    println!("{} queries agree with DuckDB, {nonempty} with a non-empty result", queries.len());
}

struct Gen<'a> {
    r: &'a mut Rng,
    /// Qualified column names by type; all from tables shaped like `t`.
    tables: Vec<&'static str>,
    /// What the query has to define after WINDOW.
    windows: Vec<String>,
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
        match self.r.below(if depth == 0 { 4 } else { 12 }) {
            10 => format!("extract({} FROM {})", self.r.pick(&["year", "MONTH", "day", "second", "MINUTE", "hour"]), self.timestamp()),
            11 => format!("({} - {})", self.date(), self.date()),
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
    fn decimal(&mut self, depth: usize) -> String {
        match self.r.below(if depth == 0 { 3 } else { 7 }) {
            0..2 => self.col(&["p"]),
            6 => {
                let mut one = || self.r.pick(&["0.005", "0.5", "1", "-0.25", "p", "k", "NULL"]);
                let (a, b, c) = (one(), one(), one());
                let of = self.col(&["k"]);
                format!("CASE {of} WHEN 1 THEN {a} WHEN 2 THEN {b} WHEN 3 THEN {c} ELSE p END")
                    .replace('p', &self.col(&["p"])).replace(" k ", &format!(" {} ", self.col(&["k"])))
            }
            2 => format!("({} + {})", self.col(&["p"]), self.r.pick(&["0.5", "1", "-1.125"])),
            3 => format!("({} * {})", self.decimal(depth - 1), self.r.pick(&["0.1", "3", "(1 - 0.05)", "k"]).replace('k', &self.col(&["k"]))),
            4 if self.r.below(2) == 0 => {
                let (a, b, c) = (self.decimal(depth - 1), self.decimal(0), self.col(&["p"]));
                format!("COALESCE(NULLIF({a}, {b}), {c}, 0)")
            }
            4 => format!("CASE WHEN {} THEN {} ELSE 0 END", self.bool(0), self.decimal(depth - 1)),
            _ => {
                let op = self.r.pick(&["+", "-", "*"]);
                format!("({} {op} {})", self.decimal(depth - 1), self.decimal(depth - 1))
            }
        }
    }
    fn number(&mut self, depth: usize) -> String {
        if self.r.below(2) == 0 { self.int(depth) } else { self.float(depth) }
    }
    fn text(&mut self) -> String {
        match self.r.below(6) {
            5 if self.r.below(2) == 0 => format!("substring({}, {}, {})", self.col(&["g"]), 1 + self.r.below(4), self.r.below(3)),
            0 => {
                let g = self.col(&["g"]);
                format!("CASE WHEN {} THEN {g} ELSE {} END", self.bool(0), self.r.pick(&["''", "'a'", &g]))
            }
            1 => {
                let (p, w) = [("a", "xy"), ("^(.)(.?)", "\\\\2\\1"), (" ?z$", "\\0\\0"), ("[^a-z]", ""), ("", "-")][self.r.below(5)];
                format!("regexp_replace({}, '{p}', '{w}')", self.col(&["g"]))
            }
            2 if self.r.below(2) == 0 => {
                let (a, b) = (self.col(&["g", "n", "d", "ts", "p", "b"]), self.col(&["g", "id"]));
                match self.r.below(3) {
                    0 => format!("({a} || '-' || {b})"),
                    1 => format!("concat({a}, {b})"),
                    _ => format!("CAST({a} AS VARCHAR)"),
                }
            }
            2 => format!("{}({})", self.r.pick(&["lower", "UPPER"]), self.col(&["g"])),
            _ => self.col(&["g"]),
        }
    }
    fn date(&mut self) -> String {
        match self.r.below(4) {
            0 => format!("({} + {})", self.col(&["d"]), self.r.below(4)),
            1 => format!("CAST({} AS DATE)", self.col(&["d", "ts"])),
            _ => self.col(&["d"]),
        }
    }
    fn timestamp(&mut self) -> String {
        match self.r.below(4) {
            0 | 1 => format!("date_trunc('{}', {})", self.r.pick(&["second", "minute", "HOUR", "day", "week", "month", "Quarter", "year"]), self.col(&["ts"])),
            2 => format!("CAST({} AS TIMESTAMP)", self.col(&["d"])),
            _ => self.col(&["ts"]),
        }
    }
    fn any(&mut self) -> String {
        match self.r.below(9) {
            7 => self.decimal(2),
            8 => format!("({} / {})", self.decimal(1), self.r.pick(&["4", "0.5", "-2e0"])),
            5 => self.date(),
            6 => self.timestamp(),
            0 => self.text(),
            1 => self.bool(1),
            _ => self.number(2),
        }
    }
    fn bool(&mut self, depth: usize) -> String {
        let not = if self.r.below(3) == 0 { "NOT " } else { "" };
        match self.r.below(if depth == 0 { 11 } else { 14 }) {
            9 => format!("{} {} {}", self.decimal(1), self.r.pick(&["=", "<>", "<", ">="]), match self.r.below(4) {
                0 => self.decimal(1),
                1 => self.int(0),
                2 => self.float(0),
                _ => self.r.pick(&["0.5", "0.06 - 0.01", "0.125", "1"]).into(),
            }),
            10 => format!("{} {not}BETWEEN {} AND 0.5", self.decimal(0), self.decimal(0)),
            7 => {
                let day = self.r.pick(&["'1970-01-02'", "DATE '1969-12-31'", "TIMESTAMP '1970-01-01 01:00:00'"]);
                let t = if day.starts_with('T') || self.r.below(2) == 0 { self.timestamp() } else { self.date() };
                format!("{t} {} {day}", self.r.pick(&["=", "<", ">="]))
            }
            8 => format!("{} {not}BETWEEN {} AND '1970-01-03'", self.date(), self.date()),
            6 => format!("{} {not}LIKE '{}'", self.text(), self.r.pick(&["%", "", "_", "a%", "%z", "%_z%", "ä", "z_z"])),
            0 => self.col(&["b"]),
            1 => {
                let op = self.r.pick(&["=", "<>", "<", "<=", ">", ">="]);
                format!("{} {op} {}", self.number(1), self.number(1))
            }
            2 => format!("{} {} '{}'", self.col(&["g"]), self.r.pick(&["=", "<", ">="]), self.r.pick(&["a", "b", ""])),
            3 => format!("{} {not}BETWEEN {} AND {}", self.number(1), self.number(0), self.number(1)),
            4 if self.r.below(3) == 0 => format!("({}) IS {not}{}", self.bool(0), self.r.pick(&["TRUE", "FALSE"])),
            4 => format!("{} IS {not}NULL", self.col(&["n", "x", "g", "b", "d"])),
            5 => format!("{} {not}IN (1, {}, -2)", self.number(1), self.r.pick(&["3", "NULL", "5e-1", "0"])),
            11 => format!("NOT ({})", self.bool(depth - 1)),
            12 => format!("({} OR {})", self.bool(depth - 1), self.bool(depth - 1)),
            _ => format!("({} AND {})", self.bool(depth - 1), self.bool(depth - 1)),
        }
    }
    fn aggregate(&mut self) -> String {
        match self.r.below(9) {
            8 => format!("{}({})", self.r.pick(&["sum", "avg"]), self.decimal(1)),
            7 => format!("count(DISTINCT {})", self.any()),
            0 => "count(*)".into(),
            1 => format!("COUNT({})", self.any()),
            2 => format!("SUM({})", self.number(1)),
            3 => format!("avg({})", self.number(1)),
            4 => format!("sum({}) + count(*)", self.int(1)),
            _ => format!("{}({})", self.r.pick(&["min", "max"]), self.any()),
        }
    }

    /// An aggregate that is no window function. Infinities have no difference to interpolate.
    fn other_aggregate(&mut self) -> String {
        let of = match self.r.below(10) {
            7 => {
                let x = self.number(1);
                let f = self.r.pick(&["stddev", "stddev_samp", "stddev_pop", "variance", "var_samp", "var_pop"]);
                // DuckDB loses digits if the values are large and close to each other, such as years.
                return format!("round({f}({x}) FILTER (WHERE {x} BETWEEN -1e6 AND 1e6), 6)");
            }
            8 => {
                // DuckDB writes -0.0.
                let (x, by) = (format!("NULLIF({}, 0)", self.number(1)), self.any());
                let to = self.r.pick(&["", " DESC", " NULLS FIRST", " DESC NULLS LAST"]);
                let sep = self.r.pick(&[", ", "", "ä|"]);
                format!("string_agg(CAST({x} AS VARCHAR), '{sep}' ORDER BY {by}{to}, CAST({x} AS VARCHAR))")
            }
            9 => {
                let x = format!("NULLIF({}, 0)", self.number(1));
                format!("string_agg(DISTINCT CAST({x} AS VARCHAR), '-' ORDER BY CAST({x} AS VARCHAR){})", self.r.pick(&["", " DESC"]))
            }
            0 | 1 if self.tables.len() == 1 => {
                // Each row has an id of its own, so there is one answer.
                let by = self.r.pick(&["id", "-id", "CASE WHEN n > 0 THEN id END", "CAST(id AS VARCHAR)"]);
                format!("{}({}, {by})", self.r.pick(&["arg_max", "arg_min", "max_by", "min_by"]), self.any())
            }
            2 => {
                let x = self.number(1);
                // Other shares are rounded in different places, which shows if the result is near 0.
                let q = self.r.pick(&["0.5", "0", "1", "0.25", "0.75", "0.375"]);
                let call = match self.r.below(3) {
                    0 => format!("median({x})"),
                    1 => format!("quantile_cont({x}, {q})"),
                    _ => format!("percentile_cont({q}) WITHIN GROUP (ORDER BY {x}{})", self.r.pick(&["", " DESC"])),
                };
                return format!("{call} FILTER (WHERE {x} BETWEEN -1e6 AND 1e6)");
            }
            3 => format!("quantile_disc({}, {})", self.any(), self.r.pick(&["0.5", "0", "1", "0.25", "0.9"])),
            4 => format!("{}(DISTINCT {})", self.r.pick(&["sum", "avg", "min"]), self.number(1)),
            5 => format!("{}({})", self.r.pick(&["bool_and", "bool_or", "count_if"]), self.bool(1)),
            _ => self.aggregate().replace(" + count(*)", ""),
        };
        let of = if self.r.below(2) == 0 { of } else { format!("{of} FILTER (WHERE {})", self.bool(1)) };
        // Without any row DuckDB gives NULL.
        if of.starts_with("count_if") { format!("coalesce({of}, 0)") } else { of }
    }

    /// A window function over the rows of FROM. Where peers are not alike, the ids of all tables
    /// settle their order.
    fn window(&mut self) -> String {
        let partition: Vec<_> = (0..self.r.below(3)).map(|_| self.col(&["k", "g", "b", "d", "n"])).collect();
        let mut order: Vec<_> = (0..self.r.below(3))
            .map(|_| format!("{}{}", self.col(&["n", "x", "g", "p", "ts", "k"]), self.r.pick(&["", " DESC", " NULLS FIRST", " DESC NULLS LAST"])))
            .collect();
        let settled = self.r.below(2) == 0;
        let (call, frame) = if settled {
            order.extend(self.tables.iter().map(|t| format!("{t}.id")));
            let n = self.r.below(4);
            match self.r.below(6) {
                0 => (self.r.pick(&["row_number()", "ntile(3)", "NTILE(2)", "ntile(100)"]).into(), String::new()),
                1 => {
                    let x = self.any();
                    let n = match n { 1 => String::new(), _ if self.r.below(3) == 0 => format!(", {n}, {x}"), _ => format!(", {n}") };
                    (format!("{}({x}{n})", self.r.pick(&["lag", "LEAD"])), String::new())
                }
                2 | 3 => {
                    let x = self.any();
                    let call = match self.r.below(5) {
                        0 => format!("nth_value({x}, {})", 1 + self.r.below(3)),
                        1 => format!("first_value({x} IGNORE NULLS)"),
                        2 => format!("last_value({x} IGNORE NULLS)"),
                        _ => format!("{}({x})", self.r.pick(&["first_value", "last_value"])),
                    };
                    (call, self.frame("ROWS"))
                }
                _ => (self.aggregate(), self.frame("ROWS")),
            }
        } else if self.r.below(3) == 0 {
            (self.r.pick(&["rank()", "DENSE_RANK()", "percent_rank()", "cume_dist()"]).into(), String::new())
        } else if self.r.below(3) == 0 {
            // A distance needs one number or point in time to order by.
            let (by, far) = self.r.pick(&["n 2", "k 1", "p 1.5", "d INTERVAL 3 DAY", "ts INTERVAL '36' HOUR", "ts INTERVAL 100 DAY"]).split_once(' ').unwrap();
            order = vec![format!("{}{}", self.col(&[by]), self.r.pick(&["", " DESC", " NULLS FIRST", " DESC NULLS LAST"]))];
            let frame = self.frame("RANGE").replace(" 1 ", &format!(" {far} "));
            (self.aggregate(), frame)
        } else {
            let frame = if order.is_empty() { String::new() } else { self.frame("GROUPS") };
            (self.aggregate(), if frame.contains(['1', '2']) || self.r.below(2) == 0 { frame } else { frame.replace("GROUPS", "RANGE") })
        };
        let mut over = String::new();
        if !partition.is_empty() {
            over += &format!("PARTITION BY {} ", partition.join(", "));
        }
        if !order.is_empty() {
            over += &format!("ORDER BY {}", order.join(", "));
        }
        let call = if call.contains("DISTINCT") || call.contains(" + count(*)") { "count(*)".into() } else { call };
        if self.r.below(4) == 0 {
            // By a name, and perhaps extended.
            let name = format!("w{}", self.windows.len());
            let whole = self.r.below(2) == 0;
            self.windows.push(format!("{name} AS ({over}{})", if whole { &frame } else { "" }));
            return if whole { format!("{call} OVER {name}") } else { format!("{call} OVER ({name}{frame})") };
        }
        format!("{call} OVER ({over}{frame})")
    }

    /// The frame of a window or nothing. A distance is 1, or 2 with ROWS and GROUPS.
    fn frame(&mut self, unit: &str) -> String {
        let n = if unit == "RANGE" { "1" } else { self.r.pick(&["1", "2"]) };
        let edges = ["UNBOUNDED PRECEDING", "1 PRECEDING", "CURRENT ROW", "1 FOLLOWING", "UNBOUNDED FOLLOWING"];
        let (from, to) = (self.r.below(4), 1 + self.r.below(4));
        match self.r.below(6) {
            0 => String::new(),
            1 => format!(" {unit} {}", edges[from.min(2)]),
            _ => format!(" {unit} BETWEEN {} AND {}", edges[from.min(to)].replace('1', n), edges[from.max(to)]),
        }
    }

    fn from(&mut self) -> String {
        match self.r.below(7) {
            5 => {
                // Some joins only by WHERE, see `query`.
                self.tables = vec!["a", "b"];
                self.r.pick(&["t a, u b", "t a CROSS JOIN u b", "t a, u AS b(id, k, n)", "t a JOIN u b ON a.id < b.id AND a.g = 'a'"]).into()
            }
            6 => {
                self.tables = vec!["a", "b", "c"];
                self.r.pick(&["t a, u b, t c", "u a, t b JOIN u c ON b.k = c.id"]).into()
            }
            0 => {
                self.tables = vec!["a", "b"];
                let left = self.r.below(2) == 0;
                let extra = self.r.pick(&["", " AND a.g = b.g", " AND b.x = a.n", " AND a.p = b.p", " AND a.p = b.k", " AND a.n + 1 = b.id"]);
                let kind = if left { self.r.pick(&["LEFT ", "RIGHT ", "FULL ", "FULL OUTER "]) } else { "" };
                format!("t a {kind}JOIN u b ON {}{extra}{}", self.r.pick(&["a.k = b.k", "b.k = a.n", "a.id = b.id"]), if left && self.r.below(2) == 0 { format!(" AND {}", self.bool(1)) } else { String::new() })
            }
            1 => {
                self.tables = vec!["a", "b", "c"];
                self.r.pick(&["t a JOIN u b ON a.k = b.k JOIN t c ON c.id = b.id AND a.g = c.g",
                    "t a LEFT JOIN u b ON a.id = b.k AND b.n > 0 JOIN t c ON c.id = a.k AND b.b",
                    "t a LEFT JOIN u b ON a.id = b.k LEFT JOIN t c ON c.id = b.id AND a.x > 1",
                    "t a JOIN t c ON a.k = c.id LEFT JOIN u b ON a.id = b.k AND c.n > b.n",
                    "t a RIGHT JOIN u b ON a.id = b.k AND b.n > 0 JOIN t c ON c.id = b.id",
                    "t a JOIN u b ON a.k = b.k AND a.n > 0 RIGHT JOIN t c ON c.id = b.id AND a.x > 1",
                    "t a FULL JOIN u b ON a.id = b.k AND a.n > b.n LEFT JOIN t c ON c.id = b.id",
                    "t a LEFT JOIN u b ON a.id = b.k FULL JOIN t c ON c.id = b.id AND a.x > c.x",
                    "t a FULL JOIN u b ON a.id = b.k FULL JOIN t c ON c.id = a.k",
                    "t a CROSS JOIN u b RIGHT JOIN t c ON c.id = b.id AND c.k = a.id",
                    "t a JOIN u b USING (id) LEFT JOIN t c USING (id)", "t a JOIN u b USING (id, k) LEFT JOIN t c USING (k)", "t a FULL JOIN u b USING (k) JOIN t c ON c.id = b.id"]).into()
            }
            2 => {
                self.tables = vec!["s"];
                let inner = Gen { r: &mut *self.r, tables: vec!["t"], windows: vec![] }.bool(1);
                format!("(SELECT * FROM t WHERE {inner} ORDER BY n DESC, id LIMIT 30) AS s")
            }
            3 if self.r.below(2) == 0 => {
                self.tables = vec!["t"];
                self.r.pick(&["(WITH q AS (SELECT * FROM t), r AS (SELECT * FROM q WHERE k > 2) SELECT * FROM r) AS t", "(WITH u AS (SELECT * FROM t) SELECT a.* FROM u a JOIN u b ON a.id = b.id) AS t"]).into()
            }
            _ => {
                self.tables = vec!["t"];
                "t".into()
            }
        }
    }

    /// A subquery with one row for SELECT. With groups it cannot refer to the rows.
    fn value(&mut self, grouped: bool) -> String {
        let o = self.r.pick(&self.tables);
        let value = self.r.pick(&["count(*)", "max(w.n)", "sum(w.x) / 2", "count(DISTINCT w.k) + 1", "min(w.p)", "max(w.d)"]);
        let link = self.r.pick(&["w.k = OUTER.k", "w.id = OUTER.n AND OUTER.g = w.g", "w.k + 1 = OUTER.id", "w.n > 3"]);
        let link = if grouped { "w.k > 2".into() } else { link.replace("OUTER", o) };
        format!("(SELECT {value} FROM u w WHERE {link})")
    }

    /// A part of WHERE with a subquery over `u w`, whose names never collide with others.
    fn subquery(&mut self) -> String {
        let source = self.r.pick(&["u w", "t w", "(SELECT * FROM u WHERE k > 3) AS w", "t w JOIN (SELECT id AS v FROM u) AS v ON w.id = v.v"]);
        let outer = std::mem::replace(&mut self.tables, vec!["w"]);
        let filter = if self.r.below(2) == 0 { format!(" AND {}", self.bool(1)) } else { String::new() };
        let grouped = if self.r.below(3) == 0 { " AND w.id < 0" } else { "" };
        let column = self.r.pick(&["k", "n", "g", "p", "d", "x"]);
        let value = match self.r.below(5) {
            0 => format!("count(w.{column})"),
            1 => "count(*) + 1".into(),
            2 => format!("0.5 * sum({})", self.decimal(0)),
            3 => format!("count(DISTINCT w.{column})"),
            _ => format!("{}({})", self.r.pick(&["min", "max", "avg", "sum"]), self.number(1)),
        };
        self.tables = outer;
        let o = self.r.pick(&self.tables);
        let not = if self.r.below(2) == 0 { "NOT " } else { "" };
        let link = match self.r.below(6) {
            0 => String::new(),
            1 => format!(" AND w.n = {o}.n"),
            2 => format!(" AND {o}.g = w.g AND w.k = {o}.k"),
            3 => format!(" AND w.k + 1 = {o}.id"),
            4 => format!(" AND {o}.p = w.k"),
            _ => format!(" AND w.k = {o}.k"),
        };
        let more = self.r.pick(&["", "", " AND w.id <> OUTER.id", " AND (w.x > OUTER.x OR OUTER.b)", " AND OUTER.n > 0"]).replace("OUTER", o);
        match self.r.below(4) {
            0 => format!("{not}EXISTS (SELECT * FROM {source} WHERE true{filter}{link}{more})"),
            1 => {
                let c = self.r.pick(&["k", "id"]);
                let having = self.r.pick(&["", " HAVING count(*) > 2", " HAVING sum(w.n) > 0"]);
                let c = if self.r.below(2) == 0 { c } else { column };
                format!("{o}.{c} {not}IN (SELECT w.{c} FROM {source} WHERE true{grouped}{filter} GROUP BY w.{c}{having})")
            }
            2 => format!("{o}.{column} {not}IN (SELECT w.{column} FROM {source} WHERE true{filter}{link}{more})"),
            _ => {
                let op = self.r.pick(&["=", "<>", "<", ">="]);
                let test = format!("{} {op} (SELECT {value} FROM {source} WHERE true{grouped}{filter}{link})", self.number(1));
                if self.r.below(3) == 0 { format!("({test} OR {})", self.bool(1)) } else { test }
            }
        }
    }

    fn query(&mut self) -> String {
        let from = self.from();
        let mut tail = String::new();
        if self.tables[0] == "a" && !from.contains('=') || from.contains("a.g = 'a'") || from.contains("c.id") && from.contains(',') {
            let abc = self.r.pick(&["a.id = b.k AND c.id = a.k", "c.k = b.id AND b.g = a.g", "a.n = c.id AND b.id = a.id"]);
            let ab = self.r.pick(&["a.id = b.id", "b.k = a.id AND a.b", "a.id = b.id AND a.k < 5 OR b.id = a.id AND b.x > 0", "a.p = b.k"]);
            tail = format!(" WHERE ({})", if self.tables.len() == 3 { abc } else { ab });
            if self.r.below(2) == 0 {
                tail += &format!(" AND {}", self.bool(1));
            }
        } else if self.r.below(3) > 0 {
            tail += &format!(" WHERE {}", self.bool(2));
            if self.r.below(3) == 0 {
                tail += &format!(" AND {}", self.bool(1));
            }
        }
        if self.r.below(3) == 0 {
            for _ in 0..1 + self.r.below(2) {
                tail += if tail.is_empty() { " WHERE " } else { " AND " };
                tail += &self.subquery();
            }
            if self.r.below(3) == 0 {
                tail += &format!(" AND {}", self.bool(1));
            }
        }
        let distinct = self.r.below(4) == 0;
        let mut items = Vec::new();
        let mut order = String::new();
        if self.r.below(2) == 0 {
            let keys: Vec<_> = (0..self.r.below(3))
                .map(|_| match self.r.below(3) {
                    0 => format!("{} + 1", self.col(&["n", "k"])),
                    _ => self.col(&["k", "g", "b", "x", "d", "p", "ts"]),
                })
                .collect();
            items.extend(keys.iter().cloned());
            items.extend((0..1 + self.r.below(3)).map(|_| if self.r.below(3) == 0 { self.other_aggregate() } else { self.aggregate() }));
            if self.r.below(5) == 0 {
                items.push(self.value(true));
            }
            if self.r.below(5) == 0 {
                // Groups that agree in the order are peers, so all of these are determined.
                let call = self.r.pick(&["rank()", "dense_rank()", "sum(count(*))", "max(min(id))", "avg(sum(k))"]);
                let call = call.replace("(id)", &format!("({}.id)", self.tables[0])).replace("(k)", &format!("({}.k)", self.tables[0]));
                let by = if keys.is_empty() || self.r.below(2) == 0 { String::new() } else { format!("PARTITION BY {} ", keys[0]) };
                items.push(format!("{call} OVER ({by}ORDER BY {} DESC)", self.aggregate_number()));
            }
            if !keys.is_empty() {
                let by = keys.join(", ");
                // DuckDB confuses keys that are the same column.
                let same = keys.len() == 2 && keys[0].rsplit('.').next() == keys[1].rsplit('.').next();
                let by = if !same && self.r.below(3) == 0 {
                    items.push(format!("grouping({by})"));
                    self.r.pick(&["ROLLUP (#)", "CUBE (#)", "GROUPING SETS ((#), ())", "GROUPING SETS (#, (#))"]).replace('#', &by)
                } else {
                    by
                };
                tail += &format!(" GROUP BY {by}");
            }
            match self.r.below(6) {
                0 | 1 => tail += &format!(" HAVING {} > {}", self.aggregate_number(), self.r.below(4)),
                2 => tail += &format!(" HAVING count(*) > (SELECT min(k) FROM u) AND {} < (SELECT {} FROM u w)",
                    self.aggregate_number(), self.r.pick(&["max(id) / 2.0", "sum(x)", "count(*)"])),
                _ => {}
            }
            if self.r.below(2) == 0 {
                order = format!("{} DESC, ", self.aggregate_number());
            }
        } else {
            items.extend((0..1 + self.r.below(4)).map(|_| self.any()));
            if self.r.below(5) == 0 {
                items.push(self.value(false));
            }
            if self.r.below(4) == 0 {
                items.extend((0..1 + self.r.below(3)).map(|_| self.window()));
                let qualify = match self.r.below(6) {
                    0 => format!(" QUALIFY {} IS NOT NULL AND {}", self.window(), self.bool(1)),
                    1 => format!(" QUALIFY c{} IS NOT NULL", items.len() - 1),
                    2 => format!(" QUALIFY rank() OVER (ORDER BY {}) < 9", self.col(&["n", "k", "g"])),
                    _ => String::new(),
                };
                if !self.windows.is_empty() {
                    tail += &format!(" WINDOW {}", std::mem::take(&mut self.windows).join(", "));
                }
                tail += &qualify;
            }
            if self.r.below(2) == 0 {
                order = format!("{} + 1 {}, ", self.col(&["id", "n", "x"]), self.r.pick(&["", "ASC", "DESC", "NULLS FIRST", "DESC NULLS LAST"]));
            }
        }
        if distinct {
            order.clear();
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
        format!("SELECT {}{} FROM {from}{tail}", if distinct { "DISTINCT " } else { "" }, items.join(", "))
    }
    /// Several queries joined by UNION, INTERSECT and EXCEPT, their columns having kinds of types that mix.
    fn union(&mut self) -> String {
        let kinds: Vec<_> = (0..1 + self.r.below(3)).map(|_| self.r.below(5)).collect();
        let parts = 2 + self.r.below(3);
        let mut sql = String::new();
        let words = [" UNION ", " UNION ALL ", " UNION DISTINCT ", " INTERSECT ", " INTERSECT ALL ", " EXCEPT ", " EXCEPT ALL "];
        let words: Vec<_> = (0..=parts).map(|i| if i == 0 || i == parts { "" } else { self.r.pick(&words) }).collect();
        for i in 0..parts {
            // It comes first, so nothing else would decide the type of a NULL.
            let typed = i == 0 || words[i..i + 2].iter().any(|w| w.contains("INTERSECT"));
            let from = self.from();
            let items: Vec<_> = kinds
                .iter()
                .enumerate()
                .map(|(c, kind)| {
                    if !typed && self.r.below(8) == 0 {
                        return format!("NULL AS c{c}");
                    }
                    let e = match (kind, self.r.below(3)) {
                        (0, 0) => self.col(&["p"]),
                        (0, 1) => self.col(&["x"]),
                        (0 | 1, _) => self.int(1),
                        (2, _) => self.text(),
                        (3, 0) => self.timestamp(),
                        (3, _) => self.date(),
                        _ => self.bool(1),
                    };
                    format!("{e} AS c{c}")
                })
                .collect();
            let distinct = if self.r.below(5) == 0 { "DISTINCT " } else { "" };
            // Joins by WHERE only would pair every row with every other.
            let filter = if self.tables.len() > 1 { "a.id = b.k AND a.k < 9" } else { &self.bool(1) };
            let mut part = format!("SELECT {distinct}{} FROM {from} WHERE {filter}", items.join(", "));
            if self.r.below(5) == 0 {
                let all: Vec<_> = (1..=kinds.len()).map(|i| i.to_string()).collect();
                part = format!("({part} ORDER BY {} LIMIT {})", all.join(", "), self.r.below(20));
            }
            sql += words[i];
            sql += &part;
        }
        match self.r.below(4) {
            0 => format!("SELECT c0, count(*) FROM ({sql}) AS q WHERE c0 IS NOT NULL GROUP BY c0"),
            1 => format!("SELECT id, k FROM t WHERE k IN (SELECT id FROM u UNION ALL SELECT k FROM u WHERE n > 0) AND EXISTS ({sql})"),
            2 => {
                let all: Vec<_> = (1..=kinds.len()).map(|i| format!("{i} {}", self.r.pick(&["", "DESC"]))).collect();
                format!("{sql} ORDER BY {} LIMIT {} OFFSET {}", all.join(", "), self.r.below(30), self.r.below(5))
            }
            _ => sql,
        }
    }
    fn aggregate_number(&mut self) -> String {
        format!("{}({})", self.r.pick(&["sum", "count", "max", "avg"]), self.number(1))
    }
}

fn random(offset: u64, query: fn(&mut Gen) -> String) {
    let env = |n: &str| std::env::var(n).ok().and_then(|v| v.parse::<u64>().ok());
    let seed = env("JSSDB_SEED").unwrap_or(0x5EED) * 4 + offset;
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    println!("seed {seed}");
    let (db, script) = setup(&mut r);
    let cases = env("JSSDB_CASES").unwrap_or(1000);
    let queries: Vec<_> = (0..cases).map(|_| query(&mut Gen { r: &mut r, tables: vec![], windows: vec![] })).collect();
    compare(&db, script, &queries);
}

#[test]
fn random_queries_1() {
    random(0, |g| g.query());
}
#[test]
fn random_queries_2() {
    random(1, |g| g.query());
}
#[test]
fn random_unions() {
    random(2, |g| g.union());
}

impl Gen<'_> {
    /// A DELETE or UPDATE of `t`.
    fn change(&mut self) -> String {
        self.tables = vec!["t"];
        let alias = self.r.pick(&["", " a", " AS a"]);
        if !alias.is_empty() {
            self.tables = vec!["a"];
        }
        let mut sql = format!("DELETE FROM t{alias}");
        if self.r.below(3) > 0 {
            let set = self.set();
            if !set.is_empty() {
                sql = format!("UPDATE t{alias} SET {set}");
            }
        }
        if self.r.below(10) > 0 {
            sql += &format!(" WHERE {}", self.bool(2));
        }
        sql
    }

    /// New values for some columns, perhaps for none.
    fn set(&mut self) -> String {
            let mut set = Vec::new();
            for c in ["id", "n", "x", "g", "b", "d", "p", "ts"] {
                if self.r.below(4) > 0 {
                    continue;
                }
                let value = match (c, self.r.below(5)) {
                    (_, 0) => "NULL".into(),
                    ("id" | "n", _) => self.int(1),
                    ("x", 1) => self.int(1),
                    ("x", 2) => self.decimal(1),
                    ("x", _) => self.float(2),
                    ("g", _) => self.text(),
                    ("b", _) => self.bool(1),
                    ("d", 1) => self.timestamp(),
                    ("d", 2) => "'1999-12-31'".into(),
                    ("d", _) => self.date(),
                    ("ts", 1) => self.date(),
                    ("ts", 2) => "'1999-12-31 23:59:59.5'".into(),
                    ("ts", _) => self.timestamp(),
                    (_, 1) => self.r.pick(&["0.25", "-3", "'1.5'"]).into(),
                    (_, 2) => self.col(&["k", "n"]),
                    _ => format!("{} + {}", self.col(&["p"]), if self.r.below(3) == 0 { self.col(&["p"]) } else { self.r.pick(&["1", "0.05"]).into() }),
                };
                set.push(format!("{c} = {value}"));
            }
            set.join(", ")
    }

    /// A DELETE, UPDATE or MERGE that reads other tables.
    fn joined_change(&mut self) -> String {
        // No two rows of u have the same id.
        self.tables = vec!["t", "u"];
        let one = self.r.pick(&["t.id = u.id", "t.n = u.id", "t.k = u.id", "t.id + 1 = u.id", "u.id * 2 = t.n - 1"]).to_string();
        match self.r.below(6) {
            0 => {
                let many = self.r.pick(&["t.k = u.k", "t.g = u.g AND t.id < u.id", "t.n = u.id"]);
                format!("DELETE FROM t USING u WHERE {many} AND {}", self.bool(1))
            }
            1 | 2 => {
                let set = self.set();
                if set.is_empty() { format!("DELETE FROM t USING u WHERE {one}") } else { format!("UPDATE t SET {set} FROM u WHERE {one} AND {}", self.bool(1)) }
            }
            3 => {
                self.tables = vec!["t"];
                let (x, y) = (self.value(false), self.subquery());
                if self.r.below(2) == 0 { format!("DELETE FROM t WHERE {y}") } else { format!("UPDATE t SET b = {x} IS NULL, n = (SELECT max(id) FROM u WHERE u.k = t.k) WHERE {y}") }
            }
            _ => {
                let mut sql = format!("MERGE INTO t USING u ON {one}{}", if self.r.below(3) == 0 { format!(" AND {}", self.bool(1)) } else { String::new() });
                let some = |g: &mut Self| if g.r.below(2) == 0 { format!(" AND {}", g.bool(1)) } else { String::new() };
                for of in ["", "NOT ", " BY SOURCE"] {
                    self.tables = match of { "" => vec!["t", "u"], "NOT " => vec!["u"], _ => vec!["t"] };
                    for last in [false, true] {
                        if self.r.below(2) == 0 {
                            continue;
                        }
                        let not = if of.is_empty() { "" } else { "NOT " };
                        let by = if of == " BY SOURCE" { of } else { "" };
                        let when = if last { some(self) } else { format!(" AND {}", self.bool(1)) };
                        let set = self.set();
                        let then = match self.r.below(4) {
                            0 => "DO NOTHING".into(),
                            _ if of == "NOT " => format!("INSERT (id, g, n, p) VALUES ({}, {}, {}, 1.5)", self.int(1), self.text(), self.col(&["k", "n"])),
                            1 => "DELETE".into(),
                            _ if set.is_empty() => "DELETE".into(),
                            _ => format!("UPDATE SET {set}"),
                        };
                        sql += &format!(" WHEN {not}MATCHED{by}{when} THEN {then}");
                    }
                }
                if sql.contains("MATCHED") { sql } else { sql + " WHEN MATCHED THEN DELETE" }
            }
        }
    }
}

impl Gen<'_> {
    /// An INSERT into `t`.
    fn insert(&mut self) -> String {
        let mut names = vec!["id", "k", "n", "x", "g", "b", "d", "p", "ts"];
        let all = self.r.below(3) == 0;
        if !all {
            for i in 0..names.len() {
                let j = self.r.below(names.len());
                names.swap(i, j);
            }
            names.truncate(1 + self.r.below(names.len()));
        }
        let list = if all { String::new() } else { format!(" ({})", names.join(", ")) };
        if self.r.below(2) == 0 {
            let rows: Vec<_> = (0..1 + self.r.below(5))
                .map(|_| format!("({})", names.iter().map(|c| self.constant(c)).collect::<Vec<_>>().join(", ")))
                .collect();
            return format!("INSERT INTO t{list} VALUES {}", rows.join(", "));
        }
        let mut parts = Vec::new();
        for part in 0..1 + self.r.below(4) / 3 {
            self.tables = vec![self.r.pick(&["t", "u"])];
            let items: Vec<_> = names
                .iter()
                .map(|c| match (*c, self.r.below(6)) {
                    // In a UNION, some part must decide the type.
                    (_, 0) if part == 0 && self.r.below(4) > 0 => format!("CAST(NULL AS {})", match *c {
                        "x" => "DOUBLE",
                        "g" => "VARCHAR",
                        "b" => "BOOLEAN",
                        "d" | "ts" => "DATE",
                        _ => "BIGINT",
                    }),
                    (_, 0) if part > 0 => "NULL".into(),
                    ("id" | "k" | "n", _) => self.int(1),
                    ("x", 1) => self.int(1),
                    ("x", 2) => self.decimal(1),
                    ("x", _) => self.float(1),
                    ("g", _) => self.text(),
                    ("b", _) => self.bool(1),
                    ("d" | "ts", 1 | 2) => self.timestamp(),
                    ("d" | "ts", _) => self.date(),
                    (_, 1 | 2) => self.col(&["k", "n"]),
                    _ => self.col(&["p"]),
                })
                .collect();
            let (from, filter) = (self.tables[0], self.bool(1));
            parts.push(format!("SELECT {} FROM {from} WHERE {filter}", items.join(", ")));
        }
        let order: Vec<_> = (1..=names.len()).map(|i| i.to_string()).collect();
        let tail = if self.r.below(3) == 0 { format!(" ORDER BY {} LIMIT 7", order.join(", ")) } else { String::new() };
        format!("INSERT INTO t{list} {}{tail}", parts.join(self.r.pick(&[" UNION ", " UNION ALL "])))
    }

    fn constant(&mut self, column: &str) -> String {
        let any: &[&str] = match column {
            "id" | "k" | "n" => &["NULL", "0", "-7", "3 * (4 - 1)", "9223372036854775807", "strlen('ab')", "CASE WHEN 1 < 2 THEN 5 END"],
            "x" => &["NULL", "1", "-2.5e0", "1e0 / 4", "0.5", "CAST(3 AS DOUBLE)"],
            "g" => &["NULL", "''", "'it''s'", "'\u{e4}, b'", "substring('abc', 2, 1)"],
            "b" => &["NULL", "TRUE", "1 > 2", "NOT 'a' LIKE 'b%'", "NULL IS NULL"],
            "d" => &["NULL", "'2020-02-29'", "DATE '1969-12-31' + 3", "TIMESTAMP '2001-02-03 04:05:06'"],
            "p" => &["NULL", "1", "0.25", "-1.5", "'2.75'", "0.05 + 1", "CAST(3 AS DECIMAL(9,1)) * 2"],
            _ => &["NULL", "'2020-02-29 23:59:59.5'", "DATE '1969-12-31'", "'1999-01-01'"],
        };
        self.r.pick(any).into()
    }
}

#[test]
fn random_changes() {
    compare_changes(0xC4A9_6E55, |g| g.change());
}
#[test]
fn random_changes_with_other_tables() {
    compare_changes(0x3E26_E001, |g| g.joined_change());
}
#[test]
fn random_inserts() {
    compare_changes(0x1A5E_27D3, |g| g.insert());
}

#[test]
fn random_new_tables() {
    let mut r = Rng(0x7AB1_E5CD);
    let (db, script) = setup(&mut r);
    let queries: Vec<_> = (0..500).map(|i| {
        let mut g = Gen { r: &mut r, tables: vec![], windows: vec![] };
        format!("CREATE TABLE new AS {}", if i % 4 == 0 { g.union() } else { g.query() })
    }).collect();
    let in_duckdb = |c: &String| format!("BEGIN;\n{c};\nSELECT * FROM new;\nROLLBACK");
    let Some(theirs) = duckdb(script, &queries.iter().map(in_duckdb).collect::<Vec<_>>()) else { return };
    for (sql, theirs) in queries.iter().zip(theirs) {
        let Defined::Created(Object::Table(t)) = defined(&db, sql).unwrap_or_else(|e| panic!("{sql}\n{e}")).1 else { panic!("{sql}") };
        assert_agree(sql, &QueryResult { schema: t.schema().clone(), rows: table_rows(&t), ordered: false }, &theirs);
    }
    println!("{} new tables agree with DuckDB", queries.len());
}

fn compare_changes(seed: u64, change: fn(&mut Gen) -> String) {
    let env = |n: &str| std::env::var(n).ok().and_then(|v| v.parse::<u64>().ok());
    let mut r = Rng(seed ^ env("JSSDB_SEED").unwrap_or(0).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let (db, script) = setup(&mut r);
    let changes: Vec<_> = (0..env("JSSDB_CASES").unwrap_or(1000)).map(|_| change(&mut Gen { r: &mut r, tables: vec![], windows: vec![] })).collect();
    let in_duckdb = |c: &String| format!("BEGIN;\n{c};\nSELECT * FROM t;\nROLLBACK");
    let Some(theirs) = duckdb(script, &changes.iter().map(in_duckdb).collect::<Vec<_>>()) else { return };
    let mut sizes = std::collections::BTreeSet::new();
    for (sql, theirs) in changes.iter().zip(theirs) {
        let t = changed(&db, sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
        sizes.insert(t.rows());
        assert_agree(sql, &QueryResult { schema: t.schema().clone(), rows: table_rows(&t), ordered: false }, &theirs);
    }
    println!("{} changes agree with DuckDB", changes.len());
    assert!(sizes.len() > 20, "{sizes:?}");
}

#[test]
fn fixed_queries() {
    let (db, script) = setup(&mut Rng(7));
    let queries = [
        "SELECT * FROM t",
        "SELECT id, id, n AS id_1 FROM t",
        "SELECT * FROM t JOIN u ON t.id = u.id",
        "SELECT * FROM t JOIN u USING (id)",
        "SELECT g, k, count(*) AS c, sum(n), avg(n), min(x), grouping(g), grouping(g, k) FROM t GROUP BY ROLLUP (g, k)",
        "SELECT g, k, sum(p), count(DISTINCT n), median(n), grouping(k) AS a FROM t WHERE id > 3 GROUP BY CUBE (g, k) ORDER BY a, sum(p), 1, 2",
        "SELECT g, k, b, count(*) FROM t GROUP BY GROUPING SETS ((g, k), (b), (), ())",
        "SELECT g, k, count(*) FROM t GROUP BY g, ROLLUP (k)",
        "SELECT g, k, b, count(*) FROM t GROUP BY ROLLUP ((g, k), b), CUBE (b)",
        "SELECT g, k FROM t GROUP BY ROLLUP (g, k)",
        "SELECT g FROM t GROUP BY ROLLUP (g, g)",
        "SELECT DISTINCT g, k FROM t GROUP BY GROUPING SETS (ROLLUP (g, k), g, CUBE (k))",
        "SELECT g, count(*), sum(n) FROM t WHERE id < 0 GROUP BY ROLLUP (g)",
        "SELECT count(*), sum(n) FROM t WHERE id < 0 GROUP BY ()",
        "SELECT 1 FROM t GROUP BY ()",
        "SELECT g, k, sum(n) FROM t GROUP BY ROLLUP (g, k) HAVING grouping(k) = 1 AND count(*) > 1",
        "SELECT k % 3 AS j, count(*) * 1.0 / max(count(*)) OVER () FROM t GROUP BY ROLLUP (k % 3)",
        "SELECT id, count(*) FROM t FULL JOIN u USING (id) GROUP BY CUBE (id)",
        "SELECT g, string_agg(CAST(id AS VARCHAR), ',' ORDER BY id), stddev(n) FILTER (WHERE id > 2) FROM t GROUP BY ROLLUP (g)",
        "SELECT * FROM (SELECT g, k, n FROM t) s PIVOT (sum(n) FOR k IN (1, 2, NULL, 4))",
        "SELECT * FROM (SELECT g, k, n, b FROM t) s PIVOT (sum(n) AS s, count(*) AS c FOR k IN (1 AS one, 2) b IN (true AS t, false AS f)) AS p WHERE g > 'a'",
        "SELECT * FROM t PIVOT (count(*) FOR g IN ('a' AS a, 'b' AS b) GROUP BY k)",
        "SELECT * FROM (SELECT d, n FROM t) s PIVOT (max(n) FOR d IN (DATE '1970-01-01' AS x, DATE '2013-07-01' AS y))",
        "SELECT * FROM (SELECT k, n FROM t) s PIVOT (count(DISTINCT n) FILTER (WHERE n > 0) AS c, max(n) AS r FOR k IN (1, 2, 3))",
        "SELECT * FROM (SELECT id, k, n FROM t) s UNPIVOT (v FOR what IN (k AS 'key', n))",
        "SELECT * FROM (SELECT id, k, n FROM t) s UNPIVOT INCLUDE NULLS (v FOR what IN (k, n)) AS q WHERE id > 2",
        "SELECT DISTINCT ON (k) k, id, g FROM t ORDER BY id DESC",
        "SELECT DISTINCT ON (k, g) id FROM t ORDER BY k, g DESC, n, id LIMIT 7",
        "SELECT DISTINCT ON (1) k % 3 AS j, count(*) AS c, sum(n) FROM t GROUP BY k ORDER BY count(*), k",
        "SELECT * FROM (SELECT DISTINCT ON (g) id, rank() OVER (ORDER BY id) AS r FROM t ORDER BY n DESC NULLS LAST, id) q WHERE r > 3",
        "SELECT id FROM t WHERE id IN (SELECT DISTINCT ON (g) id FROM u ORDER BY id) AND EXISTS (SELECT DISTINCT ON (g) 1 FROM u ORDER BY id)",
        "SELECT * FROM t LEFT JOIN u USING (id, k)",
        "SELECT * FROM t RIGHT JOIN u USING (k)",
        "SELECT * FROM t FULL JOIN u USING (k, id)",
        "SELECT u.*, id, t.id, u.id FROM t FULL JOIN u USING (id)",
        "SELECT * FROM t JOIN u USING (id) LEFT JOIN t c USING (id)",
        "SELECT * FROM t FULL JOIN u USING (id) FULL JOIN (SELECT id + 3 AS id, k AS z FROM t) c USING (id)",
        "SELECT * FROM t RIGHT JOIN u USING (id) LEFT JOIN t c USING (id)",
        "SELECT id, count(*), count(t.n), sum(u.n) FROM t FULL JOIN u USING (id) GROUP BY id HAVING id > 2",
        "SELECT k + 1 AS j, max(id) FROM t FULL JOIN u USING (k, id) WHERE id % 2 = 1 GROUP BY k ORDER BY k",
        "SELECT id, sum(count(*)) OVER (ORDER BY id) FROM t RIGHT JOIN u USING (id) GROUP BY id",
        "SELECT t.id FROM t WHERE EXISTS (SELECT 1 FROM u JOIN t c USING (id) WHERE id = t.k)",
        "SELECT * FROM t RIGHT JOIN u ON t.id = u.k",
        "SELECT * FROM t FULL JOIN u ON t.id = u.k",
        "SELECT count(*) FROM t FULL JOIN u ON t.id = u.k + 5",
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
        "SELECT id || '/' || g || d, 'a' || n + 1, concat(g, '-', n, NULL, p), concat(NULL) FROM t",
        "SELECT CAST(id AS VARCHAR), n::TEXT, CAST(d AS VARCHAR), ts::VARCHAR, p::VARCHAR, b::VARCHAR FROM t",
        "SELECT CAST(x + 0.0 AS VARCHAR) FROM t WHERE x <> 0",
        "SELECT CAST(id::VARCHAR AS BIGINT), n::VARCHAR::BIGINT, d::VARCHAR::DATE, ts::VARCHAR::TIMESTAMP, p::VARCHAR::DECIMAL(18, 2), p::VARCHAR::DECIMAL(18, 1), x::VARCHAR::DOUBLE, b::VARCHAR::BOOLEAN FROM t",
        "SELECT date_diff('second', ts, ts + INTERVAL 3 DAY), datediff('minute', d, ts), date_diff('hour', ts, d), date_diff('day', ts, d), date_diff('day', d, DATE '2020-02-29'), date_diff('hour', d, d + 2) FROM t",
        "SELECT date_diff('week', d, ts), date_diff('week', ts, DATE '1969-12-28'), date_diff('month', d, DATE '1960-05-17'), date_diff('quarter', d, DATE '2031-10-01'), date_diff('quarter', DATE '2031-10-01', ts), date_diff('year', ts, TIMESTAMP '1969-12-31 23:59:59') FROM t",
        "SELECT date_diff('minute', TIMESTAMP '1969-12-31 23:59:59.5', TIMESTAMP '1970-01-01 00:00:00'), date_diff('hour', TIMESTAMP '2026-01-01 09:59:00', TIMESTAMP '2026-01-01 10:01:00') FROM t LIMIT 1",
        "SELECT extract(epoch FROM ts), epoch(ts), extract(epoch FROM d), extract(epoch FROM ts - TIMESTAMP '2026-01-01 00:00:01.25'), extract(epoch FROM (ts - TIMESTAMP '1950-06-01 12:00:00')) / 3600 FROM t",
        "SELECT sum(date_diff('minute', d, ts)), max(extract(epoch FROM ts - TIMESTAMP '2000-01-01 00:00:00')) FROM t WHERE date_diff('day', d, ts) > -100000",
        "SELECT lpad(g, 3, 'xy'), rpad(g, 5, 'äb'), lpad('größer', 3, 'x'), rpad(id::VARCHAR, 4, '0'), lpad('', 2, ' '), rpad(g || k, 0, 'x') FROM t",
        "SELECT CAST(id AS INTEGER), n::INT, CAST(id::VARCHAR AS INTEGER), TRY_CAST(g AS INTEGER) FROM t WHERE n IS NULL OR n < 100000",
        "SELECT round(x, 1), round(x), round(x * 1.005, 2), round(x / 3, 4) FROM t",
        "SELECT CAST(x AS BIGINT), CAST(x / 7 AS DECIMAL(18, 3)), CAST(x * 0.5 AS DECIMAL(18, 0)), (x / 2)::INTEGER FROM t WHERE x > -1e8 AND x < 1e8",
        "SELECT round(avg(x), 2), round(sum(x) / count(*), 1), CAST(avg(n) AS BIGINT) FROM t GROUP BY g",
        "SELECT CAST(p AS BIGINT), CAST(p / 3 AS DECIMAL(18, 2)), CAST(-p AS INTEGER) FROM t",
        "SELECT CAST(2.5 AS BIGINT), CAST(-0.5 AS BIGINT), CAST(1.005 AS DECIMAL(10, 2)), round(2.675, 2), round(-2.5) FROM t LIMIT 1",
        "SELECT round(id * 0.005::DOUBLE, 2), CAST(id * 0.005::DOUBLE AS DECIMAL(18, 2)), CAST(id * 0.5::DOUBLE AS BIGINT), round(-id * 1.115::DOUBLE, 2), CAST(-id * 1.115::DOUBLE AS DECIMAL(18, 2)) FROM t",
        "SELECT TRY_CAST(g AS BIGINT), TRY_CAST(g AS DATE), TRY_CAST(g || id AS DOUBLE), TRY_CAST(g AS TIMESTAMP) FROM t",
        "SELECT TRY_CAST(' 12 ' AS BIGINT), TRY_CAST('-12.345' AS DECIMAL(10, 2)), TRY_CAST('-0.5' AS DECIMAL(10, 0)), TRY_CAST('.5' AS DOUBLE), TRY_CAST('9223372036854775808' AS BIGINT), TRY_CAST('2027-02-30' AS DATE), TRY_CAST('' AS BIGINT) FROM t LIMIT 1",
        "SELECT sum(CAST(substring(id::VARCHAR, 1, 1) AS BIGINT)) FROM t WHERE CAST(id::VARCHAR AS BIGINT) > 2",
        "SELECT t.id FROM t JOIN u ON t.id = CAST(u.id::VARCHAR AS BIGINT)",
        "SELECT (1e0)::DOUBLE::VARCHAR, (1e15)::DOUBLE::VARCHAR, (1e16)::DOUBLE::VARCHAR, (1e20)::DOUBLE::VARCHAR, (-2.5e-5)::DOUBLE::VARCHAR, (0.0001e0)::DOUBLE::VARCHAR, (1e-300)::DOUBLE::VARCHAR, (1.7976931348623157e308)::DOUBLE::VARCHAR FROM t LIMIT 1",
        "SELECT g || '-' || k AS key, count(*), min(d::VARCHAR) FROM t WHERE g || k LIKE '%1' OR g || k > 'b' GROUP BY key",
        "SELECT t.id, u.id FROM t JOIN u ON t.g || t.k = u.g || u.k",
        "WITH RECURSIVE r(id, path) AS (SELECT id, '/' || id FROM t WHERE id < 5 UNION ALL SELECT r.id + 1, path || '/' || r.id + 1 FROM r WHERE r.id < 8) SELECT * FROM r",
        "SELECT abs(n), abs(x), abs(p), sign(n), sign(x), sign(p), abs(-2.5), abs(-3), sign(-0.5) FROM t WHERE n > -9000000000000000000 AND NOT x > 1e308",
        "SELECT n % 7, mod(n, -3), p % 7, p % 0.03, x % 3.7, mod(id, 2), -7 % 3, 7.5 % 2, -7.5 % -2 FROM t",
        "SELECT floor(x), ceil(x), ceiling(x), trunc(x), floor(p), ceil(p), trunc(p), floor(-p), ceil(-p), floor(2.5), ceil(-2.5), floor(-2.5), trunc(-2.5) FROM t",
        "SELECT greatest(id, n), least(id, n, 3), greatest(g, k::VARCHAR, 'b'), least(x, p::DOUBLE, n::DOUBLE), greatest(d, DATE '2020-01-01'), greatest(NULL, n, NULL), least(p, 1.5), greatest(b, false), greatest(n) FROM t",
        "SELECT exp(x), ln(abs(x) + 1), log10(abs(x) + 1), log(100), power(x, 2), pow(2, 10), exp(1) FROM t WHERE abs(x) < 100",
        "SELECT trim('  a b '), ltrim('  a '), rtrim(' a  '), trim(g, 'ab'), trim('xxaxx', 'x'), ltrim(g || 'a', 'a'), rtrim(g || 'a', g), trim(BOTH 'x' FROM 'xax'), trim(LEADING FROM ' a '), trim(TRAILING 'x' FROM g || 'xx') FROM t",
        "SELECT replace(g, 'a', 'xyz'), replace(g || g, g, k::VARCHAR), replace('aaa', 'aa', 'b'), replace(g, '', 'x'), length(g), length('größer'), len(g || g) FROM t",
        "SELECT left(g || 'größer', 3), right(g || 'größer', 3), left('größer', -2), right('größer', -2), left('größer', id::INTEGER % 9 - 4), right('größer', id::INTEGER % 9 - 4), left(g, 0) FROM t",
        "SELECT substring('größer', id % 5 + 1), substring('größer', id % 5 + 1, id % 3), substring(g || 'abc' FROM 2 FOR id) FROM t",
        "SELECT split_part('a-b--c', '-', id::INTEGER % 11 - 5), split_part(g || ',' || k, ',', 2) FROM t WHERE id % 11 <> 5",
        "SELECT strpos('größer', g), instr(g || 'ß', 'ß'), position('ß' IN 'größer'), strpos(g, ''), position(g || '' IN 'abab') FROM t",
        "SELECT contains(g, 'a'), contains(g || '%', '%'), starts_with(g, 'a'), starts_with(g || 'b', g), ends_with(g, 'b'), ends_with(g || 'b', k::VARCHAR), contains('abc', g), starts_with('', '') FROM t",
        "SELECT ifnull(n, 0), concat_ws(', ', g, NULL, n, 'x'), concat_ws('', g, 'y'), concat_ws('-', NULL) FROM t",
        "SELECT year(d), month(ts), day(d), hour(ts), minute(ts), second(ts), date_part('year', ts), quarter(d), week(d), dayofyear(ts), isodow(d), isoyear(d) FROM t",
        "SELECT extract(quarter FROM ts), extract(week FROM ts), extract(isoyear FROM ts), extract(dow FROM d), extract(isodow FROM ts), extract(doy FROM d), extract(quarter FROM DATE '1969-12-31'), extract(week FROM DATE '2021-01-03'), extract(dow FROM DATE '1969-12-28') FROM t",
        "SELECT last_day(d), last_day(ts), (d + INTERVAL 1 MONTH)::DATE, ts + INTERVAL 13 MONTH, ts - INTERVAL 1 YEAR, (d - INTERVAL 2 QUARTER)::DATE, ts + INTERVAL 90 MINUTE, d + INTERVAL 5 HOUR, ts - INTERVAL 2 WEEK, date_add(ts, INTERVAL 1 MONTH) FROM t",
        "SELECT g, count(*), sum(abs(n) % 10) FROM t WHERE left(g, 1) = 'a' OR n % 2 = 0 GROUP BY g, upper(left(g, 1)) ORDER BY length(g), g",
        "SELECT 1, 'a' || 'b', 2 + 3",
        "SELECT 1 AS a WHERE false",
        "SELECT count(*), max(3)",
        "SELECT 1 AS a UNION ALL SELECT id FROM t UNION SELECT 2 EXCEPT SELECT 3",
        "SELECT * FROM (SELECT 7 AS a, NULL::VARCHAR AS b) q JOIN t ON q.a = t.id",
        "SELECT id, (SELECT 5) AS f FROM t WHERE id IN (SELECT 3) AND id = (SELECT 3)",
        "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 9) SELECT i, count(t.id) FROM r LEFT JOIN t ON t.id % 9 = r.i GROUP BY i",
        "SELECT a.id, s.m FROM t a JOIN (SELECT k, max(n) AS m FROM u GROUP BY k) s ON s.k = a.k ORDER BY s.m, 1",
    ];
    compare(&db, script, &queries.map(String::from));
}

impl Gen<'_> {
    /// Chains of rows of `t` and `u`, of limited length since keys lead back.
    fn recursion(&mut self) -> String {
        // Twice, so that every column is written with its table.
        self.tables = vec!["s", "s"];
        let (table, join) = (self.r.pick(&["t", "u"]), self.r.pick(&["s.k = r.id", "s.id = r.k", "s.id = r.id + 1", "s.id = r.k AND s.g = r.g"]));
        let first = format!("SELECT s.id, s.k, s.g, 0 FROM {} s WHERE s.id < {} AND {}", self.r.pick(&["t", "u"]), self.r.below(12), self.bool(1));
        let depth = self.r.below(4);
        let step = format!("SELECT s.id, s.k, {}, depth + 1 FROM r JOIN {table} s ON {join} WHERE depth < {depth} AND {}", self.r.pick(&["r.g", "s.g", "NULL"]), self.bool(1));
        let all = self.r.pick(&["", "ALL "]);
        let from = self.r.pick(&["r", "r JOIN t ON t.id = r.k", "(SELECT * FROM r WHERE depth > 0) AS r"]);
        let select = self.r.pick(&["r.depth, count(*), sum(r.id), min(r.g)", "r.depth, count(DISTINCT r.id), max(r.k), max(r.g)"]);
        format!("WITH RECURSIVE r(id, k, g, depth) AS ({first} UNION {all}{step}) SELECT {select} FROM {from} WHERE r.id IN (SELECT id FROM r) GROUP BY r.depth")
    }
}

#[test]
fn random_recursions() {
    random(100, |g| g.recursion());
}
