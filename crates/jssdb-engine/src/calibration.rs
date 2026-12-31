//! A fixed synthetic workload that shows the cost model what this machine does.

use crate::Engine;
use jssdb_jqir::{build::*, *};
use jssdb_optimizer::{BackendKind, CalibrationReport};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Error, Field, Result, Schema, Value};

fn table(rows: usize) -> Table {
    let mix = |r: usize, s: u64| {
        let z = (r as u64 ^ s << 56).wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (z ^ z >> 29).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 20
    };
    let words = ["ash", "birch", "cedar", "elm", "fir", "oak", "pine", "yew"];
    let int = |s, m: u64| (0..rows).map(|r| Value::Int64((mix(r, s) % m) as i64)).collect::<Vec<_>>();
    let columns = [
        ("a", DataType::Int64, int(1, 100)),
        ("b", DataType::Int64, int(2, 1000)),
        ("c", DataType::Int64, int(3, 1 << 30)),
        ("x", DataType::Float64, (0..rows).map(|r| Value::Float64(mix(r, 4) as f64 / 1024.0)).collect()),
        ("y", DataType::Float64, (0..rows).map(|r| Value::Float64(mix(r, 5) as f64 / 4096.0)).collect()),
        ("s", DataType::Utf8, (0..rows).map(|r| Value::Utf8(words[mix(r, 6) as usize % 8].into())).collect()),
    ];
    let fields = columns.iter().map(|(n, t, _)| Field::new(*n, *t, false)).collect();
    let columns = columns.into_iter().map(|(_, t, v)| Column::from_values(t, v).expect("typed")).collect();
    Table::new(Schema::new(fields), columns).expect("consistent")
}

fn queries(t: &str) -> Vec<Node> {
    let all = || scan(t, &[0, 1, 2, 3, 4, 5]);
    let sum = |n: &str, e| agg(n, AggFunc::Sum, Some(e));
    let count = || agg("n", AggFunc::Count, None);
    let below = |c, v| cmp(CmpOp::Lt, col(c), int(v));
    let product = |i| arith(ArithOp::Mul, col(i), col(4));
    vec![
        scan(t, &[1]).aggregate(vec![], vec![sum("r", col(0))]),
        scan(t, &[3]).aggregate(vec![], vec![sum("r", col(0))]),
        scan(t, &[0, 1]).filter(below(0, 1)).aggregate(vec![], vec![sum("r", col(1))]),
        scan(t, &[0, 1]).filter(below(0, 50)).aggregate(vec![], vec![sum("r", col(1))]),
        scan(t, &[0, 1, 2]).filter(and(below(0, 70), below(1, 500))).aggregate(vec![], vec![count(), sum("r", col(2))]),
        all().filter(and(below(0, 24), below(1, 500))).aggregate(vec![], vec![sum("r", product(3))]),
        all().aggregate(vec![], vec![sum("r", arith(ArithOp::Add, product(3), product(4)))]),
        all().aggregate(vec![], vec![sum("r", arith(ArithOp::Add, arith(ArithOp::Mul, col(0), col(1)), col(2)))]),
        scan(t, &[1, 0]).aggregate(vec![("k", col(0))], vec![sum("r", col(1)), count()]),
        scan(t, &[5, 3]).aggregate(vec![("k", col(0))], vec![sum("r", col(1))]),
        scan(t, &[5, 1]).filter(cmp(CmpOp::Eq, col(0), text("elm"))).aggregate(vec![], vec![sum("r", col(1))]),
        scan(t, &[2, 3]).aggregate(vec![], vec![agg("a", AggFunc::Min, Some(col(0))), agg("b", AggFunc::Max, Some(col(1)))]),
    ]
}

/// Run the workload on every available backend, check that all agree, and fit the
/// cost model. `rows` is the largest table; 4 million take about ten seconds.
pub fn calibration_run(engine: &Engine, rows: usize) -> Result<CalibrationReport> {
    let mut db = Database::default();
    let sizes = [rows / 256, rows / 16, rows / 4, rows];
    let names: Vec<String> = (0..sizes.len()).map(|i| format!("t{i}")).collect();
    for (name, rows) in names.iter().zip(sizes) {
        db.insert(name, table(rows.max(1)));
    }
    db.encode_text();
    db.narrow_numbers();
    engine.refresh(&db);
    for q in names.iter().flat_map(|n| queries(n)) {
        let plan = validate(q.into_plan(&db), &db)?;
        let mut first = None;
        for kind in [BackendKind::Vectorized, BackendKind::Jit, BackendKind::Gpu] {
            for _ in 0..5 {
                let Some((r, _)) = engine.execute_on(kind, &plan, &db)? else { break };
                if !first.get_or_insert_with(|| r.clone()).same_as(&r) {
                    return Err(Error::Storage(format!("{kind:?} returned a different result; please report this")));
                }
            }
        }
    }
    Ok(engine.calibrate())
}
