//! Finds everything about a person, hands it out, and deletes it.
//!
//! Who it is stays known after the deletion only as checksums with a secret, in `zugang`. They keep the person from coming back
//! with a later delivery or out of an older backup. Whoever can read both files can try out guesses.
//!
//! All tables go through the same sieve, `Gone::sift`, whether somebody is deleted now, comes with a delivery or with a backup.

use crate::build::{CHECKSUM, Change, DELIVERY, ERRORS, Gather, Load, STATE, append_own, changed_raw, compute, fits, load_own, replaced, store, stream::POSITIONS, testdata::TESTS};
use crate::disk::Reason;
use crate::locks::LOCKS;
use crate::model::{Journal, Kind, Project, Type};
use crate::review::{COMMENTS, STEPS};
use crate::runs::{RUNS, now, show_time};
use crate::saved::{self, VIEWS};
use crate::steps::Progress;
use crate::testdata::Same;
use crate::users::{Users, guarded, random_text, write_private};
use aws_lc_rs::hmac;
use jssdb_persist::Store;
use jssdb_storage::{Database, Room, Table as Stored};
use jssdb_types::{DataType, Field, Meaning, Value};
use serde_json::{Value as Json, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

mod files;

/// In `zugang`: who was deleted, as checksums.
pub const LIST: &str = "geloescht.json";
/// The secret that they are made with.
pub const SECRET: &str = "geloescht.schluessel";
/// In `zugang`: files that take the place of others once the database has changed.
pub const PLAN: &str = "loeschung";
/// Backups with somebody in them are gone so long after the deletion, in microseconds.
pub const IN_BACKUPS: i64 = 14 * 24 * 60 * 60 * 1_000_000;
/// The reason of a deletion in the list of runs. Not a whole run, see `runs::is_whole`.
const REASON: &str = "Löschung, nur Daten einer Person";
/// In place of a `Merkmal`: the name of a user of the platform.
const USER: &str = "nutzer";
/// So many rows of a table are handed out at most. More do not fit on a sheet.
const MOST: usize = 1_000_000;
const PIECE: usize = 1 << 16;

/// Who is meant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    /// A `Merkmal`, a `tabelle.spalte` or `nutzer`, each with a value.
    pub keys: Vec<(String, String)>,
    /// Names, addresses and whatever else can stand in a text.
    pub words: Vec<String>,
    /// Keep the rows, without saying whose they are, so that no sum changes.
    pub sums: bool,
    /// Columns of `Rohdaten` to empty then, as `tabelle.spalte`.
    pub empty: Vec<String>,
}

impl Asked {
    /// From what somebody typed: `kunde=4711 "Erika Muster"`.
    pub fn parse(p: &Project, typed: &[&str]) -> Result<Asked, String> {
        let mut out = Asked::default();
        for t in typed {
            match t.split_once('=') {
                Some((of, v)) => {
                    let (of, v) = (of.trim(), v.trim());
                    let known = match of.split_once('.') {
                        Some((t, c)) => p.tables.get(t).is_some_and(|t| t.fields.iter().any(|f| f.name == c) || t.key.iter().chain(&t.attributes).any(|k| k.0 == c)),
                        None => of == USER || p.traits.contains_key(of),
                    };
                    if !known {
                        let hint = crate::model::hint(of, p.traits.keys().map(String::as_str).chain([USER]));
                        return Err(format!("'{of}' ist kein Merkmal, kein Feld wie tabelle.spalte und nicht '{USER}'{hint}"));
                    }
                    if v.is_empty() {
                        return Err(format!("zu '{of}' fehlt der Wert, etwa {of}=4711"));
                    }
                    out.keys.push((of.into(), v.into()));
                }
                None => {
                    let t = t.trim();
                    if !is_telling(t) {
                        return Err(format!("'{t}' ist zu kurz und stünde auch in vielem, das nichts mit der Person zu tun hat. Nimm mindestens vier Zeichen mit einem Buchstaben, am besten Vor- und Nachname"));
                    }
                    out.words.push(t.into());
                }
            }
        }
        if out.keys.is_empty() && out.words.is_empty() {
            return Err("es fehlt, um wen es geht, etwa kunde=4711 \"Erika Muster\"".into());
        }
        Ok(out)
    }
}

/// Whether a text says enough by itself to look for it everywhere.
fn is_telling(s: &str) -> bool {
    let n = s.chars().filter(|c| c.is_alphanumeric()).count();
    n >= 4 && s.chars().any(char::is_alphabetic) || n >= 7
}

/// The words of a text with their places, as they are compared: in small letters, and without umlauts.
fn tokens(s: &str) -> Vec<(Range<usize>, String)> {
    let mut out: Vec<(Range<usize>, String)> = Vec::new();
    for (i, c) in s.char_indices().filter(|(_, c)| c.is_alphanumeric()) {
        match out.last_mut() {
            Some((r, _)) if r.end == i => r.end = i + c.len_utf8(),
            _ => out.push((i..i + c.len_utf8(), String::new())),
        }
        let Some((_, word)) = out.last_mut() else { continue };
        for l in c.to_lowercase() {
            match l {
                'ä' => word.push_str("ae"),
                'ö' => word.push_str("oe"),
                'ü' => word.push_str("ue"),
                'ß' => word.push_str("ss"),
                l => word.push(l),
            }
        }
    }
    out
}

fn plain(s: &str) -> String {
    tokens(s).into_iter().map(|t| t.1).collect::<Vec<_>>().join(" ")
}

/// Some words that follow each other.
#[derive(Clone, Debug, PartialEq)]
struct Word {
    sum: String,
    count: usize,
    /// Unless this is empty, they only count where one of these names stands in the same text. A number says too little by itself.
    near: Vec<String>,
}

/// One person.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    number: u64,
    /// When, which is also the beginning of its line in the list of runs.
    time: i64,
    sums: bool,
    /// What the value belongs to, as it was typed, and its checksum.
    keys: Vec<(String, String)>,
    words: Vec<Word>,
    /// Columns of `Rohdaten` that are emptied in the rows that stay.
    empty: BTreeMap<String, Vec<String>>,
}

fn of_json(v: &Json) -> Option<Entry> {
    let texts = |v: &Json| v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect::<Vec<_>>());
    Some(Entry {
        number: v["nummer"].as_u64()?,
        time: v["zeit"].as_i64()?,
        sums: v["summen"].as_bool()?,
        keys: v["werte"].as_array()?.iter().map(|k| Some((k[0].as_str()?.into(), k[1].as_str()?.into()))).collect::<Option<_>>()?,
        words: v["worte"].as_array()?.iter().map(|w| Some(Word { sum: w[0].as_str()?.into(), count: w[1].as_u64()? as usize, near: texts(&w[2])? })).collect::<Option<_>>()?,
        empty: v["leer"].as_object()?.iter().map(|(t, c)| Some((t.clone(), texts(c)?))).collect::<Option<_>>()?,
    })
}

fn to_json(e: &Entry) -> Json {
    json!({"nummer": e.number, "zeit": e.time, "summen": e.sums, "werte": e.keys, "leer": e.empty,
        "worte": e.words.iter().map(|w| json!([w.sum, w.count, w.near])).collect::<Vec<_>>()})
}

fn read_list(access: &Path) -> Result<Vec<Entry>, String> {
    let path = access.join(LIST);
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {}", path.display(), e.reason())),
        Ok(t) => {
            let all = serde_json::from_str::<Vec<Json>>(&t).ok().and_then(|all| all.iter().map(of_json).collect());
            all.ok_or(format!("{}: nicht zu verstehen. Ohne diese Liste kämen gelöschte Personen mit alten Lieferungen zurück, deshalb geht es so nicht weiter", path.display()))
        }
    }
}

fn write_list(access: &Path, all: &[Entry]) -> Result<(), String> {
    write_private(access, LIST, &format!("[{}]\n", all.iter().map(|e| to_json(e).to_string()).collect::<Vec<_>>().join(",\n")))
}

fn secret(access: &Path) -> Result<Option<String>, String> {
    let path = access.join(SECRET);
    match std::fs::read_to_string(&path) {
        Ok(s) if s.trim().len() >= 32 => Ok(Some(s.trim().into())),
        Ok(_) => Err(format!("{}: beschädigt", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {}", path.display(), e.reason())),
    }
}

/// Everybody who was deleted, and what their values are called in this model.
pub struct Gone {
    key: hmac::Key,
    entries: Vec<Entry>,
    /// For each entry and each of its keys the group of columns.
    groups: Vec<Vec<String>>,
    same: Same,
    /// Of every column of the model and of the others that may hold such a value.
    lengths: BTreeSet<usize>,
    project: Project,
    /// What was found out about values and texts already.
    values: RefCell<HashMap<String, Vec<(usize, usize)>>>,
    texts: RefCell<HashMap<String, Option<String>>>,
}

/// So many answers are remembered.
const KNOWN: usize = 1 << 20;

/// What becomes of a row.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    Same,
    Changed,
    Gone,
}

/// What is in the columns of a table.
#[derive(Default)]
struct Columns {
    /// Values of a group.
    keys: Vec<(usize, String)>,
    texts: Vec<usize>,
    user: Option<usize>,
    version: Option<usize>,
}

fn sum(key: &hmac::Key, what: &str) -> String {
    hmac::sign(key, what.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

impl Gone {
    fn new(p: &Project, secret: &str, entries: Vec<Entry>) -> Gone {
        let same = Same::of(p);
        let group = |of: &String| match of.split_once('.') {
            Some((t, c)) => same.column(t, c),
            None if of == USER => USER.into(),
            None => same.meaning(p, of),
        };
        let groups = entries.iter().map(|e| e.keys.iter().map(|k| group(&k.0)).collect()).collect();
        let lengths = entries.iter().flat_map(|e| &e.words).map(|w| w.count).collect();
        Gone { key: hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()), entries, groups, same, lengths, project: p.clone(), values: RefCell::default(), texts: RefCell::default() }
    }

    /// Those of this project, if there are any.
    pub fn of(p: &Project) -> Result<Option<Gone>, String> {
        let access = p.root.join("zugang");
        let entries = read_list(&access)?;
        if entries.is_empty() {
            return Ok(None);
        }
        let secret = secret(&access)?.ok_or(format!("zugang/{SECRET} fehlt. Ohne die Datei kämen gelöschte Personen mit alten Lieferungen zurück. Hole sie aus einer Sicherung"))?;
        Ok(Some(Gone::new(p, &secret, entries)))
    }

    /// The same for somebody who is still there.
    fn asked(p: &Project, secret: &str, a: &Asked, number: u64) -> Gone {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let mut words = Vec::new();
        let mut add = |text: String, near: Vec<String>| {
            let w = Word { sum: sum(&key, &format!("wort {text}")), count: text.split(' ').count(), near };
            if !words.contains(&w) {
                words.push(w);
            }
        };
        let same = Same::of(p);
        for w in &a.words {
            let w = plain(w);
            // Lists often have the last name first.
            if let [first, last] = w.split(' ').collect::<Vec<_>>()[..] {
                add(format!("{last} {first}"), Vec::new());
            }
            add(w, Vec::new());
        }
        for (of, v) in a.keys.iter().filter(|(_, v)| !plain(v).is_empty()) {
            let near = match of.split_once('.') {
                // The protocol names users this way. In other texts somebody else can have that name.
                _ if of == USER => ["nutzer", "rollen", "firmenanmeldung"].map(String::from).to_vec(),
                _ if is_telling(v) && v.chars().any(char::is_alphabetic) => Vec::new(),
                Some((t, c)) => same.names(&same.column(t, c)).into_iter().chain([c.into()]).map(|n| plain(&n)).collect(),
                None => same.names(&same.meaning(p, of)).into_iter().chain([of.clone()]).map(|n| plain(&n)).collect::<BTreeSet<_>>().into_iter().collect(),
            };
            add(plain(v), near);
        }
        let keys = a.keys.iter().map(|(of, v)| (of.clone(), sum(&key, &format!("wert {v}")))).collect();
        let entry = Entry { number, time: now(), sums: a.sums, keys, words, empty: BTreeMap::new() };
        Gone::new(p, secret, vec![entry])
    }

    /// The entry with this value for a column of `group`.
    fn find(&self, group: &str, v: &str) -> Option<&Entry> {
        let mut known = self.values.borrow_mut();
        if known.len() > KNOWN {
            known.clear();
        }
        if !known.contains_key(v) {
            let sum = sum(&self.key, &format!("wert {}", v.trim()));
            let found = self.entries.iter().enumerate().flat_map(|(i, e)| e.keys.iter().enumerate().filter(|k| k.1.1 == sum).map(move |k| (i, k.0))).collect();
            known.insert(v.into(), found);
        }
        known[v].iter().find(|(e, k)| self.groups[*e][*k] == group).map(|(e, _)| &self.entries[*e])
    }

    /// A text without those who are gone.
    pub fn text(&self, s: &str) -> String {
        self.without(s).unwrap_or_else(|| s.into())
    }

    /// The same if that is another text.
    fn without(&self, s: &str) -> Option<String> {
        if self.lengths.is_empty() || s.is_empty() {
            return None;
        }
        if let Some(known) = self.texts.borrow().get(s) {
            return known.clone();
        }
        let (all, mut out, mut done, mut i) = (tokens(s), String::new(), 0, 0);
        let joined = format!(" {} ", all.iter().map(|t| t.1.as_str()).collect::<Vec<_>>().join(" "));
        'words: while i < all.len() {
            for n in self.lengths.iter().rev().filter(|n| i + **n <= all.len()) {
                let part = all[i..i + n].iter().map(|t| t.1.as_str()).collect::<Vec<_>>().join(" ");
                let own = sum(&self.key, &format!("wort {part}"));
                let fits = |w: &Word| w.sum == own && (w.near.is_empty() || w.near.iter().any(|n| joined.contains(&format!(" {n} "))));
                if let Some(e) = self.entries.iter().find(|e| e.words.iter().any(fits)) {
                    out.push_str(&s[done..all[i].0.start]);
                    let _ = write!(out, "gelöscht {}", e.number);
                    (done, i) = (all[i + n - 1].0.end, i + n);
                    continue 'words;
                }
            }
            i += 1;
        }
        let found = (done > 0).then(|| out + &s[done..]);
        let mut known = self.texts.borrow_mut();
        if known.len() > KNOWN {
            known.clear();
        }
        // Long ones do not come twice.
        if s.len() < 1000 {
            known.insert(s.into(), found.clone());
        }
        found
    }

    fn group(&self, table: &str, column: &str) -> Option<String> {
        let p = &self.project;
        if p.tables.contains_key(table) {
            return Some(self.same.column(table, column));
        }
        p.traits.contains_key(p.base(column)).then(|| self.same.meaning(p, column))
    }

    fn columns(&self, table: &str, fields: &[Field]) -> Columns {
        let mut out = Columns::default();
        let wanted: BTreeSet<&String> = self.groups.iter().flatten().collect();
        let own = table.starts_with("plattform_");
        let journal = is_journal(fields);
        for (i, f) in fields.iter().enumerate() {
            match f.name.as_str() {
                DELIVERY | CHECKSUM if self.is_raw(table) => continue,
                Journal::USER if own || journal => {
                    out.user = Some(i);
                    continue;
                }
                Journal::VERSION if own || journal => {
                    out.version = Some(i);
                    continue;
                }
                _ => {}
            }
            let group = if own { None } else { self.group(table, &f.name) };
            if let Some(g) = group.filter(|g| wanted.contains(g)) {
                out.keys.push((i, g));
            }
            if f.ty == DataType::Utf8 {
                out.texts.push(i);
            }
        }
        out
    }

    fn is_raw(&self, table: &str) -> bool {
        self.project.tables.get(table).is_some_and(|t| t.kind == Kind::Raw)
    }

    /// Change a row so that it does not tell about anybody who is gone.
    fn change(&self, table: &str, fields: &[Field], c: &Columns, row: &mut [Value]) -> Fate {
        let mut fate = Fate::Same;
        for (i, group) in &c.keys {
            if row[*i] == Value::Null {
                continue;
            }
            let Some(e) = self.find(group, &fields[*i].show(&row[*i])) else { continue };
            if !e.sums {
                return Fate::Gone;
            }
            row[*i] = pseudonym(e.number, &fields[*i]);
            fate = Fate::Changed;
            for name in e.empty.get(table).into_iter().flatten() {
                if let Some(n) = fields.iter().position(|f| f.name == *name) {
                    row[n] = Value::Null;
                }
            }
        }
        if let Some(Value::Utf8(v)) = c.version.map(|i| &row[i])
            && let Some((_, owner)) = v.split_once('/')
            && self.find(USER, owner).is_some()
        {
            // A draft, which nobody else knows of.
            return Fate::Gone;
        }
        if let Some(i) = c.user
            && let Value::Utf8(v) = &row[i]
            && let Some(e) = self.find(USER, v)
        {
            row[i] = Value::Utf8(format!("gelöscht {}", e.number));
            fate = Fate::Changed;
        }
        if table == VIEWS
            && let (Value::Utf8(user), Value::Utf8(page), Value::Utf8(choice)) = (&row[0], &row[2], &row[4])
            && (self.find(USER, user).is_some() || self.chosen(page, choice))
        {
            // Nobody else has any use for it, and a filter for somebody who is gone finds nothing.
            return Fate::Gone;
        }
        if table == LOCKS
            && let (Value::Utf8(of), Value::Utf8(v)) = (&row[2], &row[3])
            && let Some(e) = self.find(&self.same.meaning(&self.project, of), v)
        {
            if !e.sums {
                return Fate::Gone;
            }
            row[3] = Value::Utf8(pseudonym(e.number, &self.field(of)).to_string());
            fate = Fate::Changed;
        }
        if table == COMMENTS {
            match self.place(&row[0], &row[2]) {
                Some(None) => return Fate::Gone,
                Some(Some(new)) => {
                    row[2] = Value::Utf8(new);
                    fate = Fate::Changed;
                }
                None => {}
            }
        }
        for i in &c.texts {
            if let Value::Utf8(s) = &row[*i]
                && let Some(new) = self.without(s)
            {
                row[*i] = Value::Utf8(new);
                fate = Fate::Changed;
            }
        }
        fate
    }

    fn field(&self, of: &str) -> Field {
        self.project.traits.get(self.project.base(of)).map_or(Type::TEXT, |t| t.ty).field(of, true)
    }

    /// Whether a choice that somebody kept for a page filters by a person who is gone, or sorts by their column.
    fn chosen(&self, page: &str, choice: &str) -> bool {
        let named = |of: &str, v: &str| self.find(&self.same.meaning(&self.project, self.project.base(of)), v).is_some();
        // The columns are those of the choice, or else of the report.
        let own = self.project.reports.get(page).and_then(|r| r.column.as_ref()).map(|c| c.0.clone());
        let across = saved::pairs(choice).into_iter().find(|(n, _)| n == "spalte").map(|(_, v)| v).or(own);
        let mut of = String::new();
        saved::pairs(choice).into_iter().any(|(n, v)| {
            if n == "filter" {
                of = v;
                return false;
            }
            match n.as_str() {
                "wert" | "ausser" | "von" | "bis" => named(&of, &v),
                "sortspalte" => across.as_ref().is_some_and(|a| named(a, &v)),
                _ => false,
            }
        })
    }

    /// Of the place of a comment: nothing to do, or that it has to go, or a new one.
    fn place(&self, planning: &Value, place: &Value) -> Option<Option<String>> {
        let (Value::Utf8(planning), Value::Utf8(place)) = (planning, place) else { return None };
        let mut v: Json = serde_json::from_str(place).ok()?;
        let traits: Vec<&String> = self.project.plannings.get(planning).map(|p| p.traits.iter().map(|t| &t.0).collect()).unwrap_or_default();
        let mut all: Vec<(String, &mut Json)> = match &mut v {
            Json::Object(all) => all.iter_mut().map(|(n, v)| (n.clone(), v)).collect(),
            Json::Array(all) => all.iter_mut().enumerate().filter_map(|(i, v)| Some((traits.get(i)?.to_string(), v))).collect(),
            _ => return None,
        };
        let mut any = false;
        for (of, v) in &mut all {
            let Some(e) = v.as_str().and_then(|s| self.find(&self.same.meaning(&self.project, of), s)) else { continue };
            if !e.sums {
                return Some(None);
            }
            **v = pseudonym(e.number, &self.field(of)).to_string().into();
            any = true;
        }
        any.then(|| Some(v.to_string()))
    }

    /// The table without those who are gone, if anybody was there.
    pub fn sift(&self, name: &str, t: &Stored, room: Room) -> Result<Option<Stored>, String> {
        Ok(self.sift_with(name, t, room, &mut |_| Ok(()))?.0)
    }

    /// The same. `each` gets every row that is gone or changed, as it was. Says how many that were.
    fn sift_with(&self, name: &str, t: &Stored, room: Room, each: &mut dyn FnMut(Vec<Value>) -> Result<(), String>) -> Result<(Option<Stored>, [usize; 2]), String> {
        let wrong = |e: jssdb_types::Error| e.to_string();
        let fields = t.schema().fields.clone();
        let columns = self.columns(name, &fields);
        let mut needed: BTreeSet<usize> = columns.keys.iter().map(|k| k.0).chain(columns.texts.iter().copied()).chain(columns.user).chain(columns.version).collect();
        if [LOCKS, COMMENTS, VIEWS].contains(&name) {
            needed.extend(0..fields.len());
        }
        let (needed, all): (Vec<usize>, Vec<usize>) = (needed.into_iter().collect(), (0..fields.len()).collect());
        let (mut out, mut count) = (Gather::new(fields.clone(), room), [0; 2]);
        for from in (0..t.rows()).step_by(PIECE) {
            let rows = from..t.rows().min(from + PIECE);
            let read = t.read_rows(&needed, std::slice::from_ref(&rows)).map_err(wrong)?;
            // Rows from here on stay as they are.
            let mut kept = rows.start;
            let mut row = vec![Value::Null; fields.len()];
            for i in rows.clone() {
                needed.iter().zip(&read).for_each(|(c, v)| row[*c] = v.get(i - rows.start));
                let fate = self.change(name, &fields, &columns, &mut row);
                if fate == Fate::Same {
                    continue;
                }
                let old: Vec<Value> = t.read_rows(&all, std::slice::from_ref(&(i..i + 1))).map_err(wrong)?.iter().map(|c| c.get(0)).collect();
                if kept < i {
                    out.stored(t, kept..i)?;
                }
                kept = i + 1;
                if fate == Fate::Changed {
                    // Columns that are emptied need not be among those that were looked at.
                    let mut new = old.clone();
                    self.change(name, &fields, &columns, &mut new);
                    out.stored(&Stored::from_rows(fields.clone(), &[new]).map_err(wrong)?, 0..1)?;
                }
                count[usize::from(fate == Fate::Changed)] += 1;
                each(old)?;
            }
            if kept < rows.end {
                out.stored(t, kept..rows.end)?;
            }
        }
        Ok((if count == [0; 2] { None } else { Some(out.finish()?) }, count))
    }
}

/// What stands in a column in place of a value that says who it is.
fn pseudonym(number: u64, f: &Field) -> Value {
    match (f.ty, f.meaning) {
        (DataType::Utf8, _) => Value::Utf8(format!("gelöscht {number}")),
        (DataType::Int64, Meaning::Plain) => Value::Int64(-(1_000_000 + number as i64)),
        _ => Value::Null,
    }
}

fn is_journal(fields: &[Field]) -> bool {
    [Journal::VERSION, Journal::DIFFERENCE, Journal::USER, Journal::TIME].iter().all(|n| fields.iter().any(|f| f.name == *n))
}

/// Tables that only say how far something is.
fn is_apart(name: &str) -> bool {
    [STATE, POSITIONS, TESTS].contains(&name)
}

/// Rows of a table that are about the person.
pub struct Place {
    pub table: String,
    /// `Rohdaten`, `berechnet`, `Planung` and so on.
    pub kind: &'static str,
    pub fields: Vec<Field>,
    pub count: usize,
    pub rows: Vec<Vec<Value>>,
}

fn kind(p: &Project, name: &str, fields: &[Field]) -> &'static str {
    match p.tables.get(name) {
        Some(t) if t.kind == Kind::Raw => "Rohdaten",
        Some(_) => "berechnet",
        None if is_journal(fields) => "Planung",
        None if name == COMMENTS => "Kommentare",
        None if name == LOCKS => "Sperren",
        None if name == STEPS => "Freigaben",
        None if name == VIEWS => "Ansichten",
        None if name == ERRORS => "aussortierte Zeilen",
        None if name.starts_with("plattform_") => "Ladeläufe",
        None => "nicht im Modell",
    }
}

/// Everything that is known about somebody.
pub struct Known {
    pub places: Vec<Place>,
    /// Lines of the protocol.
    pub said: Vec<[String; 4]>,
    /// Files of the project that name the person, and what will become of them.
    files: Vec<files::File>,
    /// What else could be meant.
    hints: Vec<String>,
}

/// The secret, and the number of whoever is deleted next. Nothing is written yet if there is no secret.
fn begin(p: &Project) -> Result<(String, u64), String> {
    let access = p.root.join("zugang");
    let number = read_list(&access)?.iter().map(|e| e.number).max().unwrap_or(0) + 1;
    Ok((secret(&access)?.map_or_else(random_text, Ok)?, number))
}

/// Look everywhere. Changes nothing.
pub fn find(p: &Project, db: &Database, asked: &Asked) -> Result<Known, String> {
    let (secret, number) = begin(p)?;
    let g = Gone::asked(p, &secret, asked, number);
    look(p, db, &g, asked)
}

fn look(p: &Project, db: &Database, g: &Gone, asked: &Asked) -> Result<Known, String> {
    load_own(db)?;
    let mut places = Vec::new();
    for (name, t) in db.tables().filter(|(n, _)| !is_apart(n)) {
        let (mut rows, mut count) = (Vec::new(), 0);
        g.sift_with(name, t, db.loading_room(), &mut |row| {
            count += 1;
            if rows.len() < MOST {
                rows.push(row);
            }
            Ok(())
        })?;
        if count > 0 {
            let fields = t.schema().fields.clone();
            places.push(Place { table: name.into(), kind: kind(p, name, &fields), fields, count, rows });
        }
    }
    let mut said = Vec::new();
    for name in [crate::protocol::FILE, crate::protocol::VISITS] {
        for l in crate::sealed::lines(&p.root.join("zugang").join(name))? {
            if g.line(&l).is_some() {
                said.push([show_time(l.time), l.user, l.kind, l.text]);
            }
        }
    }
    let files = files::look(p, db, g)?;
    Ok(Known { hints: hints(p, db, asked, &places)?, places, said, files })
}

/// Names that the `Stammdaten` have for a value, so that somebody can look for them, too.
fn hints(p: &Project, db: &Database, asked: &Asked, places: &[Place]) -> Result<Vec<String>, String> {
    let (mut out, words) = (Vec::new(), asked.words.iter().map(|w| plain(w)).collect::<Vec<_>>());
    let mut names = BTreeSet::new();
    for (of, v) in asked.keys.iter().filter(|(of, _)| of != USER) {
        let base = of.split_once('.').map_or(of.as_str(), |o| o.1);
        let Some((master, _)) = p.traits.get(p.base(base)).and_then(|t| t.master.as_ref()) else { continue };
        let Some(place) = places.iter().find(|pl| pl.table == *master) else {
            if db.table(master).is_some() {
                out.push(format!("In den Stammdaten {master} gibt es {of} '{v}' nicht. Stimmt der Wert?"));
            }
            continue;
        };
        for row in place.rows.iter().take(10) {
            for (f, v) in place.fields.iter().zip(row) {
                if let Value::Utf8(s) = v
                    && is_telling(s)
                    && !words.contains(&plain(s))
                    && !asked.keys.iter().any(|k| k.1 == *s)
                {
                    names.insert(format!("{} \"{s}\"", f.name));
                }
            }
        }
    }
    if !names.is_empty() {
        out.push(format!("Nach Texten wird nur gesucht, wenn sie dabeistehen. In den Stammdaten steht: {}. Was davon die Person erkennen lässt, gib in Anführungszeichen mit an", names.into_iter().collect::<Vec<_>>().join(", ")));
    }
    Ok(out)
}

impl Gone {
    /// A line of the protocol without those who are gone, if it names them.
    fn line(&self, l: &crate::sealed::Said) -> Option<crate::sealed::Said> {
        let user = self.find(USER, &l.user).map(|e| format!("gelöscht {}", e.number)).or_else(|| self.without(&l.user));
        let text = self.without(&l.text);
        (user.is_some() || text.is_some()).then(|| crate::sealed::Said { user: user.unwrap_or(l.user.clone()), text: text.unwrap_or(l.text.clone()), ..l.clone() })
    }
}

impl Known {
    /// Add something that whoever asks has to know.
    pub fn warn(&mut self, text: String) {
        self.hints.push(format!("Achtung: {text}"));
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty() && self.said.is_empty() && self.files.is_empty()
    }

    /// For people, without any values.
    pub fn show(&self) -> String {
        let mut out = String::new();
        for p in &self.places {
            let _ = writeln!(out, "  {}: {} {} ({})", p.table, p.count, if p.count == 1 { "Zeile" } else { "Zeilen" }, p.kind);
        }
        if !self.said.is_empty() {
            let _ = writeln!(out, "  Protokoll: {} Zeilen", self.said.len());
        }
        for f in &self.files {
            let _ = writeln!(out, "  Datei {}: {}", f.name, f.fate.shown());
        }
        if out.is_empty() {
            out.push_str("  nichts\n");
        }
        self.hints.iter().for_each(|h| out += &format!("{h}\n"));
        out
    }

    /// As it leaves a server.
    pub fn to_json(&self) -> Json {
        let show = |p: &Place| p.rows.iter().map(|r| p.fields.iter().zip(r).map(|(f, v)| if *v == Value::Null { String::new() } else { f.show(v) }).collect::<Vec<_>>()).collect::<Vec<_>>();
        json!({
            "text": self.show(),
            "tabellen": self.places.iter().map(|p| json!({"tabelle": p.table, "art": p.kind, "anzahl": p.count, "spalten": p.fields.iter().map(|f| &f.name).collect::<Vec<_>>(), "zeilen": show(p)})).collect::<Vec<_>>(),
            "protokoll": self.said,
            "dateien": self.files.iter().map(|f| [&f.name, f.fate.shown()]).collect::<Vec<_>>(),
        })
    }
}

/// Make a workbook of what `Known::to_json` tells: one sheet for what there is, and one for each table.
pub fn workbook(v: &Json) -> Result<Vec<u8>, String> {
    use rust_xlsxwriter::{Format, Workbook};
    let (mut book, bold, wrong) = (Workbook::new(), Format::new().set_bold(), |e: rust_xlsxwriter::XlsxError| e.to_string());
    let text = |v: &Json| v.as_str().unwrap_or("").chars().take(32_000).collect::<String>();
    let list = |v: &Json| v.as_array().cloned().unwrap_or_default();
    let sheet = book.add_worksheet().set_name("Übersicht").map_err(wrong)?;
    for (c, h) in ["Wo", "Was", "Anzahl"].iter().enumerate() {
        sheet.write_with_format(0, c as u16, *h, &bold).map_err(wrong)?;
    }
    let mut lines: Vec<[String; 3]> = list(&v["tabellen"]).iter().map(|t| [text(&t["tabelle"]), text(&t["art"]), t["anzahl"].to_string()]).collect();
    lines.extend((!list(&v["protokoll"]).is_empty()).then(|| ["Protokoll".into(), "wer wann was getan hat".into(), list(&v["protokoll"]).len().to_string()]));
    lines.extend(list(&v["dateien"]).iter().map(|f| [text(&f[0]), "Datei des Projekts".into(), String::new()]));
    for (r, l) in lines.iter().enumerate() {
        for (c, s) in l.iter().enumerate() {
            sheet.write(r as u32 + 1, c as u16, s.as_str()).map_err(wrong)?;
        }
    }
    sheet.autofit();
    let said = json!({"tabelle": "Protokoll", "spalten": ["zeit", "nutzer", "art", "text"], "zeilen": v["protokoll"]});
    for (i, t) in list(&v["tabellen"]).iter().chain((!list(&v["protokoll"]).is_empty()).then_some(&said)).enumerate() {
        let name: String = format!("{} {}", i + 1, text(&t["tabelle"])).chars().take(31).collect();
        let sheet = book.add_worksheet().set_name(name).map_err(wrong)?;
        for (c, h) in list(&t["spalten"]).iter().enumerate() {
            sheet.write_with_format(0, c as u16, text(h), &bold).map_err(wrong)?;
        }
        for (r, row) in list(&t["zeilen"]).iter().enumerate() {
            for (c, s) in list(row).iter().enumerate() {
                sheet.write(r as u32 + 1, c as u16, text(s)).map_err(wrong)?;
            }
        }
        sheet.autofit();
    }
    book.save_to_buffer().map_err(wrong)
}

/// A deletion that is ready to be stored.
pub struct Ready {
    pub changes: Vec<Change>,
    /// What people agree to.
    pub text: String,
    /// Tells this state of things from others.
    pub print: String,
    secret: String,
    entry: Entry,
    edits: Vec<files::Edit>,
    user: String,
}

/// Compute what deleting somebody changes. Nothing is written.
pub fn prepare(p: &Project, db: &Database, asked: &Asked, user: &str) -> Result<Ready, String> {
    let (secret, number) = begin(p)?;
    let mut g = Gone::asked(p, &secret, asked, number);
    let mut stays = Vec::new();
    if asked.sums {
        (g.entries[0].empty, stays) = to_empty(p, db, &g, asked)?;
    }
    let known = look(p, db, &g, asked)?;
    keeps_administrator(p, &g)?;
    if known.is_empty() {
        return Err(format!("dazu gibt es nichts. {}", known.hints.join("\n")));
    }
    let edits = files::edits(&known.files);
    let (changes, counts, warnings) = without(p, db, &g, &edits)?;
    let mut text = String::from("Gefunden:\n") + &known.show();
    text.push_str(if asked.sums { "Zeilen bleiben, aber ohne die Person:\n" } else { "Gelöscht werden Zeilen, und in anderen wird der Name ersetzt:\n" });
    for (t, [gone, changed]) in &counts {
        let _ = writeln!(text, "  {t}: {gone} gelöscht, {changed} geändert");
    }
    for (t, c) in &g.entries[0].empty {
        let _ = writeln!(text, "  {t}: dabei geleert: {}", c.join(", "));
    }
    if !stays.is_empty() {
        let _ = writeln!(text, "  Diese Spalten behalten ihren Wert: {}. Lässt einer davon die Person erkennen, leere ihn mit --leeren", stays.join(", "));
    }
    if !asked.sums && counts.values().any(|c| c[0] > 0) {
        text.push_str("Summen, in denen die Person steckt, werden kleiner. Sollen sie gleich bleiben: --summen-behalten\n");
    }
    if !warnings.is_empty() {
        let _ = writeln!(text, "Hinweise des Modells danach:\n  {}", warnings.join("\n  "));
    }
    let mut shown = format!("{text}{asked:?}");
    edits.iter().for_each(|e| shown += &e.print());
    let print = crate::build::checksum(shown.as_bytes())[..16].into();
    Ok(Ready { changes, text, print, secret, entry: g.entries[0].clone(), edits, user: user.into() })
}

/// Somebody has to be left who can create users.
fn keeps_administrator(p: &Project, g: &Gone) -> Result<(), String> {
    let mut users = Users::of(&p.root).read()?.unwrap_or_default();
    let had = crate::company::has_administrator(&users);
    users.retain(|name, _| g.find(USER, name).is_none());
    if had && !crate::company::has_administrator(&users) {
        return Err(format!("nichts gelöscht: Danach gäbe es niemanden mehr mit der Rolle 'alles' und einem eigenen Passwort. Lege zuerst jemand anderen an: jssdb app nutzer PROJEKT NAME --rollen {}", crate::access::EVERYTHING));
    }
    Ok(())
}

/// Of the rows about somebody the columns that say something about only them, and those that stay.
#[allow(clippy::type_complexity)]
fn to_empty(p: &Project, db: &Database, g: &Gone, asked: &Asked) -> Result<(BTreeMap<String, Vec<String>>, Vec<String>), String> {
    let (mut empty, mut stays) = (BTreeMap::new(), Vec::new());
    for wanted in &asked.empty {
        let found = wanted.split_once('.').and_then(|(t, c)| p.tables.get(t).filter(|t| t.kind == Kind::Raw && t.fields.iter().any(|f| f.name == c)));
        found.ok_or(format!("--leeren: '{wanted}' ist kein Feld der Rohdaten wie kunden_roh.strasse"))?;
    }
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
        let Some(stored) = db.table(name) else { continue };
        let fields = &stored.schema().fields;
        let columns = g.columns(name, fields);
        if columns.keys.is_empty() {
            continue;
        }
        let of_person = |row: &[Value]| columns.keys.iter().any(|(i, group)| row[*i] != Value::Null && g.find(group, &fields[*i].show(&row[*i])).is_some());
        let mut own: Vec<(usize, BTreeSet<String>, bool)> = t.fields.iter().filter_map(|f| {
            let i = stored.schema().index_of(&f.name)?;
            (!columns.keys.iter().any(|k| k.0 == i)).then(|| (i, BTreeSet::new(), false))
        }).collect();
        let keys: Vec<usize> = columns.keys.iter().map(|k| k.0).collect();
        let mut row = vec![Value::Null; fields.len()];
        // First what the person has, then who else has it.
        for pass in 0..2 {
            for from in (0..stored.rows()).step_by(PIECE) {
                let rows = from..stored.rows().min(from + PIECE);
                let read = |c: &[usize]| stored.read_rows(c, std::slice::from_ref(&rows)).map_err(|e| e.to_string());
                let found = read(&keys)?;
                let whose: Vec<bool> = (0..rows.len()).map(|r| {
                    keys.iter().zip(&found).for_each(|(k, c)| row[*k] = c.get(r));
                    of_person(&row)
                }).collect();
                if pass == 0 && !whose.contains(&true) {
                    continue;
                }
                let others: Vec<usize> = own.iter().map(|o| o.0).collect();
                for ((_, values, shared), c) in own.iter_mut().zip(read(&others)?) {
                    for r in (0..rows.len()).filter(|r| whose[*r] == (pass == 0)) {
                        let v = c.get(r);
                        if v == Value::Null || pass == 1 && *shared {
                            continue;
                        }
                        match pass {
                            0 => drop(values.insert(v.to_string())),
                            _ => *shared |= values.contains(&v.to_string()),
                        }
                    }
                }
            }
        }
        for (i, values, shared) in own.iter().filter(|o| !o.1.is_empty()) {
            let c = &fields[*i].name;
            if asked.empty.contains(&format!("{name}.{c}")) || !shared && !g.same.is_needed(name, c) {
                empty.entry(name.clone()).or_insert_with(Vec::new).push(c.clone());
            } else if !t.fields.iter().any(|f| f.name == *c && f.ty.is_number() && f.ty != Type::INTEGER) || values.is_empty() {
                stays.push(format!("{name}.{c}"));
            }
        }
    }
    Ok((empty, stays))
}

/// How many rows of a table are gone and changed.
type Counts = BTreeMap<String, [usize; 2]>;

/// The tables without those who are gone, and everything that follows from them computed anew.
fn without(p: &Project, db: &Database, g: &Gone, edits: &[files::Edit]) -> Result<(Vec<Change>, Counts, Vec<String>), String> {
    load_own(db)?;
    let (mut work, mut counts, mut raw) = (db.clone(), Counts::new(), Vec::new());
    let mut other = BTreeSet::new();
    let is_computed = |n: &str| p.tables.get(n).is_some_and(|t| t.kind != Kind::Raw);
    for (name, t) in db.tables().filter(|(n, _)| !is_apart(n) && !is_computed(n)) {
        let (new, count) = g.sift_with(name, t, db.loading_room(), &mut |_| Ok(()))?;
        let sums: BTreeMap<&str, &str> = edits.iter().flat_map(|e| &e.sums).filter(|s| s.0 == name).map(|s| (s.1.as_str(), s.2.as_str())).collect();
        let new = if sums.is_empty() { new } else { Some(relabel(new.as_ref().unwrap_or(t), &sums)?) };
        let Some(new) = new else { continue };
        if count != [0; 2] {
            counts.insert(name.into(), count);
        }
        if p.tables.contains_key(name) {
            raw.push(name.to_string());
        }
        other.insert(name.to_string());
        work.insert(name, new);
    }
    changed_raw(&raw, &mut work)?;
    other.insert(STATE.into());
    let mut warnings = Vec::new();
    for c in compute(p, &work, Load::Only(&[]), &Progress::default())? {
        c.put(&mut work)?;
        warnings.extend(c.warnings.iter().map(|w| g.text(&format!("{}: {w}", c.table))));
        if !c.is_nothing() {
            other.insert(c.table);
        }
    }
    let mut left = Vec::new();
    for (name, t) in work.tables().filter(|(n, _)| !is_apart(n)) {
        if g.sift_with(name, t, work.loading_room(), &mut |_| Ok(()))?.1 != [0; 2] {
            left.push(name.to_string());
        }
    }
    if !left.is_empty() {
        return Err(format!("nichts gelöscht: Danach stünde die Person noch in {}. Das Modell setzt den Wert dort vermutlich aus Teilen zusammen. Gib auch den Wert an, der in den \
            Rohdaten steht, als tabelle.spalte=WERT", left.join(", ")));
    }
    let changes = other.into_iter().filter_map(|n| Some(replaced(&n, work.table(&n)?.clone(), db.table(&n).map(Stored::rows)))).collect();
    Ok((changes, counts, warnings))
}

/// Give deliveries the checksums of other files.
fn relabel(t: &Stored, sums: &BTreeMap<&str, &str>) -> Result<Stored, String> {
    let wrong = |e: jssdb_types::Error| e.to_string();
    let Some(at) = t.schema().index_of(CHECKSUM) else { return Ok(t.clone()) };
    if t.rows() == 0 {
        return Ok(t.clone());
    }
    let old = t.read_rows(&[at], std::slice::from_ref(&(0..t.rows()))).map_err(wrong)?.remove(0);
    let new = (0..t.rows()).map(|r| match old.get(r) {
        Value::Utf8(s) => Value::Utf8(sums.get(s.as_str()).map_or(s, |n| n.to_string())),
        v => v,
    });
    let mut columns = t.columns().to_vec();
    columns[at] = jssdb_storage::Column::from_values(DataType::Utf8, new).map_err(wrong)?;
    Stored::new(t.schema().clone(), columns).map_err(wrong)
}

impl Ready {
    /// Whether nothing has changed since that matters.
    pub fn fits(&self, db: &Database) -> bool {
        fits(&self.changes, db)
    }

    /// Delete. The caller lets nobody else work with the tables, and calls `finish` afterwards.
    pub fn store(self, p: &Project, to: &mut Store) -> Result<u64, String> {
        let access = p.root.join("zugang");
        let (time, number) = (self.entry.time, self.entry.number);
        // The list comes first: with it nothing that is left can bring the person back.
        // Before it the plan, so that whatever a crash leaves behind is either finished or taken back.
        let noted = guarded(&access, || {
            if files::planned(&access)?.is_some() {
                return Err("das vorige Löschen ist noch nicht zu Ende".into());
            }
            files::write_plan(&access, time, &self.edits).and_then(|()| {
                let mut all = read_list(&access)?;
                all.push(self.entry.clone());
                write_private(&access, SECRET, &format!("{}\n", self.secret))?;
                write_list(&access, &all)
            }).inspect_err(|_| drop(take_back(&access, time)))
        });
        noted?;
        let text = |s: &str| Value::Utf8(s.into());
        let line = vec![Value::Int64(time), Value::Int64(now()), text(REASON), text(&self.user), text(crate::runs::OK), text(&format!("Nummer {number}"))];
        let mut changes = self.changes;
        let done = with_line(&mut changes, line, to.database()).and_then(|()| store(changes, to));
        if done.is_err() {
            give_up(&access, time)?;
        }
        done.map(|()| number)
    }
}

/// Add a line to the list of runs, whose table may be among the changes already.
fn with_line(changes: &mut Vec<Change>, line: Vec<Value>, db: &Database) -> Result<(), String> {
    let fields = crate::runs::schema();
    match changes.iter().position(|c| c.table == RUNS) {
        None => changes.push(append_own(RUNS, fields, line, db)?),
        Some(i) => {
            let before = db.table(RUNS).map(Stored::rows);
            let mut one = Database::default();
            changes.remove(i).put(&mut one)?;
            append_own(RUNS, fields, line, &one)?.put(&mut one)?;
            changes.extend(one.remove(RUNS).map(|t| replaced(RUNS, t, before)));
        }
    }
    Ok(())
}

/// Take back what `Ready::store` has written beside the database.
fn give_up(access: &Path, time: i64) -> Result<(), String> {
    guarded(access, || take_back(access, time))
}

/// The same for who has the lock of `guarded` already.
fn take_back(access: &Path, time: i64) -> Result<(), String> {
    let mut all = read_list(access)?;
    if all.iter().any(|e| e.time == time) {
        all.retain(|e| e.time != time);
        write_list(access, &all)?;
    }
    files::drop_plan(access)
}

/// Whether a deletion has begun that is not finished. Until then files can be other ones than the database says, and
/// loading them would take their rows in twice.
pub fn is_unfinished(p: &Project) -> Result<bool, String> {
    Ok(files::planned(&p.root.join("zugang"))?.is_some())
}

/// Finish a deletion, also one that a crash or a full disk has interrupted: files, users, the protocol, and the old files
/// of the database, which `fold` gets rid of. `dir` is the folder of the database. Does nothing if there is none.
pub fn finish(p: &Project, dir: &Path, db: Database, user: &str, fold: &mut dyn FnMut() -> Result<(), String>) -> Result<(), String> {
    let access = p.root.join("zugang");
    let Some(time) = files::planned(&access)? else { return Ok(()) };
    load_own(&db)?;
    if !crate::runs::past(&db).any(|l| l.begin == time && l.reason == REASON) {
        return give_up(&access, time);
    }
    // It keeps the old files.
    drop(db);
    let mut end = || {
        let g = Gone::of(p)?.ok_or(format!("zugang/{LIST} fehlt"))?;
        clean(p, dir, &g, user)?;
        let other = files::place(&p.root, &access)?;
        fold()?;
        let number = g.entries.iter().find(|e| e.time == time).map_or(0, |e| e.number);
        let mut text = match number {
            0 => "Personen, die nach dieser Sicherung gelöscht wurden, sind wieder gelöscht".into(),
            _ => format!("Daten einer Person gelöscht, Nummer {number}. Sicherungen enthalten sie bis {}", show_time(time + IN_BACKUPS)),
        };
        if !other.is_empty() {
            let _ = write!(text, ". Diese Dateien hat inzwischen jemand geändert, und sie können die Person noch enthalten: {}", other.join(", "));
        }
        guarded(&access, || crate::protocol::note(&access, user, "daten", &text))?;
        files::drop_plan(&access)
    };
    // This goes to the list of runs, which stays, and files can be called like the person.
    let named = |e: String| Gone::of(p).ok().flatten().map_or(e.clone(), |g| g.text(&e));
    end().map_err(named).map_err(|e| format!("in den Tabellen ist die Person gelöscht, aber noch nicht überall: {e}. Bis das behoben ist, lädt JSSDB keine Dateien. Danach geht es beim nächsten Laden oder Start von selbst weiter"))
}

/// What is beside the tables: users, the protocol, files that wait, and the database before its format changed.
fn clean(p: &Project, dir: &Path, g: &Gone, user: &str) -> Result<(), String> {
    let access = p.root.join("zugang");
    let users = Users::of(&p.root);
    for name in users.read()?.unwrap_or_default().into_keys().filter(|n| g.find(USER, n).is_some()) {
        users.change(user, |all| {
            all.remove(&name);
            Ok(())
        })?;
    }
    guarded(&access, || {
        crate::company::remove(&access, &|name| g.find(USER, name).is_some())?;
        for name in [crate::protocol::FILE, crate::protocol::VISITS] {
            crate::sealed::black_out(&access, name, &mut |l| g.line(l))?;
        }
        Ok(())
    })?;
    for old in jssdb_persist::KEPT_VERSIONS.map(|v| dir.join(v)).into_iter().chain([p.root.join(crate::upload::FOLDER)]) {
        match std::fs::remove_dir_all(&old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {}", old.display(), e.reason())),
            _ => {}
        }
    }
    Ok(())
}

/// Delete everybody again who was deleted after this backup was made. Says how many rows that were.
pub fn again(p: &Project, dir: &Path, store_: &mut Store, user: &str) -> Result<usize, String> {
    let Some(g) = Gone::of(p)? else { return Ok(0) };
    let edits = files::edits(&files::look(p, store_.database(), &g)?);
    let (changes, counts, _) = without(p, store_.database(), &g, &edits)?;
    let rows = counts.values().flatten().sum();
    if rows == 0 && edits.is_empty() {
        return clean(p, dir, &g, user).map(|()| 0);
    }
    // With a plan, as for the first time: if a file cannot be changed, nothing is loaded before it is.
    let (access, time) = (p.root.join("zugang"), now());
    guarded(&access, || files::write_plan(&access, time, &edits).inspect_err(|_| drop(files::drop_plan(&access))))?;
    let text = |s: &str| Value::Utf8(s.into());
    let line = vec![Value::Int64(time), Value::Int64(now()), text(REASON), text(user), text(crate::runs::OK), text("Nach dem Wiederherstellen")];
    let mut changes = changes;
    with_line(&mut changes, line, store_.database()).and_then(|()| store(changes, store_)).inspect_err(|_| drop(give_up(&access, time)))?;
    let db = store_.database().clone();
    finish(p, dir, db, user, &mut || store_.checkpoint().map(drop).map_err(|e| e.to_string()))?;
    Ok(rows)
}

/// What is left in files that no program can correct.
pub fn left(p: &Project) -> Result<Vec<String>, String> {
    let Some(g) = Gone::of(p)? else { return Ok(Vec::new()) };
    files::named(p, &g)
}

/// Everybody who was deleted, for people.
pub fn list(p: &Project) -> Result<String, String> {
    let all = read_list(&p.root.join("zugang"))?;
    if all.is_empty() {
        return Ok("Bisher wurde niemand gelöscht\n".into());
    }
    let open = files::planned(&p.root.join("zugang"))?;
    let line = |e: &Entry| {
        let until = e.time + IN_BACKUPS;
        if open == Some(e.time) {
            return format!("  {}: am {}, noch nicht zu Ende. Es geht beim nächsten Laden oder Start weiter\n", e.number, show_time(e.time));
        }
        let backups = if until > now() { format!("in Sicherungen noch bis {}", show_time(until)) } else { "auch in den laufenden Sicherungen nicht mehr".into() };
        format!("  {}: am {}, {}, {backups}\n", e.number, show_time(e.time), if e.sums { "Summen behalten" } else { "Zeilen gelöscht" })
    };
    Ok(format!("Gelöschte Personen, nach ihrer Nummer. Wer es war, steht nirgends:\n{}", all.iter().map(line).collect::<String>()))
}

/// Backups from before this moment have somebody in them whose time there is over.
pub fn over(project: &Path) -> Option<i64> {
    read_list(&project.join("zugang")).ok()?.iter().map(|e| e.time).filter(|t| t + IN_BACKUPS < now()).max()
}

/// Write the present list into a folder with backups of `zugang`, so that restoring an old one does not bring anybody back.
pub fn copy_list(project: &Path, to: &Path) -> Result<(), String> {
    copy_list_from(&project.join("zugang"), to)
}

pub fn copy_list_from(from: &Path, to: &Path) -> Result<(), String> {
    for name in [SECRET, LIST] {
        let read = |dir: &Path| std::fs::read_to_string(dir.join(name)).ok();
        if let Some(text) = read(from).filter(|t| read(to).as_ref() != Some(t)) {
            write_private(to, name, &text)?;
        }
    }
    Ok(())
}

/// What to say after a deletion.
pub fn done(p: &Project, backed_up: bool) -> Result<String, String> {
    let all = read_list(&p.root.join("zugang"))?;
    let Some(last) = all.last() else { return Ok(String::new()) };
    let mut out = format!("Gelöscht, Nummer {}. In den Tabellen, den alten Dateien der Datenbank und im Protokoll steht die Person nicht mehr.\n", last.number);
    let left = left(p)?;
    if !left.is_empty() {
        let _ = writeln!(out, "Bitte von Hand ändern, denn hier steht sie noch: {}. Lade danach einmal neu und ruf den Befehl noch einmal auf, denn das Protokoll hält auch Änderungen am Modell fest", left.join(", "));
    }
    let _ = writeln!(out, "{}", if backed_up {
        format!("Sicherungen, die JSSDB selbst macht, enthalten sie bis {}. Wer vorher eine zurückholt, bekommt sie ohne die Person", show_time(last.time + IN_BACKUPS))
    } else {
        "Sicherungen, die es schon gibt, enthalten sie noch. JSSDB löscht sie erst, wenn die Plattform mit --sicherungen läuft".into()
    });
    out.push_str("Nicht erreicht werden: von Hand oder vor einem Update gemachte Sicherungen und Kopien, frühere Exporte, Git, die Quellen außerhalb, das System, an das das Protokoll geht, und Reste auf der Platte, bis sie überschrieben sind");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_compared_by_their_words() {
        let p = Project::read(Path::new("/nicht/da")).unwrap_or_default().0;
        let asked = Asked { keys: vec![("kunde".into(), "4711".into())], words: vec!["Jörg Groß".into(), "j.gross@beispiel.de".into()], ..Asked::default() };
        let g = Gone::asked(&p, "geheim", &asked, 3);
        for (text, want) in [
            ("An Jörg  Groß, bitte", "An gelöscht 3, bitte"), ("GROSS, Joerg", "gelöscht 3"), ("mail: J.Gross@beispiel.de!", "mail: gelöscht 3!"),
            ("kunde 4711 ruft an", "kunde gelöscht 3 ruft an"), ("{\"kunde\":\"4711\"}", "{\"kunde\":\"gelöscht 3\"}"),
            ("4711 Stück", "4711 Stück"), ("kunde 47110", "kunde 47110"), ("Jörg Grosse", "Jörg Grosse"), ("Großjörg", "Großjörg"), ("", ""),
        ] {
            assert_eq!(g.text(text), want);
        }
    }

    /// However few backups there are, those from before a deletion go when their time is over. The last one stays in any case.
    #[test]
    fn backups_from_before_a_deletion_end() {
        let dir = std::env::temp_dir().join(format!("jssdb-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (root, into) = (dir.join("p"), dir.join("s"));
        std::fs::create_dir_all(root.join("zugang")).unwrap();
        // Once, because the names change every second.
        let (day, now) = (24 * 60 * 60 * 1_000_000, now());
        let name = |ago: i64| format!("p-{}", jiff::Timestamp::from_microsecond(now - ago * day).unwrap().strftime("%Y-%m-%d-%H%M%S"));
        for ago in [20, 17, 15, 3] {
            std::fs::create_dir_all(into.join(name(ago)).join("zugang")).unwrap();
            std::fs::write(into.join(name(ago)).join(crate::backup::MARK), crate::backup::origin(&root).unwrap()).unwrap();
        }
        let left = || std::fs::read_dir(&into).unwrap().count();
        let entry = |ago: i64| Entry { number: 1, time: now - ago * day, sums: false, keys: Vec::new(), words: Vec::new(), empty: BTreeMap::new() };
        for (ago, want) in [(13, 4), (16, 2), (14, 1)] {
            write_list(&root.join("zugang"), &[entry(ago)]).unwrap();
            crate::backup::forget_old(&root, &into).unwrap();
            assert_eq!(left(), want, "{ago}");
            assert!(into.join(name(3)).join("zugang").join(LIST).exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
