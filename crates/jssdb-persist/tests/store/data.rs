//! Random tables and histories, and an exact textual form of a database.

use jssdb_persist::{Change, Checkpoint, Result, Store};
use jssdb_jqir::Catalog;
use jssdb_storage::{Column, ColumnData, Database, Object, Table};
use jssdb_types::{Check, DataType, Field, Foreign, Key, Meaning, Rules, Value, View};
use std::fmt::Write;
use std::ops::Range;

#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())]
    }
}

pub const TYPES: [DataType; 4] = [DataType::Bool, DataType::Int64, DataType::Float64, DataType::Utf8];

pub fn value(r: &mut Rng, f: &Field) -> Value {
    if f.nullable && r.below(4) == 0 {
        return Value::Null;
    }
    match f.ty {
        DataType::Bool => Value::Bool(r.below(2) == 0),
        DataType::Int64 => Value::Int64(r.pick(&[i64::MIN, i64::MAX, 0, -1, 77])),
        DataType::Float64 => Value::Float64(r.pick(&[
            f64::NAN, -f64::NAN, f64::from_bits(0x7ff8_dead_beef_0001), f64::from_bits(0xfff0_0000_0000_0001),
            -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY, 5e-324, 0.1,
        ])),
        DataType::Utf8 => Value::Utf8(r.pick(&["", "a", "b", "é", "日本", "\u{0}", "JFRM"]).into()),
    }
}

pub fn rows(r: &mut Rng, fields: &[Field], n: usize) -> Vec<Vec<Value>> {
    (0..n).map(|_| fields.iter().map(|f| value(r, f)).collect()).collect()
}

/// The table with every text column dictionary-encoded, worthwhile or not.
pub fn encoded(t: &Table) -> Table {
    let c = t.columns().iter().map(|c| c.dictionary_encode(usize::MAX).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
    Table::new(t.schema().clone(), c.collect()).unwrap()
}

pub fn table(r: &mut Rng, max_rows: usize) -> Table {
    let field = |i| {
        let f = Field::new(format!("c{i}"), r.pick(&TYPES), r.below(3) > 0);
        if f.ty == DataType::Utf8 && i == 1 && r.below(8) == 0 {
            // The store does not read the texts.
            return f.meaning(Meaning::Long(38));
        }
        if f.ty != DataType::Int64 {
            return f;
        }
        f.meaning(if i == 0 && r.below(8) == 0 { Meaning::Instant } else { [Meaning::Plain, Meaning::Date, Meaning::Timestamp, Meaning::Decimal(2)][i % 4] })
    };
    let fields: Vec<_> = (0..4usize).map(field).collect();
    let n = r.below(max_rows + 1);
    let rows = rows(r, &fields, n);
    let t = Table::from_rows(fields, &rows).unwrap();
    if r.below(2) == 0 { encoded(&t) } else { t }
}

/// Every type, both representations of text, all-NULL and empty tables.
pub fn special_tables() -> Vec<(&'static str, Table)> {
    let mut r = Rng(1);
    let nullable: Vec<_> = TYPES.iter().map(|t| Field::new(t.name(), *t, true)).collect();
    let strict: Vec<_> = TYPES.iter().map(|t| Field::new(t.name(), *t, false)).collect();
    let nulls = vec![vec![Value::Null; 4]; 65];
    let make = |f: &Vec<Field>, rows: &[Vec<Value>]| Table::from_rows(f.clone(), rows).unwrap();
    let mixed = make(&nullable, &rows(&mut r, &nullable, 130));
    let full = make(&strict, &rows(&mut r, &strict, 64));
    vec![
        ("mixed", mixed.clone()),
        ("mixed encoded", encoded(&mixed)),
        ("full", full.clone()),
        ("full encoded", encoded(&full)),
        ("nulls", make(&nullable, &nulls)),
        ("nulls encoded", encoded(&make(&nullable, &nulls))),
        ("empty", make(&strict, &[])),
        ("empty encoded", encoded(&make(&strict, &[]))),
        ("", make(&vec![Field::new("", DataType::Utf8, false)], &[vec![Value::Utf8("x".into())]])),
    ]
}

/// Everything about a database, down to float bits and representations.
pub fn dump(db: &Database) -> String {
    write_down(db, true)
}

/// Like `dump`, but without saying which text is encoded. Reading the log, all removed rows
/// go at the end, so a text column may turn plain at another time than it did before.
pub fn content(db: &Database) -> String {
    write_down(db, false)
}

fn write_down(db: &Database, representation: bool) -> String {
    let mut s = String::new();
    db.views().for_each(|(name, v)| writeln!(s, "{name:?} {v:?}").unwrap());
    for (name, t) in db.tables() {
        writeln!(s, "{name:?} {:?} {:?} {}", t.schema(), t.rules(), t.rows()).unwrap();
        for c in t.columns() {
            let encoded = representation && matches!(c.data(), ColumnData::Dictionary { .. });
            writeln!(s, "{encoded} {:?} {:?} {:?}", c.stats(), c.zones(), c.validity()).unwrap();
            for r in 0..c.len() {
                match c.get(r) {
                    Value::Float64(x) => write!(s, "{:x},", x.to_bits()).unwrap(),
                    v => write!(s, "{v:?},").unwrap(),
                }
            }
        }
    }
    s
}

/// Panics if statistics or zones do not follow from the values.
pub fn check_derived(db: &Database) {
    for c in db.tables().flat_map(|(_, t)| t.columns()) {
        let fresh = Column::from_values(c.data_type(), (0..c.len()).map(|r| c.get(r))).unwrap();
        let derived = |c: &Column| format!("{:?} {:?} {:?}", c.stats(), c.zones(), c.validity());
        assert_eq!(derived(c), derived(&fresh));
    }
}

#[derive(Clone, Debug)]
pub enum Op {
    Create(&'static str, Table),
    Replace(&'static str, Table),
    Drop(&'static str),
    Append(&'static str, Table),
    ReplaceRows(&'static str, Vec<Range<usize>>, Table),
    /// Several tables at once.
    Switch(Vec<(&'static str, Option<Object>)>),
    /// Changes of several tables at once.
    Commit(Vec<(&'static str, Vec<Range<usize>>, Table)>),
    /// Changes of some tables together with switching others.
    Both(Vec<(&'static str, Vec<Range<usize>>, Table)>, Vec<(&'static str, Option<Object>)>),
    Checkpoint,
    /// The steps of a checkpoint, with other operations in between.
    Begin,
    Write,
    Finish,
}

/// Put a checkpoint into a history whose steps have other operations in between, and then the next.
pub fn beside(r: &mut Rng, ops: Vec<Op>) -> Vec<Op> {
    let mut steps = [Op::Begin, Op::Write, Op::Finish].into_iter().cycle().peekable();
    let mut out = Vec::new();
    for o in ops {
        // Without a log there is nothing to do, so the first one comes later.
        if out.len() > 3 && r.below(3) > 0 {
            out.extend(steps.next());
        }
        out.push(o);
    }
    while !matches!(steps.peek(), Some(Op::Begin)) {
        out.extend(steps.next());
    }
    out
}

/// Rows to remove: valid ranges, and at least one if there are rows.
pub fn some_rows(r: &mut Rng, rows: usize) -> Vec<Range<usize>> {
    let (mut out, mut at) = (Vec::new(), 0);
    let step = r.pick(&[1, 2, 10]);
    while at < rows {
        let from = at + r.below(step);
        at = from + 1 + r.below(step);
        if at <= rows {
            out.push(from..at);
        }
    }
    if out.is_empty() && rows > 0 {
        out.push(0..1);
    }
    out
}

/// Some rows to take out of a table and some to add.
fn change(r: &mut Rng, name: &'static str, t: &Table, max_rows: usize) -> (&'static str, Vec<Range<usize>>, Table) {
    let gone = if r.below(3) == 0 { vec![] } else { some_rows(r, t.rows()) };
    let fields = t.schema().fields.clone();
    let new = r.below(max_rows + 1);
    (name, gone, Table::from_rows(fields.clone(), &rows(r, &fields, new)).unwrap())
}

/// The store only looks at the columns.
fn rules(r: &mut Rng, t: &Table) -> Rules {
    let fields = &t.schema().fields;
    let names = |r: &mut Rng| (0..1 + r.below(2)).map(|_| fields[r.below(fields.len())].name.clone()).collect::<Vec<_>>();
    let mut rules = Rules::default();
    if r.below(2) == 0 {
        let f = &fields[r.below(fields.len())];
        let v = match f.ty {
            DataType::Bool => Value::Bool(true),
            DataType::Int64 => Value::Int64(-5),
            DataType::Float64 => Value::Float64(0.5),
            DataType::Utf8 => Value::Utf8("ü".into()),
        };
        rules.defaults.push((f.name.clone(), v));
    }
    if r.below(3) == 0 {
        rules.checks.push(Check { name: "check".into(), sql: format!("x > {}", r.below(9)) });
    }
    if r.below(2) == 0 {
        rules.keys.push(Key { name: "key".into(), columns: names(r), primary: r.below(2) == 0 });
    }
    if r.below(3) == 0 {
        let columns = names(r);
        rules.foreign.push(Foreign { name: "foreign".into(), to: columns.clone(), columns, table: "b".into() });
    }
    rules
}

/// The store does not look at the text.
fn view(r: &mut Rng) -> Object {
    let columns = (0..r.below(3)).map(|i| format!("column {i}")).collect();
    Object::View(View { sql: format!("SELECT {} FROM ä", r.below(1000)), columns })
}

/// A valid next operation for a database in state `db`.
pub fn op(r: &mut Rng, db: &Database, max_rows: usize) -> Op {
    let name = r.pick(&["a", "b", "c"]);
    match (db.table(name), r.below(10)) {
        (_, 0) => Op::Checkpoint,
        (_, 5) => {
            let (mut changes, mut switches) = (Vec::new(), Vec::new());
            for name in ["a", "b", "c", "d", "v"] {
                // It may have been the new name of another one.
                if switches.iter().any(|(n, _)| *n == name) {
                    continue;
                }
                match (db.table(name), r.below(7)) {
                    // The same rows with other rules, or under another name, which need no new file.
                    (Some(t), 6) => {
                        let t = t.clone().with_rules(rules(r, t));
                        if name == "a" && r.below(2) == 0 {
                            switches.extend([("a", None), ("d", Some(t.into()))]);
                        } else {
                            switches.push((name, Some(t.into())));
                        }
                    }
                    (_, 4) => switches.push((name, Some(view(r)))),
                    (_, 0) => {}
                    (Some(t), 1 | 2) => changes.push(change(r, name, t, max_rows)),
                    (None, 3) if db.view(name).is_some() => switches.push((name, None)),
                    (Some(_), 3) => switches.push((name, None)),
                    _ => switches.push((name, Some(table(r, max_rows).into()))),
                }
            }
            if changes.is_empty() { Op::Switch(switches) } else { Op::Both(changes, switches) }
        }
        (Some(_), 3 | 4) => {
            let tables = ["c", "a", "b"].into_iter().filter_map(|n| Some((n, db.table(n)?)));
            Op::Commit(tables.map(|(n, t)| change(r, n, t, max_rows)).collect())
        }
        (None, _) if db.view(name).is_some() => Op::Replace(name, table(r, max_rows)),
        (None, _) => Op::Create(name, table(r, max_rows)),
        (Some(_), 1) => Op::Drop(name),
        (Some(_), 2) => Op::Replace(name, table(r, max_rows)),
        (Some(t), _) => {
            let fields = t.schema().fields.clone();
            let n = r.below(max_rows + 1);
            let n = if r.below(4) == 0 { 0 } else { n };
            let batch = Table::from_rows(fields.clone(), &rows(r, &fields, n)).unwrap();
            let batch = if r.below(3) == 0 { encoded(&batch) } else { batch };
            match r.below(2) {
                0 => Op::Append(name, batch),
                _ => Op::ReplaceRows(name, some_rows(r, t.rows()), batch),
            }
        }
    }
}

impl Op {
    pub fn run(&self, s: &mut Store) -> Result<()> {
        self.run_beside(s, &mut None)
    }
    /// `open` is the checkpoint that is under way. After an error it is gone, and without one its other steps do nothing.
    pub fn run_beside(&self, s: &mut Store, open: &mut Option<Checkpoint>) -> Result<()> {
        let change = |(n, removed, added): (&str, _, _)| Change { table: n.into(), removed, added };
        let switch = |(n, t): (&str, _)| (n.into(), t);
        match self.clone() {
            Op::Create(n, t) => s.create_table(n, t),
            Op::Replace(n, t) => s.replace_table(n, t),
            Op::Drop(n) => s.drop_table(n),
            Op::Append(n, t) => s.append(n, &t),
            Op::ReplaceRows(n, gone, t) => s.replace_rows(n, &gone, &t),
            Op::Switch(c) => s.commit_with(&[], c.into_iter().map(switch).collect()),
            Op::Commit(changes) => s.commit(&changes.into_iter().map(change).collect::<Vec<_>>()),
            Op::Both(changes, switches) => {
                let changes: Vec<_> = changes.into_iter().map(change).collect();
                s.commit_with(&changes, switches.into_iter().map(switch).collect())
            }
            Op::Checkpoint => {
                *open = None;
                s.checkpoint()
            }
            Op::Begin => {
                *open = None;
                *open = s.begin_checkpoint()?;
                Ok(())
            }
            Op::Write => {
                let done = open.as_mut().map_or(Ok(()), Checkpoint::write);
                if done.is_err() {
                    *open = None;
                }
                done
            }
            Op::Finish => open.take().map_or(Ok(()), |c| s.finish_checkpoint(c)),
        }
    }
    pub fn model(&self, db: &mut Database) {
        match self.clone() {
            Op::Create(n, t) | Op::Replace(n, t) => db.insert(n, t),
            Op::Drop(n) => drop(db.remove(n)),
            Op::Append(n, t) => db.table_mut(n).unwrap().append(&t).unwrap(),
            Op::Commit(changes) => {
                changes.into_iter().for_each(|(n, gone, t)| Op::ReplaceRows(n, gone, t).model(db));
            }
            Op::Both(changes, switches) => {
                Op::Commit(changes).model(db);
                Op::Switch(switches).model(db);
            }
            Op::ReplaceRows(n, gone, t) => {
                let table = db.table_mut(n).unwrap();
                table.remove(&gone).unwrap();
                table.append(&t).unwrap();
            }
            Op::Switch(changes) => changes.into_iter().for_each(|(n, o)| db.put(n, o)),
            Op::Checkpoint | Op::Begin | Op::Write | Op::Finish => {}
        }
    }
}

/// Values that do not compress, but are the same each time.
pub fn noise(i: i64) -> i64 {
    let x = (i as u64 ^ 0x5851_f42d_4c95_7f2d).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((x ^ x >> 29).wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ x >> 32) as i64
}
