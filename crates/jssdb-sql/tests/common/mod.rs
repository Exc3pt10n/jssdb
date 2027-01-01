#![allow(dead_code)] // each test binary uses a part

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_jqir::{ValidatedPlan, validate};
use jssdb_sql::{Content, Defined, Replacement, SqlError, Statement, compile, compile_statement};
use jssdb_storage::{Database, Object, Room, Table, load_csv};
use jssdb_types::{Cancel, DataType::*, Field, Result, Value};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

pub const T: &str = "id:i64,g:utf8?,n:i64?,x:f64?,b:bool?\n\
    1,a,10,0.5,true\n2,b,,1.5,false\n3,a,30,,\n4,,40,-2.0,true\n5,b,50,4.0,false\n";
pub const U: &str = "id:i64,g:utf8?,w:f64\n1,a,1.0\n3,c,2.0\n3,d,3.0\n9,,4.0\n";

pub fn db() -> Database {
    let mut d = Database::default();
    d.insert("t", load_csv(T).unwrap());
    d.insert("u", load_csv(U).unwrap());
    d.insert("empty", load_csv("id:i64,x:f64?\n").unwrap());
    let e = "d:date,ts:timestamp?\n2013-07-01,2013-07-01 10:59:59.5\n2013-07-02,\n1969-12-31,1969-12-31T23:30\n";
    d.insert("e", load_csv(e).unwrap());
    d.insert("m", load_csv("id:i64,\"p:decimal(15,2)\",\"r:decimal(4,3)?\"\n1,10.50,0.125\n2,-0.05,\n3,10.50,1.000\n").unwrap());
    d.insert("Odd Name", load_csv("select:i64,a\"b:i64\n7,8\n").unwrap());
    d
}

/// Run on every backend, require agreement, and drop hidden columns.
pub fn run(d: &Database, sql: &str) -> Result<QueryResult> {
    let q = compile(sql, d).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    let plan = validate(q.plan.clone(), d).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    let v = VectorOptions::default();
    let backends = [
        Backend::Reference,
        Backend::Vectorized(v),
        Backend::Vectorized(VectorOptions::portable().with_threads(1)),
        Backend::Vectorized(v.with_batch(64).with_threads(3)),
    ];
    let mut results = backends.map(|b| execute(&plan, d, b, Limits::default())).into_iter();
    let first = results.next().unwrap();
    for r in results {
        match (&first, &r) {
            (Ok(a), Ok(b)) => assert!(a.same_as(b), "{sql}\n{:?}\n{:?}", a.rows, b.rows),
            (a, b) => assert_eq!(a.as_ref().err(), b.as_ref().err(), "{sql}"),
        }
    }
    first.map(|mut r| {
        q.strip_hidden(&mut r.schema, &mut r.rows);
        r
    })
}

/// Find the rows of a DELETE, UPDATE or MERGE on every backend and require agreement.
pub fn prepare(d: &Database, sql: &str) -> Result<(String, Replacement)> {
    let Statement::Change(c) = compile_statement(sql, d).unwrap_or_else(|e| panic!("{sql}\n{e}")) else { panic!("{sql}") };
    let v = VectorOptions::default();
    let on = |b| c.prepare(d, |p, d| execute(p, d, b, Limits::default()).map(|r| r.rows));
    let show = |r: &Result<Replacement>| match r {
        Ok(r) => {
            // Inserted rows may come in any order.
            let mut rows = table_rows(&r.added);
            let changed = rows.len() - r.inserted;
            rows[changed..].sort_by(|a, b| jssdb_execution::row_cmp(a, b));
            format!("{:?} {rows:?}", r.removed)
        }
        Err(e) => e.to_string(),
    };
    let first = on(Backend::Reference);
    for b in [v, VectorOptions::portable().with_threads(1), v.with_batch(64).with_threads(3)] {
        assert_eq!(show(&first), show(&on(Backend::Vectorized(b))), "{sql}");
        for bytes in [0, usize::MAX] {
            let got = c.prepare_in(d, Room { bytes, dir: None }, |p, d| columns(p, d, b, bytes));
            assert_eq!(show(&first), show(&got), "{sql}, as columns");
        }
    }
    first.map(|r| (c.table.clone(), r))
}

fn columns(p: &ValidatedPlan, d: &Database, o: VectorOptions, bytes: usize) -> Result<Content> {
    let room = Room { bytes, dir: None };
    jssdb_execution::collect(p, d, o, Limits::default(), room, &Cancel::new()).map(Content::Columns)
}

/// The rows that an INSERT adds, on every backend.
pub fn added(d: &Database, sql: &str) -> Result<(String, Table)> {
    let Statement::Insert(i) = compile_statement(sql, d).unwrap_or_else(|e| panic!("{sql}\n{e}")) else { panic!("{sql}") };
    let v = VectorOptions::default();
    let on = |b| i.prepare(d, |p, d| execute(p, d, b, Limits::default()).map(|r| r.rows));
    // Without an order the rows may come in any.
    let show = |r: &Result<Table>| match r {
        Ok(t) => {
            let mut rows = table_rows(t);
            rows.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
            format!("{rows:?}")
        }
        Err(e) => e.to_string(),
    };
    let first = on(Backend::Reference);
    for b in [v, VectorOptions::portable().with_threads(1), v.with_batch(64).with_threads(3)] {
        assert_eq!(show(&first), show(&on(Backend::Vectorized(b))), "{sql}");
        for bytes in [0, usize::MAX] {
            let got = i.prepare(d, |p, d| columns(p, d, b, bytes));
            assert_eq!(show(&first), show(&got), "{sql}, as columns");
        }
    }
    first.map(|t| (i.table.clone(), t))
}

/// What a CREATE or DROP does, on every backend. The result comes from the vectorized one.
pub fn defined(d: &Database, sql: &str) -> Result<(String, Defined)> {
    let Statement::Define(c) = compile_statement(sql, d).unwrap_or_else(|e| panic!("{sql}\n{e}")) else { panic!("{sql}") };
    let on = |b| c.prepare(d, |p, d| execute(p, d, b, Limits::default()).map(|r| r.rows));
    // Without an order the rows may come in any.
    let show = |r: &Result<Defined>| match r {
        Ok(Defined::Created(Object::Table(t)) | Defined::Replaced(Object::Table(t)) | Defined::Altered(Object::Table(t), ..)) => {
            let mut rows = table_rows(t);
            rows.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
            format!("{:?} {rows:?}", t.schema())
        }
        r => format!("{r:?}"),
    };
    let first = on(Backend::Vectorized(VectorOptions::default()));
    assert_eq!(show(&first), show(&on(Backend::Reference)), "{sql}");
    for bytes in [0, usize::MAX] {
        let got = c.prepare(d, |p, d| columns(p, d, VectorOptions::default(), bytes));
        assert_eq!(show(&first), show(&got), "{sql}, as columns");
    }
    first.map(|r| (c.name.clone(), r))
}

pub fn table_rows(t: &Table) -> Vec<Vec<Value>> {
    (0..t.rows()).map(|r| t.columns().iter().map(|c| c.get(r)).collect()).collect()
}

/// The table after an INSERT, DELETE or UPDATE.
pub fn changed(d: &Database, sql: &str) -> Result<Table> {
    if sql.starts_with("INSERT") {
        let (name, rows) = added(d, sql)?;
        let mut t = d.table(&name).unwrap().clone();
        t.append(&rows)?;
        return Ok(t);
    }
    let (name, r) = prepare(d, sql)?;
    let mut t = d.table(&name).unwrap().clone();
    t.remove(&r.removed)?;
    t.append(&r.added)?;
    Ok(t)
}

/// Rows as text, one string per row; sorted unless the query orders them.
pub fn rows(sql: &str) -> Vec<String> {
    let r = run(&db(), sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    let line = |row: &Vec<Value>| row.iter().zip(&r.schema.fields).map(|(v, f)| f.show(v)).collect::<Vec<_>>().join(" ");
    let mut out: Vec<_> = r.rows.iter().map(line).collect();
    if !r.ordered {
        out.sort();
    }
    out
}

pub fn names(sql: &str) -> Vec<String> {
    run(&db(), sql).unwrap().schema.fields.into_iter().map(|f| f.name).collect()
}

pub fn error(sql: &str) -> SqlError {
    match compile(sql, &db()) {
        Ok(q) => panic!("accepted: {sql}\n{:?}", q.plan),
        Err(e) => e,
    }
}

/// xorshift64*.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 33) as usize % n
    }
    pub fn pick<'a, T: ?Sized>(&mut self, xs: &[&'a T]) -> &'a T {
        xs[self.below(xs.len())]
    }
}

/// Run all queries in one process; `None` if DuckDB is not configured.
pub fn duckdb(mut script: String, queries: &[String]) -> Option<Vec<Vec<String>>> {
    let Ok(exe) = std::env::var("JSSDB_DUCKDB") else {
        println!("skipped: JSSDB_DUCKDB is not set");
        return None;
    };
    script.insert_str(0, ".mode csv\n.nullvalue NULL\nSET order_by_non_integer_literal=true;\n");
    for q in queries {
        script += &format!(".print @@@\n{q};\n");
    }
    // DuckDB 2.0.0 sometimes crashes in window functions over a full join, also with one thread.
    let (ok, results, errors) = (0..5).map(|_| run_duckdb(&exe, &script)).find_map(|r| r).expect("DuckDB crashed five times");
    assert!(ok && results.len() == queries.len(), "{errors}\n{:?}", queries.get(results.len().max(1) - 1));
    Some(results)
}

/// Whether it succeeded, the lines for each query, and its errors. `None` if a signal ended it.
fn run_duckdb(exe: &str, script: &str) -> Option<(bool, Vec<Vec<String>>, String)> {
    let mut child = Command::new(exe)
        .args(["-no-agent", "-batch", "-bail"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{exe}: {e}"));
    let mut stdin = child.stdin.take().unwrap();
    // If DuckDB stops early the write fails; its error message is shown below.
    let script = script.to_string();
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
    let status = child.wait().unwrap();
    status.code()?;
    let results: Vec<Vec<String>> = out
        .split("@@@")
        .skip(1)
        .map(|s| s.trim_start_matches(['\r', '\n']).lines().skip(1).map(str::to_string).collect())
        .collect();
    Some((status.success(), results, errors))
}

/// The fields of a line of CSV.
pub fn cells(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => {
                // The second quote of a doubled one.
                if !quoted && line[..i].ends_with('"') {
                    out.last_mut().unwrap().push('"');
                }
                quoted = !quoted;
            }
            ',' if !quoted => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

/// Compare a result with the lines DuckDB printed. Averages may differ in the last digits,
/// because DuckDB does not round its sums exactly.
pub fn assert_agree(sql: &str, ours: &QueryResult, theirs: &[String]) {
    let parse = |line: &String| -> Vec<Value> {
        let cells = cells(line);
        assert_eq!(cells.len(), ours.schema.fields.len(), "{sql}\n{line}");
        let int = |v: Option<i64>, c: &str| Value::Int64(v.unwrap_or_else(|| panic!("{sql}\n{c}")));
        let cell = |(c, f): (&String, &Field)| match f.ty {
            _ if c == "NULL" => Value::Null,
            Bool => Value::Bool(c.parse().unwrap()),
            Int64 => int(f.meaning.parse_int(c), c),
            Float64 => Value::Float64(c.parse().unwrap()),
            Utf8 => Value::Utf8(c.clone()),
        };
        cells.iter().zip(&ours.schema.fields).map(cell).collect()
    };
    let mut theirs: Vec<_> = theirs.iter().map(parse).collect();
    let mut rows = ours.rows.clone();
    if !ours.ordered {
        theirs.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
        rows.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
    }
    for (a, b) in rows.iter().zip(&mut theirs).flat_map(|(a, b)| a.iter().zip(b)) {
        if let (Value::Float64(x), Value::Float64(y)) = (a, &mut *b)
            && (*x - *y).abs() <= x.abs() * 1e-14
        {
            *y = *x;
        }
    }
    assert_eq!(rows, theirs, "ours, then DuckDB's\n{sql}");
}
