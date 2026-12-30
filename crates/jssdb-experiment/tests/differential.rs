//! Random groupings on random layouts against the reference interpreter.

use jssdb_execution::{Backend, Limits, execute};
use jssdb_experiment::layout::{Text, sorted, with_text};
use jssdb_experiment::queries;
use jssdb_experiment::run::{Bench, Kernel};
use jssdb_jqir::validate;
use jssdb_storage::{Column, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::collections::BTreeMap;

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.next(of.len() as u64) as usize]
    }
}

const ZONE: u64 = 65_536;

fn table(rng: &mut Rng, rows: u64) -> Table {
    let ids = 1 + rng.next(rows.max(1));
    let int = |f: &mut dyn FnMut() -> i64| (0..rows).map(|_| Value::Int64(f())).collect::<Vec<_>>();
    let columns = [
        ("small", int(&mut || rng.next(7) as i64 - 3)),
        ("mid", int(&mut || rng.next(5000) as i64 - 100)),
        ("id", int(&mut || (rng.next(ids) as i64).wrapping_mul(0x1234_5678_9ABC_DEF1))),
        ("wide", int(&mut || (rng.next(9) as i64 - 4).wrapping_mul(i64::MAX / 4))),
        ("one", int(&mut || 42)),
    ];
    let text = (0..rows).map(|_| match rng.next(3) {
        0 => Value::Utf8(String::new()),
        _ => Value::Utf8(format!("t{}", rng.next(40))),
    });
    let mut fields: Vec<Field> = columns.iter().map(|(n, _)| Field::new(*n, DataType::Int64, false)).collect();
    fields.push(Field::new("text", DataType::Utf8, false));
    let mut data: Vec<Column> =
        columns.into_iter().map(|(_, v)| Column::from_values(DataType::Int64, v).unwrap()).collect();
    data.push(Column::from_values(DataType::Utf8, text).unwrap());
    Table::new(Schema::new(fields), data).unwrap()
}

fn query(rng: &mut Rng) -> String {
    let all = ["small", "mid", "id", "wide", "one", "text", "mid / 60 - mid / 3600 * 60", "small * 3 + 1"];
    let mut keys = vec![];
    for _ in 0..1 + rng.next(3) {
        let k = rng.pick(&all);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let tests = [
        "small <> 0", "mid >= 100", "mid < 2000", "text <> ''", "text = 't7'", "text < 't3'", "text >= 'nothing'",
        "small IN (-1, 2)", "NOT (mid > 10 AND small = 1)", "id > 0", "5 > small", "one = 41", "id = 0", "mid - small > 9",
    ];
    let filter: Vec<&str> = (0..rng.next(4)).map(|_| rng.pick(&tests)).collect();
    let filter = if filter.is_empty() { String::new() } else { format!(" WHERE {}", filter.join(" AND ")) };
    let list = keys.join(", ");
    let named: Vec<String> = keys.iter().enumerate().map(|(i, k)| format!("{k} AS k{i}")).collect();
    let sum = rng.pick(&["SUM(small)", "SUM(mid + 1), COUNT(small)", "AVG(mid)", "COUNT(*)"]);
    let grouped = format!("SELECT {}, COUNT(*) AS c, {sum} FROM t{filter} GROUP BY {list}", named.join(", "));
    match rng.next(3) {
        0 => grouped,
        1 => format!("{grouped} ORDER BY c DESC LIMIT 7"),
        _ => format!("SELECT k0, COUNT(*) AS n, SUM(c) AS m FROM ({grouped}) x GROUP BY k0 ORDER BY n DESC, k0 LIMIT 9"),
    }
}

#[test]
fn prototypes_agree_with_the_reference() {
    let var = |n: &str, d: u64| std::env::var(n).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let mut rng = Rng(var("JSSDB_SEED", 1));
    let (mut ran, mut refused) = (BTreeMap::new(), BTreeMap::new());
    for case in 0..var("JSSDB_CASES", 60) {
        // Around the batch and the zone size, where the pieces of the kernels meet.
        let rows = [0, 1, 50, 2048, 2049, ZONE, ZONE + 1, ZONE * 2 + 3000][rng.next(8) as usize];
        let mut t = table(&mut rng, rows);
        t.encode_text("t");
        let text = Text::ALL[rng.next(3) as usize];
        let t = with_text(&t, text, 3).unwrap();
        let sort = [None, Some(0), Some(1), Some(2), Some(2), Some(4)][rng.next(6) as usize];
        let t = sort.map_or(t.clone(), |c| sorted(&t, c, 3).unwrap());
        let mut bench = Bench::new("t", t, sort, 1 + rng.next(4) as usize);
        bench.set_narrow(rng.next(2) == 0);
        for _ in 0..6 {
            let sql = query(&mut rng);
            let q = jssdb_sql::compile(&sql, bench.db()).unwrap();
            let plan = validate(q.plan, bench.db()).unwrap();
            let want = execute(&plan, bench.db(), Backend::Reference, Limits::default()).unwrap();
            for k in [Kernel::Packed, Kernel::Ordered] {
                match bench.group(k, &plan).unwrap() {
                    Ok(got) => {
                        *ran.entry(k.name()).or_insert(0) += 1;
                        assert!(got.same_as(&want), "case {case}, {rows} rows, sorted {sort:?}, {text:?}, {k:?}: {sql}");
                    }
                    Err(why) => *refused.entry((k.name(), why)).or_insert(0) += 1,
                }
            }
        }
    }
    println!("ran {ran:?}, refused {refused:?}");
    assert!(ran["packed"] > 100 && ran["ordered"] > 20, "{ran:?}");
}

#[test]
fn sorting_keeps_every_row() {
    let mut rng = Rng(3);
    let t = with_text(&table(&mut rng, 70_000), Text::Plain, 2).unwrap();
    for c in 0..5 {
        let s = sorted(&t, c, 4).unwrap();
        let rows = |t: &Table| (0..t.rows()).map(|r| t.columns().iter().map(|c| c.get(r)).collect()).collect::<Vec<Vec<Value>>>();
        let (new, mut old) = (rows(&s), rows(&t));
        // Stable, like the sort of the standard library.
        old.sort_by(|a, b| a[c].semantic_cmp(&b[c]));
        assert_eq!(new, old);
    }
}

#[test]
fn every_query_compiles_and_runs_on_each_kernel_that_takes_it() {
    let t = queries::control(20_000).unwrap();
    let c = t.schema().index_of("u").unwrap();
    let bench = Bench::new("control", sorted(&t, c, 2).unwrap(), Some(c), 2);
    let mut ran = [0; 4];
    for q in queries::positive().iter().chain(&queries::negative()) {
        let plan = validate(jssdb_sql::compile(&q.sql, bench.db()).unwrap().plan, bench.db()).unwrap();
        let want = execute(&plan, bench.db(), Backend::Reference, Limits::default()).unwrap();
        for k in Kernel::ALL {
            let Some((got, ..)) = bench.run(k, &plan).unwrap() else { continue };
            ran[k as usize] += 1;
            assert!(got.same_as(&want), "{} on {}", q.name, k.name());
        }
    }
    assert_eq!(ran[0], 12);
    assert!(ran[1] >= 5 && ran[2] == 1 && ran[3] == 1, "{ran:?}");
}
