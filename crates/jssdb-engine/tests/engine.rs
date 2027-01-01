//! Whatever the engine chooses, the result must equal the reference's.
use jssdb_engine::{Engine, EngineOptions, calibration_run};
use jssdb_execution::{Backend, Limits, QueryResult, execute};
use jssdb_jqir::{ValidatedPlan, build::*, *};
use jssdb_optimizer::{BackendId, BackendKind, LearnerConfig, LoadReport, Loaded};
use jssdb_storage::{Column, Database, LoadError, Source, Table};
use jssdb_types::{Cancel, DataType, Error, Field, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

const KINDS: [BackendKind; 3] = [BackendKind::Vectorized, BackendKind::Jit, BackendKind::Gpu];

/// Explores eagerly, so that choices vary.
fn exploring_engine() -> Engine {
    let learner = LearnerConfig { explore_every: 1, min_samples: 1, explore_factor: 50.0,
        budget: std::time::Duration::from_secs(3600), ..Default::default() };
    let e = Engine::new(EngineOptions { threads: 4, learner, ..Default::default() });
    println!("GPU: {}", e.gpu_status());
    e
}

/// Shared by the tests that do not care which backends were chosen.
fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(exploring_engine)
}

fn table(rows: i64, offset: i64) -> Table {
    let fields = vec![
        Field::new("id", DataType::Int64, false), Field::new("k", DataType::Int64, true),
        Field::new("x", DataType::Float64, true), Field::new("s", DataType::Utf8, true),
        Field::new("big", DataType::Int64, false),
    ];
    let rows: Vec<Vec<Value>> = (offset..offset + rows).map(|i| {
        let h = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
        let or_null = |null: bool, v| if null { Value::Null } else { v };
        vec![
            Value::Int64(i),
            or_null(h % 11 == 0, Value::Int64((h % 7) as i64 - 3)),
            or_null(h % 13 == 0, Value::Float64([0.1, -0.0, f64::NAN, 1e300, -2.5, 7.0][h as usize % 6])),
            or_null(h % 5 == 0, Value::Utf8(["red", "green", "", "blue"][h as usize % 4].into())),
            Value::Int64(if i == 77 { i64::MAX } else { 1 }),
        ]
    }).collect();
    Table::from_rows(fields, &rows).unwrap()
}

fn db(rows: i64) -> Database {
    let mut db = Database::default();
    db.insert("t", table(rows, 0));
    db.insert("u", table(rows / 10, 5));
    db.encode_text();
    db.narrow_numbers();
    db
}

const SQL: &[&str] = &[
    "SELECT count(*), sum(id), min(x), max(k) FROM t",
    "SELECT k, count(*) n, sum(id) s FROM t WHERE id > 100 GROUP BY k ORDER BY n DESC, k LIMIT 3",
    "SELECT s, sum(x) * 2.0 v FROM t WHERE k <> 1 GROUP BY s HAVING count(*) > 10 ORDER BY s",
    "SELECT avg(x) FROM t WHERE s = 'red' OR k IS NULL",
    "SELECT sum(id * k + 1) FROM t WHERE x < 5.0",
    "SELECT max(id) + 1 FROM t WHERE id < 0",
    "SELECT sum(big) FROM t WHERE id <> 77",
    "SELECT sum(big) FROM t",
    "SELECT sum(id / (id - 500)) FROM t",
    "SELECT u.k, count(*) FROM t JOIN u ON t.id = u.id WHERE t.k = 2 GROUP BY u.k",
    "SELECT id, s FROM t WHERE k = 3 ORDER BY id LIMIT 5",
    "SELECT count(*) FROM (SELECT k, s FROM t GROUP BY k, s)",
];

fn plan(sql: &str, db: &Database) -> ValidatedPlan {
    validate(jssdb_sql::compile(sql, db).unwrap().plan, db).unwrap()
}

fn agree(a: &Result<QueryResult, Error>, b: &Result<QueryResult, Error>) -> bool {
    match (a, b) {
        (Ok(a), Ok(b)) => a.same_as(b),
        (Err(a), Err(b)) => a == b,
        _ => false,
    }
}

#[test]
fn every_backend_and_every_choice_match_the_reference() {
    // An engine of its own: what other tests had tried would not be tried again here.
    let (e, db) = (exploring_engine(), db(3000));
    let mut supported: BTreeMap<BackendKind, usize> = BTreeMap::new();
    for sql in SQL {
        let p = plan(sql, &db);
        let want = execute(&p, &db, Backend::Reference, Limits::default());
        let mut open = std::collections::BTreeSet::new();
        for kind in KINDS {
            match e.execute_on(kind, &p, &db) {
                Ok(None) => continue,
                got => assert!(agree(&got.map(|r| r.unwrap().0), &want), "{kind:?}: {sql}"),
            }
            *supported.entry(kind).or_default() += 1;
            open.insert(kind);
        }
        // An alternative is tried once the query has cost as much as compiling is
        // thought to, so the number of runs needed depends on the machine's speed.
        // Failing queries are never timed and stay with one backend.
        let runs = if want.is_ok() { 50_000 } else { 80 };
        for run in 0..runs {
            if run >= 80 && open.is_empty() {
                break;
            }
            let got = e.execute(&p, &db).map(|(r, trace)| {
                open.remove(&trace.backend.kind());
                r
            });
            assert!(agree(&got, &want), "{sql}");
        }
        assert!(want.is_err() || open.is_empty(), "never tried {open:?}: {sql}");
    }
    println!("supported: {supported:?}");
    assert_eq!(supported[&BackendKind::Vectorized], SQL.len());
    assert!(supported[&BackendKind::Jit] >= 8, "operators above the aggregate must not rule the JIT out");
}

#[test]
fn recursive_tables_are_computed_for_every_backend() {
    let (e, db) = (exploring_engine(), db(3000));
    let p = plan("WITH RECURSIVE r AS (SELECT id FROM t WHERE id < 5 UNION ALL SELECT r.id + 100 FROM r WHERE r.id < 2000) SELECT sum(id) AS s, count(*) AS n FROM r", &db);
    let want = execute(&p, &db, Backend::Reference, Limits::default());
    assert!(want.is_ok());
    for kind in KINDS {
        if let Some((got, _)) = e.execute_on(kind, &p, &db).unwrap() {
            assert!(agree(&Ok(got), &want), "{kind:?}");
        }
    }
    (0..50).for_each(|_| assert!(agree(&e.execute(&p, &db).map(|r| r.0), &want)));
    assert!(!e.predictions(&p, &db).is_empty());
    // Limits count for what the recursion collects, too.
    let few = Limits { max_bytes: 10_000 };
    assert!(matches!(execute(&p, &db, Backend::Reference, few), Err(Error::ResourceLimit(_))));
}

#[test]
fn appended_rows_are_seen_even_with_old_statistics() {
    let (e, mut db) = (engine(), db(2000));
    e.refresh(&db);
    for round in 1..4 {
        for sql in SQL {
            let p = plan(sql, &db);
            let want = execute(&p, &db, Backend::Reference, Limits::default());
            for _ in 0..4 {
                assert!(agree(&e.execute(&p, &db).map(|r| r.0), &want), "round {round}: {sql}");
            }
        }
        db.table_mut("t").unwrap().append(&table(500, 10_000 * round)).unwrap();
    }
}

/// Keeps a table outside of the database.
struct Elsewhere(Table);

impl Source for Elsewhere {
    fn read(&self, column: usize, _: usize) -> Result<Column, LoadError> {
        Ok(self.0.columns()[column].clone())
    }
    fn bytes(&self, column: usize) -> usize {
        self.0.columns()[column].heap_bytes()
    }
    fn piece(&self, column: usize, rows: std::ops::Range<usize>) -> Result<Column, LoadError> {
        self.0.columns()[column].slice(rows).map_err(|e| LoadError { damaged: false, message: e.to_string() })
    }
    fn dictionary(&self, column: usize) -> Result<Option<jssdb_storage::Dictionary>, LoadError> {
        Ok(self.0.columns()[column].dictionary().cloned())
    }
    fn zones(&self, column: usize) -> Result<Arc<jssdb_storage::Zones>, LoadError> {
        Ok(Arc::new(self.0.columns()[column].zones().clone()))
    }
}

#[test]
fn columns_are_loaded_only_when_a_plan_reads_them() {
    let (e, all) = (exploring_engine(), db(3000));
    let mut db = Database::default();
    for (name, t) in all.tables() {
        db.insert(name, t.moved_to(&(Arc::new(Elsewhere(t.clone())) as Arc<dyn Source>)));
    }
    db.release(0);
    e.refresh(&db);
    let loaded = |db: &Database| db.table("t").unwrap().columns().iter().map(|c| c.is_loaded()).collect::<Vec<_>>();
    assert_eq!(loaded(&db), [false; 5], "statistics alone are no reason");
    let p = plan("SELECT sum(id) FROM t WHERE k = 1", &db);
    e.execute(&p, &db).unwrap();
    assert_eq!(loaded(&db), [true, true, false, false, false]);
    for sql in SQL {
        let p = plan(sql, &db);
        let want = execute(&p, &all, Backend::Reference, Limits::default());
        for _ in 0..4 {
            db.release(0);
            assert!(agree(&e.execute(&p, &db).map(|r| r.0), &want), "{sql}");
        }
        for kind in KINDS {
            db.release(0);
            if let Some(got) = e.execute_on(kind, &p, &db).transpose() {
                assert!(agree(&got.map(|r| r.0), &want), "{kind:?}: {sql}");
            }
        }
    }
}

#[test]
fn estimates_are_close_for_columns_that_stay_in_their_file() {
    // More parts of a table than are read.
    let all = db(3_000_000);
    let mut db = Database::default();
    for (name, t) in all.tables() {
        db.insert(name, t.moved_to(&(Arc::new(Elsewhere(t.clone())) as Arc<dyn Source>)));
    }
    db.release(0);
    let mut s = jssdb_optimizer::Statistics::default();
    let rows = |s: &jssdb_optimizer::Statistics, sql: &str| jssdb_optimizer::estimate(&plan(sql, &all), s).rows;
    let conditions = ["k >= 3", "k = 1 AND id < 2000000", "k IS NULL OR k < 2"];
    for known in [false, true] {
        s.collect_for("t", db.table("t").unwrap(), if known { &[1, 0] } else { &[1] }, &Cancel::new()).unwrap();
        for c in &conditions[..if known { 3 } else { 1 }] {
            let sql = format!("SELECT count(*) AS n FROM t WHERE {c}");
            let Value::Int64(n) = execute(&plan(&sql, &all), &all, Backend::Vectorized(Default::default()), Limits::default()).unwrap().rows[0][0] else {
                panic!("a count")
            };
            let got = rows(&s, &format!("SELECT id FROM t WHERE {c}"));
            assert!((0.8..1.25).contains(&(got / n as f64)), "{c}: {got} instead of {n}");
        }
    }
    // Two queries that learn about different columns at once lose nothing.
    let mut both = jssdb_optimizer::Statistics::default();
    for c in [0, 1] {
        let mut one = jssdb_optimizer::Statistics::default();
        one.collect_for("t", db.table("t").unwrap(), &[c], &Cancel::new()).unwrap();
        both.learn(one);
    }
    let sql = format!("SELECT id FROM t WHERE {}", conditions[1]);
    assert_eq!(rows(&both, &sql), rows(&s, &sql));
    // What is unknown must not look like NULL.
    let got = rows(&s, "SELECT id FROM t WHERE x IS NOT NULL");
    assert!(got > 1e6, "{got}");
    assert!(db.table("t").unwrap().columns().iter().all(|c| !c.is_loaded()));
}

/// Calls a function before it reads a part of a column, which fails if that says so.
struct Watched<F>(Elsewhere, F);

impl<F: Fn() -> bool + Send + Sync> Source for Watched<F> {
    fn read(&self, column: usize, more: usize) -> Result<Column, LoadError> {
        self.0.read(column, more)
    }
    fn bytes(&self, column: usize) -> usize {
        self.0.bytes(column)
    }
    fn piece(&self, column: usize, rows: std::ops::Range<usize>) -> Result<Column, LoadError> {
        if (self.1)() { self.0.piece(column, rows) } else { Err(LoadError { damaged: true, message: "a bad disk".into() }) }
    }
    fn dictionary(&self, column: usize) -> Result<Option<jssdb_storage::Dictionary>, LoadError> {
        self.0.dictionary(column)
    }
    fn zones(&self, column: usize) -> Result<Arc<jssdb_storage::Zones>, LoadError> {
        self.0.zones(column)
    }
}

/// A database whose table `t` stays in its file, which calls `f` for each part.
fn watched(all: &Database, f: impl Fn() -> bool + Send + Sync + 'static) -> Database {
    let mut db = all.clone();
    let t = all.table("t").unwrap();
    db.insert("t", t.moved_to(&(Arc::new(Watched(Elsewhere(t.clone()), f)) as Arc<dyn Source>)));
    db.release(0);
    db.set_room(0);
    db
}

/// Pieces can be read, but not the zones, as if there was damage far behind.
struct WithoutZones(Elsewhere, Arc<std::sync::atomic::AtomicUsize>);

impl Source for WithoutZones {
    fn read(&self, column: usize, more: usize) -> Result<Column, LoadError> {
        self.0.read(column, more)
    }
    fn bytes(&self, column: usize) -> usize {
        self.0.bytes(column)
    }
    fn piece(&self, column: usize, rows: std::ops::Range<usize>) -> Result<Column, LoadError> {
        // Plain values, as from a file.
        self.0.0.columns()[column].piece(rows)
    }
    fn dictionary(&self, column: usize) -> Result<Option<jssdb_storage::Dictionary>, LoadError> {
        self.0.dictionary(column)
    }
    fn zones(&self, _column: usize) -> Result<Arc<jssdb_storage::Zones>, LoadError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err(LoadError { damaged: true, message: "a bad disk".into() })
    }
}

#[test]
fn zones_that_cannot_be_read_are_asked_for_once() {
    let all = db(300_000);
    let (mut db, asked) = (all.clone(), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
    let t = all.table("t").unwrap();
    db.insert("t", t.moved_to(&(Arc::new(WithoutZones(Elsewhere(t.clone()), asked.clone())) as Arc<dyn Source>)));
    db.release(0);
    db.set_room(0);
    let sql = "SELECT count(*) AS n FROM t WHERE id < 1000";
    for _ in 0..2 {
        assert_eq!(engine_without_gpu().execute(&plan(sql, &db), &db).unwrap().0.rows, [[Value::Int64(1000)]]);
    }
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
}

const JOINED: &str = "SELECT sum(t.id) AS s FROM t JOIN u ON t.id = u.id WHERE t.k = 1";

#[test]
fn reading_parts_of_a_table_does_not_keep_others_waiting() {
    use std::sync::mpsc::channel;
    use std::sync::{Condvar, Mutex};
    let all = db(300_000);
    let (started, has_started) = channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (theirs, started) = (gate.clone(), Mutex::new(started));
    let db = watched(&all, move || {
        let _ = started.lock().unwrap().send(());
        drop(theirs.1.wait_while(theirs.0.lock().unwrap(), |open| !*open).unwrap());
        true
    });
    let planner = jssdb_optimizer::Planner::new();
    std::thread::scope(|s| {
        let (planner, db) = (&planner, &db);
        let slow = s.spawn(move || planner.improve(&plan(JOINED, db), db, &Cancel::new()).map(drop));
        has_started.recv().unwrap();
        let (done, is_done) = channel();
        s.spawn(move || {
            let other = plan("SELECT sum(a.id) AS s FROM u AS a JOIN u AS b ON a.id = b.id", db);
            done.send(planner.improve(&other, db, &Cancel::new()).map(drop)).unwrap();
        });
        let other = is_done.recv_timeout(std::time::Duration::from_secs(60));
        // Also if the test fails.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        other.expect("the other query waits").unwrap();
        slow.join().unwrap().unwrap();
    });
}

#[test]
fn reading_parts_of_a_table_can_be_cancelled_and_is_not_repeated_if_it_fails() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let all = db(3_000_000);
    let (cancel, reads) = (Cancel::new(), Arc::new(AtomicUsize::new(0)));
    let (c, r) = (cancel.clone(), reads.clone());
    let db = watched(&all, move || {
        r.fetch_add(1, Ordering::Relaxed);
        c.cancel();
        false
    });
    let p = plan(JOINED, &db);
    let planner = jssdb_optimizer::Planner::new();
    assert_eq!(planner.improve(&p, &db, &cancel).err(), Some(Error::Cancelled));
    // Each thread notices it before the next part.
    let stopped = reads.swap(0, Ordering::Relaxed);
    assert!((1..=std::thread::available_parallelism().unwrap().get()).contains(&stopped), "{stopped} reads");
    for first in [true, false] {
        planner.improve(&p, &db, &Cancel::new()).unwrap();
        assert_eq!(reads.swap(0, Ordering::Relaxed) > 0, first);
    }
    let e = engine_without_gpu();
    e.refresh(&all);
    assert!(matches!(e.execute(&p, &db), Err(Error::Storage(_))), "the query itself reports it");
}

fn engine_without_gpu() -> Engine {
    Engine::new(EngineOptions { gpu: false, threads: 2, ..Default::default() })
}

#[test]
fn a_rewrite_never_causes_a_limit_error() {
    // The estimate is made to be wrong by replacing the table after `refresh`.
    let options = EngineOptions { gpu: false, threads: 1, limits: Limits { max_bytes: 3_000 }, ..Default::default() };
    let e = Engine::new(options);
    let mut small = db(20);
    small.insert("u", table(2000, 0));
    e.refresh(&small);
    let mut db = db(5000);
    db.insert("u", table(100, 0));
    let p = scan("t", &[0]).join(scan("u", &[0]).project(vec![("uid", col(0))]), &[(0, 0)])
        .aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
    let p = validate(p.into_plan(&db), &db).unwrap();
    let swapped = jssdb_optimizer::rewrite(&p, &db, &{
        let mut s = jssdb_optimizer::Statistics::default();
        small.tables().for_each(|(n, t)| _ = s.collect(n, t));
        s
    });
    let limited = |p| execute(p, &db, Backend::Vectorized(Default::default()), options.limits);
    assert!(matches!(limited(&swapped), Err(Error::ResourceLimit(_))), "the test needs a harmful rewrite");
    assert_eq!(e.execute(&p, &db).unwrap().0.rows, vec![vec![Value::Int64(100)]]);
}

#[test]
fn concurrent_queries_agree() {
    let (e, db) = (engine(), db(3000));
    std::thread::scope(|s| {
        for t in 0..6 {
            let db = &db;
            s.spawn(move || {
                for i in 0..SQL.len() * 4 {
                    let p = plan(SQL[(i + t) % SQL.len()], db);
                    let want = execute(&p, db, Backend::Reference, Limits::default());
                    assert!(agree(&e.execute(&p, db).map(|r| r.0), &want));
                }
            });
        }
    });
}

#[test]
fn calibration_runs_and_its_telemetry_can_be_reloaded() {
    let e = Engine::new(EngineOptions { threads: 2, gpu: false, ..Default::default() });
    let report = calibration_run(&e, 60_000).unwrap();
    // Timings of a debug build under load need not fit well, but all were taken.
    assert_eq!(report.fits.len(), 2, "{report:?}");
    let other = Engine::new(EngineOptions { gpu: false, ..Default::default() });
    let text = e.save_telemetry();
    // Another build, whose times say nothing about this one.
    let foreign = text.replacen("build ", "build 0", 1);
    assert_ne!(foreign, text);
    assert!(other.load_telemetry(foreign.as_bytes()).unwrap().is_none());
    assert_eq!(other.save_telemetry().lines().count(), 2);
    assert_eq!(other.load_telemetry(text.as_bytes()).unwrap().unwrap().fits.len(), 2);
    assert!(other.load_telemetry(b"nonsense").is_err());
}

#[test]
fn a_new_engine_goes_on_with_what_another_learned() {
    let options = EngineOptions { threads: 2, gpu: false, ..Default::default() };
    let db = db(3000);
    let p = plan("SELECT k, sum(x) FROM t GROUP BY k", &db);
    let first = Engine::new(options);
    first.refresh(&db);
    let (want, _) = first.execute(&p, &db).unwrap();
    (0..20).for_each(|_| _ = first.execute(&p, &db).unwrap());
    let text = first.save_learned();

    let second = Engine::new(options);
    second.refresh(&db);
    assert_eq!(second.load_learned(text.as_bytes()).unwrap(), Loaded::Used(LoadReport { accepted: 1, rejected: 0 }));
    assert_eq!(second.save_learned(), text);
    assert!(second.execute(&p, &db).unwrap().0.same_as(&want));
    // The query was recognized, so there is still one.
    assert_eq!(second.save_learned().lines().count(), text.lines().count());
    assert_ne!(second.save_learned(), text);

    // Another build, or other options that change times.
    let environment = text.lines().nth(1).unwrap();
    assert!(environment.starts_with("build ") && environment.contains("; cpu "), "{environment}");
    let foreign = text.replacen("build ", "build 0", 1);
    let third = Engine::new(options);
    assert!(matches!(third.load_learned(foreign.as_bytes()).unwrap(), Loaded::Foreign(_)));
    assert_eq!(third.save_learned().lines().count(), 2);
    let small = jssdb_execution::VectorOptions::default().with_batch(64);
    let other = Engine::new(EngineOptions { vectorized: small, ..options });
    assert!(matches!(other.load_learned(text.as_bytes()).unwrap(), Loaded::Foreign(_)));
    assert!(third.load_learned(first.save_telemetry().as_bytes()).is_err());
}

#[test]
fn queries_that_run_at_once_share_the_threads() {
    let e = Engine::new(EngineOptions { threads: 4, gpu: false, ..Default::default() });
    let db = db(300_000);
    e.refresh(&db);
    let p = plan("SELECT k, count(*), sum(x) FROM t GROUP BY k", &db);
    let want = execute(&p, &db, Backend::Reference, Limits::default()).unwrap();
    for (running, share) in [(0, 4), (1, 4), (2, 2), (3, 1), (9, 1)] {
        let (r, trace) = e.execute_beside(running, &p, &db, &Cancel::new()).unwrap();
        assert!(r.same_as(&want));
        let (BackendId::Vectorized { threads } | BackendId::Jit { threads }) = trace.backend else { panic!("no GPU") };
        assert_eq!(threads, share, "{running} running");
    }
}

/// Enough groups for the sort above the JIT's aggregate to run on several threads.
#[test]
fn many_groups_from_the_jit_are_sorted_like_the_reference() {
    let e = Engine::new(EngineOptions { threads: 4, gpu: false, ..Default::default() });
    let mut db = Database::default();
    let fields = vec![Field::new("g", DataType::Int64, false), Field::new("v", DataType::Int64, false)];
    let row = |i: i64| vec![Value::Int64(i * 7 % 50_000), Value::Int64(i * 31 % 101)];
    db.insert("t", Table::from_rows(fields, &(0..100_000).map(row).collect::<Vec<_>>()).unwrap());
    e.refresh(&db);
    for sql in [
        "SELECT g, sum(v) s FROM t GROUP BY g ORDER BY s DESC, g",
        "SELECT g, sum(v) s FROM t GROUP BY g HAVING sum(v) > 20 ORDER BY s, g DESC LIMIT 30000",
    ] {
        let p = plan(sql, &db);
        let want = execute(&p, &db, Backend::Reference, Limits::default()).unwrap();
        assert!(want.ordered && want.rows.len() > 20_000);
        let (got, _) = e.execute_on(BackendKind::Jit, &p, &db).unwrap().expect("the JIT runs this");
        assert!(got.same_as(&want), "{sql}");
    }
}
