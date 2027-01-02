//! Changes that are so large that they make a new table file. Apart from the other tests, one of which watches how much
//! memory is asked for at once.

#[allow(dead_code)]
#[path = "store/data.rs"]
mod data;
#[allow(dead_code)]
#[path = "store/sim.rs"]
mod sim;

use data::content;
use jssdb_persist::Store;
use jssdb_storage::Table;
use jssdb_types::{DataType, Field, Value};
use sim::{Fault, Sim};

/// Rows that outnumber the others of their table and take much memory make a new file, packed, instead of going to the log.
/// Whatever happens meanwhile, all of them are there or none, and what was stored before stays.
#[test]
fn many_new_rows_go_to_a_file_at_once() {
    let fields = || vec![Field::new("a", DataType::Int64, false), Field::new("s", DataType::Utf8, true)];
    let rows = |from: i64, n: i64, len: usize| {
        let row = |i| vec![Value::Int64(i), if i % 5 == 0 { Value::Null } else { Value::Utf8(format!("{i} ").repeat(len)) }];
        Table::from_rows(fields(), &(from..from + n).map(row).collect::<Vec<_>>()).unwrap()
    };
    let (first, more) = (rows(0, 40, 1), rows(100, 90, 1 << 18));
    let disk = Sim::new(1);
    let mut s = disk.open().unwrap();
    s.create_table("t", first.clone()).unwrap();
    s.create_table("u", rows(1, 1, 1)).unwrap();
    s.append("u", &rows(2, 1, 1)).unwrap();
    s.append("t", &rows(50, 3, 1)).unwrap();
    let (before, log) = (content(s.database()), s.log_bytes());
    drop(s);

    // Fewer rows than there would be others go to the log, however long they are.
    let other = disk.fork();
    let mut s = other.open().unwrap();
    s.replace_rows("t", &[], &rows(100, 42, 1 << 19)).unwrap();
    assert!(s.log_bytes() > 64 << 20);
    drop(s);

    let all = |s: &mut Store| s.replace_rows("t", &[1..3, 41..42], &more);
    let done = disk.fork();
    let mut s = done.open().unwrap();
    let start = done.state().steps;
    all(&mut s).unwrap();
    let steps = done.state().steps - start;
    assert_eq!(s.log_bytes(), log, "the log keeps what it had");
    let after = content(s.database());
    assert_ne!(before, after);
    s.append("t", &rows(7, 2, 1)).unwrap();
    s.replace_rows("t", &[0..1, 4..6], &rows(9, 0, 1)).unwrap();
    let last = content(s.database());
    drop(s);
    assert_eq!(content(done.open_all().unwrap().database()), last);

    let mut seen = [0, 0];
    for at in (1..=steps).filter(|at| *at < 6 || *at + 14 > steps || at % 16 == 0) {
        for (power, fault) in [(true, Fault::Crash), (false, Fault::Crash), (false, Fault::Once)] {
            let disk = disk.fork();
            let mut s = disk.open().unwrap();
            disk.fail_in(at, fault);
            let result = all(&mut s);
            drop(s);
            if power { disk.lose_power() } else { disk.restart_process() }
            let got = content(disk.open_all().unwrap().database());
            assert!(got == before || got == after, "step {at}");
            assert!(result.is_err() || got == after, "a confirmed change is lost, step {at}");
            seen[usize::from(got == after)] += 1;
        }
    }
    assert!(seen[0] > 5 && seen[1] > 2, "{seen:?}");
}
