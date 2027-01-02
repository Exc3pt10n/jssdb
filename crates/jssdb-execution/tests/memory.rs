//! Compares the memory that queries really take with their limit. This is a file of its
//! own with a single test, because the allocator counts for the whole process.

use jssdb_execution::{Backend, Limits, VectorOptions, execute, share};
use jssdb_jqir::{AggFunc, JoinKind, Node, Plan, Recursion, SortKey, WindowFunc, Windowed, build::*, validate};
use jssdb_storage::{Database, Table};
use jssdb_types::{Cancel, DataType, Error, Field, Value};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grown(bytes: usize) {
    PEAK.fetch_max(NOW.fetch_add(bytes, Relaxed) + bytes, Relaxed);
}

// SAFETY: every call is passed on to the system's allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grown(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        grown(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        // Old and new exist at the same time while one is copied to the other.
        grown(size);
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.realloc(p, l, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const ROWS: i64 = 400_000;
const MIB: usize = 1 << 20;

#[test]
fn queries_stay_near_their_limit() {
    let field = |n: &str, t| Field::new(n, t, false);
    let fields = vec![
        field("k", DataType::Int64), field("wide", DataType::Int64), field("x", DataType::Float64),
        field("s", DataType::Utf8),
    ];
    let row = |i: i64| {
        let h = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 20;
        vec![Value::Int64(i), Value::Int64(h as i64), Value::Float64(h as f64), Value::Utf8(format!("text number {h}"))]
    };
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &(0..ROWS).map(row).collect::<Vec<_>>()).unwrap());
    let all = || scan("t", &[0, 1, 2, 3]);
    let some = || all().filter(cmp(jssdb_jqir::CmpOp::Ge, col(0), int(1000)));
    let count = || vec![agg("n", AggFunc::Count, None)];
    let renamed = || some().project(vec![("a", col(0)), ("b", col(1)), ("c", col(2)), ("d", col(3))]);
    let joined = |on| all().join(renamed(), &[on]).filter(cmp(jssdb_jqir::CmpOp::Lt, col(3), col(7))).aggregate(vec![], count());
    let part = some().aggregate(vec![("g", col(3))], vec![agg("s", AggFunc::Sum, Some(col(2)))]);
    let twice = part.clone().join_as(JoinKind::Semi, part.clone(), &[(0, 0)], None).aggregate(vec![], count());
    let shapes = [
        ("shared", twice),
        ("recursion", scan("r", &[0]).aggregate(vec![], count())),
        ("rows", some()),
        ("sort", some().sort(vec![SortKey { column: 1, descending: false, nulls_first: false }])),
        ("sort, then count", some().sort(vec![SortKey { column: 3, descending: false, nulls_first: false }]).limit(300_000).aggregate(vec![], count())),
        ("top", some().sort(vec![SortKey { column: 3, descending: false, nulls_first: false }]).limit(9_000)),
        ("window", some().window(&[1], vec![SortKey { column: 0, descending: false, nulls_first: false }], vec![
            Windowed { name: "wn".into(), func: WindowFunc::RowNumber, arg: None },
            Windowed { name: "wm".into(), func: WindowFunc::Aggregate(AggFunc::Max), arg: Some(3) },
            Windowed { name: "ws".into(), func: WindowFunc::Running(AggFunc::Sum), arg: Some(2) },
        ])),
        ("collected texts", some().window(&[1], vec![SortKey { column: 0, descending: false, nulls_first: false }], vec![Windowed { name: "w".into(), func: WindowFunc::Collect, arg: Some(3) }])),
        ("groups", some().aggregate(vec![("g", col(1))], vec![agg("s", AggFunc::Sum, Some(col(2)))])),
        ("dense groups", all().aggregate(vec![("g", col(0))], vec![agg("s", AggFunc::Sum, Some(col(2)))])),
        ("text groups", some().aggregate(vec![("g", col(3))], vec![agg("m", AggFunc::Max, Some(col(3)))])),
        ("dense join", joined((0, 0))),
        ("hash join", joined((1, 1))),
        ("text join", joined((3, 3))),
    ];
    let mut worst: f64 = 0.0;
    for (name, node) in shapes {
        let plan = if name == "recursion" {
            let step = scan("r", &[0, 1, 2, 3]).filter(cmp(jssdb_jqir::CmpOp::Lt, col(0), int(0)));
            let recursions = vec![Recursion { name: "r".into(), distinct: true, first: some(), step }];
            Plan { recursions, root: node, ..all().into_plan(&db) }
        } else {
            node.into_plan(&db)
        };
        let plan = validate(plan, &db).unwrap();
        let parts: Vec<Node> = (name == "shared").then(|| part.clone()).into_iter().collect();
        for threads in [1, 8] {
            let mut finished = 0;
            for limit in [1, 4, 16, 32, 64, 128, 256, 1024].map(|m| m * MIB) {
                let before = NOW.load(Relaxed);
                PEAK.store(before, Relaxed);
                let (backend, limits) = (Backend::Vectorized(VectorOptions::default().with_threads(threads)), Limits { max_bytes: limit });
                let r = match share(&plan, &parts, &db, backend, limits, &Cancel::new()).unwrap() {
                    Some(p) => {
                        assert!(p.limits.max_bytes < limit - 10 * MIB, "what is kept counts");
                        execute(&p.plan, &p.db, backend, p.limits)
                    }
                    None => execute(&plan, &db, backend, limits),
                };
                let peak = PEAK.load(Relaxed) - before;
                let ok = match r {
                    Ok(_) => true,
                    Err(Error::ResourceLimit(_)) => false,
                    Err(e) => panic!("{name}: {e}"),
                };
                assert!(ok || finished == 0, "{name}: more memory did not help");
                finished += usize::from(ok);
                println!("{name}, {threads} threads: limit {:>4}, peak {:>6.1} MiB, {ok}", limit / MIB, peak as f64 / MIB as f64);
                // Batches and the like take some memory per thread, whatever the limit.
                let extra = MIB + threads * MIB;
                worst = worst.max(peak.saturating_sub(extra) as f64 / limit as f64);
            }
            assert!(finished > 0, "{name} does not fit into 1 GiB");
        }
    }
    println!("worst: {worst:.2} times the limit");
    assert!(worst < 2.0);
}
