#![allow(dead_code)]
use jssdb_execution::{Backend, Limits, QueryResult, execute};
use jssdb_gpu::{GpuEngine, GpuOptions, GpuOutcome};
use jssdb_jqir::{Node, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Error, Field, Schema, Value};

/// Chunks as small as they get, so that a few rows already cross chunk borders.
pub const SMALL: GpuOptions = GpuOptions { memory_budget: 256 << 20, chunk_rows: 65_536 };

pub fn engine(o: GpuOptions) -> Option<GpuEngine> {
    match GpuEngine::with_options(o) {
        Ok(e) => Some(e),
        // Whoever asks for a stand-in wants these tests to run.
        Err(e) if std::env::var_os("JSSDB_SOFTWARE_GPU").is_some() => panic!("no GPU, not even a software renderer: {e}"),
        Err(e) => {
            println!("SKIPPED: GPU {e}");
            None
        }
    }
}

/// Text columns are dictionary-encoded and numbers narrow, whatever their size.
pub fn table(fields: Vec<Field>, columns: Vec<Vec<Value>>) -> Table {
    let columns = fields.iter().zip(columns).map(|(f, v)| {
        let c = Column::from_values(f.ty, v).unwrap();
        if f.ty == DataType::Utf8 { c.dictionary_encode(1 << 20).unwrap() } else { c.narrow().unwrap_or(c) }
    });
    let columns = columns.collect();
    Table::new(Schema::new(fields), columns).unwrap()
}

/// A database with one table `t` whose nullable columns are named a, b, ...
pub fn db(columns: Vec<(DataType, Vec<Value>)>) -> Database {
    let name = |i: usize| char::from(b'a' + i as u8).to_string();
    let (types, values): (Vec<_>, Vec<_>) = columns.into_iter().unzip();
    let fields = types.into_iter().enumerate().map(|(i, t)| Field::new(name(i), t, true)).collect();
    let mut db = Database::default();
    db.insert("t", table(fields, values));
    db
}

pub fn plan(n: Node, db: &Database) -> ValidatedPlan {
    validate(n.into_plan(db), db).unwrap()
}

pub fn reference(p: &ValidatedPlan, db: &Database) -> Result<QueryResult, Error> {
    execute(p, db, Backend::Reference, Limits::default())
}

/// Run on both; the outcome must be the same. Returns why it is unsupported.
pub fn check(e: &GpuEngine, p: &ValidatedPlan, db: &Database) -> Result<(), String> {
    let got = match e.execute(p, db) {
        Ok(GpuOutcome::Unsupported(why)) => return Err(why),
        Ok(GpuOutcome::DeviceFailure(why)) => panic!("device failure: {why}"),
        Ok(GpuOutcome::Done { result, timings: t }) => {
            let parts = [t.lower, t.queue, t.compile, t.prepare, t.transfer, t.dispatch, t.readback];
            assert!(parts.iter().sum::<std::time::Duration>() <= t.total, "{t:?}");
            assert!(t.kernel.is_none_or(|k| k <= t.total), "{t:?}");
            Ok(result)
        }
        Err(e) => Err(e),
    };
    match (got, reference(p, db)) {
        (Ok(a), Ok(b)) => assert!(a.same_as(&b), "{:?}\n gpu {:?}\n ref {:?}", p.plan(), a.rows, b.rows),
        (a, b) => assert_eq!(a.err(), b.err(), "{:?}", p.plan()),
    }
    Ok(())
}
