#![allow(dead_code)] // each test binary uses a part

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_jqir::validate;
use jssdb_sql::{SqlError, compile};
use jssdb_storage::{Database, load_csv};
use jssdb_types::{Result, Value};

pub const T: &str = "id:i64,g:utf8?,n:i64?,x:f64?,b:bool?\n\
    1,a,10,0.5,true\n2,b,,1.5,false\n3,a,30,,\n4,,40,-2.0,true\n5,b,50,4.0,false\n";
pub const U: &str = "id:i64,g:utf8?,w:f64\n1,a,1.0\n3,c,2.0\n3,d,3.0\n9,,4.0\n";

pub fn db() -> Database {
    let mut d = Database::default();
    d.insert("t", load_csv(T).unwrap());
    d.insert("u", load_csv(U).unwrap());
    d.insert("empty", load_csv("id:i64,x:f64?\n").unwrap());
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

/// Rows as text, one string per row; sorted unless the query orders them.
pub fn rows(sql: &str) -> Vec<String> {
    let r = run(&db(), sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    let line = |r: &Vec<Value>| r.iter().map(Value::to_string).collect::<Vec<_>>().join(" ");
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
