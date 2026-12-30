//! Reports how far row estimates are off (q-error) for queries on generated data,
//! and what collecting the statistics cost.
//!
//! cargo run --release -p jssdb-optimizer --example estimate_quality [ROWS]

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_optimizer::{Statistics, estimate, q_error, rewrite};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Result, Schema, Value};

fn scramble(i: u64) -> u64 {
    let z = i.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (z ^ (z >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 20
}

type Generator<'a> = (&'a str, DataType, &'a dyn Fn(u64) -> Value);

fn table(rows: u64, columns: &[Generator]) -> Result<Table> {
    let fields = columns.iter().map(|(n, t, _)| Field::new(*n, *t, true)).collect();
    let build = |(_, t, f): &Generator| Column::from_values(*t, (0..rows).map(f));
    Table::new(Schema::new(fields), columns.iter().map(build).collect::<Result<_>>()?)
}

fn main() -> Result<()> {
    let rows: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(1_000_000).max(1);
    let parts = (rows / 50).max(1);
    let mut db = Database::default();
    let unit = |i: u64| (scramble(i) % 1_000_000) as f64 / 1e6;
    db.insert("sales", table(rows, &[
        ("id", DataType::Int64, &|i| Value::Int64(i as i64)),
        ("day", DataType::Int64, &|i| Value::Int64((i * 1000 / rows) as i64)),
        // Correlated with `day`.
        ("season", DataType::Int64, &|i| Value::Int64((i * 1000 / rows / 90) as i64)),
        // Heavily skewed: half of all rows have part 0.
        ("part", DataType::Int64, &|i| Value::Int64((unit(i).powi(6) * parts as f64 * 0.999) as i64)),
        ("price", DataType::Float64, &|i| Value::Float64(-(1.0 - unit(i + 17)).ln() * 100.0)),
        ("region", DataType::Utf8, &|i| Value::Utf8(["north", "south", "east", "west"][scramble(i + 5) as usize % 4].into())),
        ("note", DataType::Utf8, &|i| if i % 10 == 0 { Value::Utf8(format!("note {i}")) } else { Value::Null }),
    ])?);
    db.insert("parts", table(parts, &[
        ("pid", DataType::Int64, &|i| Value::Int64(i as i64)),
        ("weight", DataType::Int64, &|i| Value::Int64((scramble(i) % 100) as i64)),
    ])?);
    let mut sampled = Statistics::default();
    let mut sketched = Statistics::default();
    for name in ["sales", "parts"] {
        let t = db.table(name).expect("just inserted");
        println!("sample of {name}: {:?}", sampled.collect(name, t));
        sketched.collect(name, t);
        println!("distinct sketches of {name}: {:?}", sketched.sketch_distinct(name, t));
    }

    let all = || scan("sales", &[0, 1, 2, 3, 4, 5, 6]);
    let dim = || scan("parts", &[0, 1]);
    let is = |op, c, v| cmp(op, col(c), int(v));
    let count = || vec![agg("n", AggFunc::Count, None)];
    let queries = vec![
        ("range, 10%", all().filter(is(CmpOp::Lt, 1, 100))),
        ("range, 0.01%", all().filter(cmp(CmpOp::Lt, col(0), int((rows / 10_000) as i64)))),
        ("equality, unique", all().filter(is(CmpOp::Eq, 0, 77))),
        ("equality, frequent", all().filter(is(CmpOp::Eq, 3, 0))),
        ("equality, rare", all().filter(is(CmpOp::Eq, 3, parts as i64 / 2))),
        ("correlated conjuncts", all().filter(and(is(CmpOp::Lt, 1, 90), is(CmpOp::Eq, 2, 0)))),
        ("contradicting conjuncts", all().filter(and(is(CmpOp::Lt, 1, 90), is(CmpOp::Eq, 2, 5)))),
        ("skewed float", all().filter(cmp(CmpOp::Gt, col(4), float(500.0)))),
        ("expression", all().filter(cmp(CmpOp::Lt, arith(ArithOp::Mul, col(4), to_f64(col(1))), float(1000.0)))),
        ("text and NULL", all().filter(and(cmp(CmpOp::Eq, col(5), text("east")), not(is_null(col(6)))))),
        ("group by text", all().aggregate(vec![("r", col(5))], count())),
        ("group by skewed key", all().aggregate(vec![("p", col(3))], count())),
        ("group by two keys", all().aggregate(vec![("d", col(1)), ("s", col(2))], count())),
        ("group by unique text", all().aggregate(vec![("text", col(6))], count())),
        ("join, uniform side", dim().join(all(), &[(0, 0)])),
        ("join, skewed", all().join(dim(), &[(3, 0)])),
        ("join, filtered", all().join(dim(), &[(3, 0)]).filter(is(CmpOp::Lt, 8, 10))),
        ("join, group", all().join(dim(), &[(3, 0)]).aggregate(vec![("w", col(8))], count())),
    ];
    println!("\n{:<26}{:>14}{:>14}{:>10}{:>14}{:>10}", "query", "actual", "sample", "q-error", "with sketch", "q-error");
    let mut errors = [vec![], vec![]];
    for (name, node) in queries {
        let plan = rewrite(&validate(node.into_plan(&db), &db)?, &db, &sampled);
        let backend = Backend::Vectorized(VectorOptions::default());
        let actual = execute(&plan, &db, backend, Limits::default())?.rows.len();
        print!("{name:<26}{actual:>14}");
        for (stats, errors) in [&sampled, &sketched].into_iter().zip(&mut errors) {
            let rows = estimate(&plan, stats).rows;
            let q = q_error(rows, actual as f64);
            print!("{rows:>14.1}{q:>10.2}");
            errors.push(q);
        }
        println!();
    }
    for (name, mut e) in ["sample", "with sketch"].into_iter().zip(errors) {
        e.sort_by(f64::total_cmp);
        let at = |p: usize| e[(e.len() - 1) * p / 100];
        println!("q-error, {name}: median {:.2}, 90th percentile {:.2}, maximum {:.2}", at(50), at(90), at(100));
    }
    Ok(())
}
