//! `Planner`: which plan runs, and what happens if it takes too much memory.

use jssdb_execution::{Backend, Limits, VectorOptions, execute, execute_with};
use jssdb_jqir::{Node, Plan, ValidatedPlan, validate};
use jssdb_optimizer::Planner;
use jssdb_storage::{Database, Table};
use jssdb_types::{Cancel, DataType, Error, Field, Result, Value};
use std::cell::RefCell;

/// `sales(product, amount)` with `rows` rows, `products(id, class)` with 100, `parts(id, above)` with 1,000.
fn setup(rows: i64) -> Database {
    let table = |names: [&str; 2], rows: i64, row: &dyn Fn(i64) -> [i64; 2]| {
        let rows: Vec<Vec<Value>> = (0..rows).map(|i| row(i).map(Value::Int64).to_vec()).collect();
        Table::from_rows(names.map(|n| Field::new(n, DataType::Int64, false)).to_vec(), &rows).unwrap()
    };
    let mut db = Database::default();
    db.insert("sales", table(["product", "amount"], rows, &|i| [i * 7 % 100, i]));
    db.insert("products", table(["id", "class"], 100, &|i| [i, i % 4]));
    db.insert("parts", table(["id", "above"], 1_000, &|i| [i, i / 10]));
    db
}

fn plan(sql: &str, db: &Database) -> ValidatedPlan {
    validate(jssdb_sql::compile(sql, db).unwrap().plan, db).unwrap()
}

/// The plans that a planner runs. All but the last take too much memory if `full` says so.
fn runs(sql: &str, db: &Database, full: impl Fn(usize) -> bool) -> (Vec<Plan>, Result<Vec<Vec<Value>>>) {
    let (seen, backend) = (RefCell::new(Vec::new()), Backend::Vectorized(VectorOptions::default()));
    let r = Planner::new().run(&plan(sql, db), db, backend, Limits::default(), &Cancel::new(), |p, db, limits| {
        let mut seen = seen.borrow_mut();
        seen.push(p.plan().clone());
        match full(seen.len()) {
            true => Err(Error::ResourceLimit("too much".into())),
            false => Ok(execute_with(p, db, backend, limits, &Cancel::new())?.rows),
        }
    });
    (seen.into_inner(), r)
}

const STAR: &str = "SELECT class, SUM(amount) AS total FROM (SELECT * FROM sales AS s JOIN products AS p ON p.id = s.product) AS b \
    WHERE class < 2 GROUP BY class ORDER BY class";

fn want(sql: &str, db: &Database) -> Vec<Vec<Value>> {
    execute(&plan(sql, db), db, Backend::Reference, Limits::default()).unwrap().rows
}

#[test]
fn only_queries_that_can_gain_are_rewritten() {
    let nested = "SELECT * FROM (SELECT product, SUM(amount) AS total FROM sales GROUP BY product) AS s WHERE product = 3";
    let simple = "SELECT product, SUM(amount) AS total FROM sales WHERE amount > 5 GROUP BY product ORDER BY product";
    let (small, large) = (setup(1_000), setup(30_000));
    // Only the sum under the average changes.
    let average = "SELECT product, AVG(amount) AS mean FROM sales WHERE amount > 5 GROUP BY product ORDER BY product";
    for (sql, db, changed) in [(average, &small, false), (average, &large, true), (STAR, &small, false), (STAR, &large, true), (nested, &large, true), (simple, &large, false)] {
        let (seen, r) = runs(sql, db, |_| false);
        assert_eq!(r.unwrap(), want(sql, db));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0] != *plan(sql, db).plan(), changed, "{sql}");
    }
}

#[test]
fn without_enough_memory_the_plan_as_written_runs() {
    let db = setup(30_000);
    let (seen, r) = runs(STAR, &db, |n| n == 1);
    assert_eq!((seen.len(), r.unwrap()), (2, want(STAR, &db)));
    assert_eq!(seen[1], *plan(STAR, &db).plan());
    let (seen, r) = runs(STAR, &db, |_| true);
    assert_eq!((seen.len(), r), (2, Err(Error::ResourceLimit("too much".into()))));
}

#[test]
fn a_part_that_occurs_twice_is_computed_first() {
    let db = setup(120_000);
    let sql = "WITH s AS (SELECT product, SUM(amount) AS total FROM sales GROUP BY product) \
        SELECT a.product, a.total FROM s AS a WHERE a.total = (SELECT MAX(total) FROM s) ORDER BY 1";
    let scans = |p: &Plan| {
        let mut n = 0;
        p.root.each_scan(&mut |t, _| n += usize::from(t == "sales"));
        n
    };
    let (seen, r) = runs(sql, &db, |_| false);
    assert_eq!(r.unwrap(), want(sql, &db));
    assert_eq!(seen.iter().map(scans).collect::<Vec<_>>(), [0]);
    // Then it is not kept.
    let (seen, r) = runs(sql, &db, |n| n == 1);
    assert_eq!(r.unwrap(), want(sql, &db));
    assert_eq!(seen.iter().map(scans).collect::<Vec<_>>(), [0, 2]);
}

#[test]
fn recursive_queries_and_errors_stay_the_same() {
    let db = setup(30_000);
    let sql = "WITH RECURSIVE t AS (SELECT id FROM parts WHERE id = 1 UNION ALL SELECT p.id FROM parts AS p JOIN t ON p.above = t.id) \
        SELECT COUNT(*) AS n, SUM(s.amount) AS total FROM t JOIN sales AS s ON s.product = t.id";
    let (seen, r) = runs(sql, &db, |_| false);
    assert_eq!(r.unwrap(), want(sql, &db));
    assert!(seen[0].recursions.is_empty() && matches!(seen[0].root, Node::Aggregate { .. } | Node::Project { .. }));

    let planner = Planner::new();
    let run = |sql: &str, db: &Database, on: &Database| {
        planner.execute(&plan(sql, db), on, Backend::Vectorized(VectorOptions::default()), Limits::default(), &Cancel::new())
    };
    let overflow = "SELECT SUM(s.amount + 9223372036854775807) AS n FROM sales AS s JOIN products AS p ON p.id = s.product";
    assert_eq!(run(overflow, &db, &db).err(), execute(&plan(overflow, &db), &db, Backend::Reference, Limits::default()).err());
    assert!(run(overflow, &db, &db).is_err());
    // A database with other tables of these names.
    let mut other = db.clone();
    other.insert("sales", Table::from_rows(vec![Field::new("product", DataType::Int64, false)], &vec![vec![Value::Int64(1)]; 30_000]).unwrap());
    assert!(matches!(run(STAR, &db, &other), Err(Error::Validation(_))), "{:?}", run(STAR, &db, &other).err());
    let cancel = Cancel::new();
    cancel.cancel();
    let r = planner.execute(&plan(STAR, &db), &db, Backend::Reference, Limits::default(), &cancel);
    assert_eq!(r.err(), Some(Error::Cancelled));
}

/// Aggregates that differ only in what they go by are two.
#[test]
fn the_same_value_by_different_measures() {
    let sql = "SELECT product, ARG_MAX(amount, product + amount) AS a, ARG_MAX(amount, 0 - amount) AS b, ARG_MAX(amount, 0 - amount) AS c, AVG(amount) AS m \
        FROM sales GROUP BY product ORDER BY product";
    let db = setup(30_000);
    let (seen, r) = runs(sql, &db, |_| false);
    let rows = r.unwrap();
    assert_eq!(rows, want(sql, &db));
    assert!(rows.iter().any(|row| row[1] != row[2]) && rows.iter().all(|row| row[2] == row[3]));
    assert_ne!(seen[0], *plan(sql, &db).plan());
}
