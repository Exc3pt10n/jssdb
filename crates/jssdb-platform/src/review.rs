//! Comments on planned values, and the way of a version from its planners to somebody who approves
//! it. Both are lines in tables of their own that are only ever added to.

use crate::carry;
use crate::build::{append_own, store};
use crate::http::{list, text as json};
use crate::model::{Approval, Planning, Type};
use crate::planning::Mask;
use crate::runs::now;
use jssdb_persist::Store;
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Meaning, Value};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashSet};

pub const COMMENTS: &str = "plattform_kommentare";
pub const STEPS: &str = "plattform_freigaben";

/// In characters.
const LONGEST: usize = 1000;

fn text(s: &str) -> Value {
    Value::Utf8(s.into())
}

fn schema(own: [&str; 2]) -> Vec<Field> {
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    let names = ["planung", "version", own[0], own[1], "nutzer"];
    names.iter().map(|n| Type::TEXT.field(n, false)).chain([time.field("zeit", false)]).collect()
}

pub fn comments() -> Vec<Field> {
    schema(["merkmale", "kommentar"])
}

fn steps() -> Vec<Field> {
    schema(["schritt", "bemerkung"])
}

/// A line of either table without planning and version.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    /// The `Merkmale` of a value as a JSON list, or the name of a step.
    pub what: String,
    pub text: String,
    pub user: String,
    pub time: i64,
}

/// The rows of all comments.
pub fn all_comments(db: &Database) -> Vec<Vec<Value>> {
    let Some(t) = db.table(COMMENTS).filter(|t| t.schema().fields == comments()) else { return Vec::new() };
    (0..t.rows()).map(|r| t.columns().iter().map(|c| c.get(r)).collect()).collect()
}

/// Let the places of comments say which value belongs to which `Merkmal`, because those of the planning change. Before
/// it had those in `had`, and those in `filled` are new, with the values that entries got. Returns whether there was anything to do.
pub fn move_comments(name: &str, had: &[Field], filled: &BTreeMap<String, String>, rows: &mut [Vec<Value>]) -> bool {
    let mut any = false;
    for row in rows.iter_mut().filter(|r| r[0] == text(name)) {
        let Value::Utf8(place) = &row[2] else { continue };
        let mut by_name = match serde_json::from_str(place) {
            Ok(Json::Object(all)) => all,
            Ok(Json::Array(all)) if all.len() == had.len() => had.iter().map(|f| f.name.clone()).zip(all).collect(),
            _ => continue,
        };
        for (n, v) in filled {
            if by_name.get(n).is_none_or(Json::is_null) {
                by_name.insert(n.clone(), if v.is_empty() { Json::Null } else { v.clone().into() });
            }
        }
        row[2] = text(&Json::Object(by_name).to_string());
        any = true;
    }
    any
}

/// A place as `place` writes it.
fn in_order(what: String, m: &Mask) -> String {
    match serde_json::from_str(&what) {
        Ok(Json::Object(all)) => list(m.rows.iter().chain(&m.column).map(|f| all.get(&f.name).and_then(Json::as_str).map_or("null".into(), json))),
        _ => what,
    }
}

fn read(of: &str, schema: &[Field], name: &str, version: &str, db: &Database) -> Vec<Said> {
    let Some(t) = db.table(of).filter(|t| t.schema().fields == schema) else { return Vec::new() };
    let get = |t: &Table, c: usize, row: usize| if let Value::Utf8(v) = t.columns()[c].get(row) { v } else { String::new() };
    let rows = (0..t.rows()).filter(|r| get(t, 0, *r) == name && get(t, 1, *r) == version);
    let line = |r| Said { what: get(t, 2, r), text: get(t, 3, r), user: get(t, 4, r), time: if let Value::Int64(v) = t.columns()[5].get(r) { v } else { 0 } };
    rows.map(line).collect()
}

fn add(to: &str, schema: Vec<Field>, name: &str, version: &str, said: [&str; 3], db: &mut Store) -> Result<(), String> {
    let row = [name, version].into_iter().chain(said).map(text).chain([Value::Int64(now())]).collect();
    let line = append_own(to, schema, row, db.database())?;
    store(vec![line], db)
}

/// A text that somebody typed, if it is not empty.
fn typed(s: &str) -> Result<Option<&str>, String> {
    let s = s.trim();
    if s.chars().count() > LONGEST {
        return Err(format!("der Text ist länger als {LONGEST} Zeichen"));
    }
    Ok((!s.is_empty()).then_some(s))
}

/// The `Merkmale` of a value as they are kept and sent.
fn place<'a>(fields: impl Iterator<Item = &'a Field>, key: impl Iterator<Item = &'a Value>) -> String {
    list(fields.zip(key).map(|(f, v)| if *v == Value::Null { "null".into() } else { json(&f.show(v)) }))
}

/// The places of all values in a form, which are those that its reader may see.
fn places(m: &Mask) -> HashSet<String> {
    let fields = || m.rows.iter().chain(&m.column);
    m.lines.iter().flat_map(|(keys, _, _)| {
        m.across.iter().map(move |a| place(fields(), keys.iter().chain(m.column.as_ref().map(|_| a))))
    }).collect()
}

/// The comments on a version whose values are in the form, oldest first.
pub fn comments_in(name: &str, version: &str, m: &Mask, db: &Database) -> Vec<Said> {
    let mut all = read(COMMENTS, &comments(), name, version, db);
    if !all.is_empty() {
        let places = places(m);
        all.iter_mut().for_each(|c| c.what = in_order(std::mem::take(&mut c.what), m));
        all.retain(|c| places.contains(&c.what));
    }
    all
}

/// `key` has the `Merkmale` as the form sent them.
pub fn comment(name: &str, version: &str, key: &[Option<&str>], said: &str, m: &Mask, user: &str, to: &mut Store) -> Result<(), String> {
    let said = typed(said)?.ok_or("der Kommentar ist leer")?;
    carry::is_current(name, m.rows.iter().chain(&m.column).map(|f| f.name.as_str()), to.database())?;
    let at = list(key.iter().map(|k| k.map_or("null".into(), json)));
    // Says the same about values that do not exist and those that one may not see.
    if !places(m).contains(&at) {
        return Err("kommentieren lassen sich nur einzelne Werte, die in der Planung stehen".into());
    }
    add(COMMENTS, comments(), name, version, [&at, said, user], to)
}

/// What can happen to a version of a planning with `freigabe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Submit,
    Withdraw,
    Approve,
    Return,
}

impl Step {
    pub const ALL: [(&'static str, Step); 4] =
        [("eingereicht", Step::Submit), ("zurueckgezogen", Step::Withdraw), ("freigegeben", Step::Approve), ("zurueckgegeben", Step::Return)];

    pub fn parse(s: &str) -> Option<Step> {
        Step::ALL.iter().find(|(n, _)| *n == s).map(|(_, s)| *s)
    }

    fn name(self) -> &'static str {
        Step::ALL.iter().find(|(_, s)| *s == self).map_or("", |(n, _)| n)
    }
}

/// All steps of a version, the latest last. None if the planning has no `freigabe`.
pub fn history(name: &str, plan: &Planning, version: &str, db: &Database) -> Vec<Said> {
    if plan.approval.is_none() { Vec::new() } else { read(STEPS, &steps(), name, version, db) }
}

/// Whether nobody may change the version, because it waits for approval or has it.
pub fn is_closed(history: &[Said]) -> bool {
    history.last().is_some_and(|s| matches!(Step::parse(&s.what), Some(Step::Submit | Step::Approve)))
}

/// Who asks: their name, whether they may change all of the planning, and whether they may approve it.
#[derive(Clone, Copy, Debug)]
pub struct Reviewer<'a> {
    pub name: &'a str,
    pub all: bool,
    pub approves: bool,
}

/// Why this step cannot be taken now by this person, if so.
pub fn refusal(plan: &Planning, history: &[Said], step: Step, who: &Reviewer) -> Option<&'static str> {
    let Some(approval) = plan.approval else { return Some("diese Planung hat keine Freigabe") };
    let last = history.last();
    let now = last.and_then(|s| Step::parse(&s.what));
    let own = last.is_some_and(|s| s.user == who.name);
    match step {
        Step::Submit if is_closed(history) => Some("diese Version ist schon eingereicht"),
        Step::Submit if !who.all => Some("einreichen kann nur, wer alle Werte der Planung ändern darf"),
        Step::Submit => None,
        Step::Withdraw if now != Some(Step::Submit) => Some("diese Version ist nicht eingereicht"),
        Step::Withdraw if !own => Some("zurückziehen kann nur, wer eingereicht hat"),
        Step::Withdraw => None,
        Step::Approve | Step::Return if !who.approves => Some("du hast keine Rechte, diese Planung freizugeben"),
        Step::Approve if now != Some(Step::Submit) => Some("diese Version ist nicht eingereicht"),
        Step::Approve if approval == Approval::FourEyes && own => Some("freigeben muss jemand anderes als die Person, die eingereicht hat"),
        Step::Return if !is_closed(history) => Some("diese Version ist nicht eingereicht"),
        Step::Approve | Step::Return => None,
    }
}

pub fn take(name: &str, plan: &Planning, version: &str, step: Step, said: &str, who: &Reviewer, to: &mut Store) -> Result<(), String> {
    if let Some(why) = refusal(plan, &history(name, plan, version, to.database()), step, who) {
        return Err(why.into());
    }
    let said = typed(said)?;
    if step == Step::Return && said.is_none() {
        return Err("schreib dazu, was noch fehlt".into());
    }
    add(STEPS, steps(), name, version, [step.name(), said.unwrap_or(""), who.name], to)
}
