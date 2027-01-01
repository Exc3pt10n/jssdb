//! Locks on a version of a planning: all of it, or single values of its last `Merkmal`, such as
//! the months that are closed. They are lines in a table, and the latest line counts.

use crate::allowed::Span;
use crate::build::{append_own, store};
use crate::model::{Planning, Type};
use crate::planning::{Key, base};
use crate::review;
use crate::runs::now;
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};
use std::collections::BTreeMap;

/// The table with a line for every lock that was set or taken away.
pub const LOCKS: &str = "plattform_sperren";

fn schema() -> Vec<Field> {
    let text = |n| Type::TEXT.field(n, false);
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    let flag = Type { ty: DataType::Bool, meaning: Meaning::Plain };
    vec![text("planung"), text("version"), text("merkmal"), Type::TEXT.field("wert", true), flag.field("gesperrt", false), text("nutzer"), time.field("zeit", false)]
}

/// What is locked in one version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Locks {
    /// By a lock, or because it waits for approval or has it.
    pub whole: bool,
    /// Values of the last `Merkmal`, as they are shown. `None` is the missing value.
    values: BTreeMap<Option<String>, bool>,
    /// The values of the last `Merkmal` that the model leaves open. `None` stands for all.
    open: Option<Span>,
}

fn shown(v: &Value) -> Option<String> {
    (*v != Value::Null).then(|| v.to_string())
}

/// The `Merkmal` whose values can be locked. With a single one it runs down, not across.
fn across(plan: &Planning) -> Option<&str> {
    plan.traits.last().filter(|_| plan.traits.len() > 1).map(|(t, _)| t.as_str())
}

/// How many values of a `Merkmal` are locked, in all versions of a planning.
pub fn values(name: &str, of: &str, db: &Database) -> usize {
    let Some(t) = db.table(LOCKS).filter(|t| t.schema().fields == schema()) else { return 0 };
    let mut last = BTreeMap::new();
    for row in 0..t.rows() {
        let get = |c: usize| t.columns()[c].get(row);
        if get(0) == Value::Utf8(name.into()) && get(2) == Value::Utf8(of.into()) {
            last.insert((get(1).to_string(), shown(&get(3))), get(4) == Value::Bool(true));
        }
    }
    last.values().filter(|l| **l).count()
}

impl Locks {
    pub fn read(name: &str, plan: &Planning, version: &str, db: &Database) -> Locks {
        // A draft is locked with its version.
        let version = base(version);
        let mut out = Locks { open: plan.open().cloned(), ..Locks::default() };
        out.read_own(name, plan, version, db);
        out.whole |= review::is_closed(&review::history(name, plan, version, db));
        out
    }

    fn read_own(&mut self, name: &str, plan: &Planning, version: &str, db: &Database) {
        let out = self;
        let Some(t) = db.table(LOCKS).filter(|t| t.schema().fields == schema()) else { return };
        let is = |c: usize, row: usize, s: &str| matches!(t.columns()[c].get(row), Value::Utf8(v) if v == s);
        for row in (0..t.rows()).filter(|r| is(0, *r, name) && is(1, *r, version)) {
            let locked = t.columns()[4].get(row) == Value::Bool(true);
            if is(2, row, "") {
                out.whole = locked;
            } else if across(plan).is_some_and(|a| is(2, row, a)) {
                out.values.insert(shown(&t.columns()[3].get(row)), locked);
            }
        }
    }

    /// Whether this value of the last `Merkmal` is locked by itself.
    pub fn value(&self, v: &Value) -> bool {
        !self.values.is_empty() && self.values.get(&shown(v)).is_some_and(|l| *l)
    }

    pub fn holds(&self, key: &[Value]) -> bool {
        self.whole || key.last().is_some_and(|v| self.value(v) || self.fixed(v))
    }

    /// Whether the model says that this value of the last `Merkmal` is not planned.
    pub fn fixed(&self, v: &Value) -> bool {
        self.open.as_ref().is_some_and(|s| !s.has(v))
    }

    /// Whether somebody has locked `key`, which the model leaves open.
    pub fn by_hand(&self, key: &[Value]) -> bool {
        self.holds(key) && !key.last().is_some_and(|v| self.fixed(v))
    }

    /// Says why nothing can be entered at `key`.
    pub fn reason(&self, key: Option<&Key>) -> &'static str {
        match key.and_then(|k| k.0.last()) {
            Some(v) if self.fixed(v) => "das liegt außerhalb dessen, was diese Planung zu planen erlaubt",
            _ => "hier ist die Planung gesperrt",
        }
    }

    pub fn any(&self) -> bool {
        self.whole || self.values.values().any(|l| *l)
    }
}

/// Lock or unlock a whole version, or one value of the last `Merkmal`.
pub fn lock(name: &str, plan: &Planning, version: &str, value: Option<&Value>, locked: bool, user: &str, to: &mut Store) -> Result<(), String> {
    let text = |s: &str| Value::Utf8(s.into());
    let (of, value) = match value {
        None => ("", Value::Null),
        Some(v) => {
            let of = across(plan).ok_or("mit nur einem Merkmal lässt sich nur die ganze Version sperren")?;
            (of, shown(v).map_or(Value::Null, Value::Utf8))
        }
    };
    let row = vec![text(name), text(version), text(of), value, Value::Bool(locked), text(user), Value::Int64(now())];
    let line = append_own(LOCKS, schema(), row, to.database())?;
    store(vec![line], to)
}
