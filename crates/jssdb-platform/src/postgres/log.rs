//! Changes from the log of PostgreSQL, through logical decoding with its own plugin `pgoutput`.
//!
//! A slot at the server says from where on it must keep its log for us. Each run first lets go of what every table has
//! stored by then, and then looks at the rest without taking it. So nothing depends on whether the server hears that
//! something was stored.
//!
//! A table begins with all its rows, read in one snapshot. Which transactions this snapshot saw is known by their
//! numbers, so that each change is either in it or comes afterwards, and never both.

use super::*;
use crate::log::{Heard, Log, Logged, Reader, Row};
use crate::stream::Positions;
use jssdb_storage::Scratch;
use postgres::binary_copy::BinaryCopyOutIter;
use postgres::error::SqlState;
use postgres::fallible_iterator::FallibleIterator;
use std::collections::HashMap;
use std::time::Instant;

/// The one publication that says which tables can be followed. With a single name, the server never looks for one that
/// did not exist yet at some place in its log.
const PUBLICATION: &str = "jssdb";

pub const SLOT: &str = "merker";
const PLACE: &str = "stelle";
const STAMP: &str = "stempel";
const STILL: &str = "abbild";
const SINCE: &str = "seit";
const MARK: &str = "zuletzt";
const START: &str = "start";

/// About so many changes are taken at once. A transaction always comes as a whole.
const MOST: i64 = 500_000;
/// How long to wait until transactions have ended that were running already.
const PATIENCE: Duration = Duration::from_secs(120);
/// Without changes, positions are only stored after so many bytes of the log. Otherwise each look would store something.
const IDLE: u64 = 1 << 20;
/// More than this does not stay in memory.
const IN_MEMORY: usize = 32 << 20;
const BLOCK: usize = 1 << 20;
/// So many rows wait until what is missing in them is asked for.
const AT_ONCE: usize = 10_000;
/// A run that was ended hard may still hold the slot for so long, because the server notices only after a while.
const HELD: Duration = Duration::from_secs(30);
/// From 1970 to 2000 in microseconds.
const EPOCH: i64 = 946_684_800_000_000;

/// Not in a transaction, because a slot cannot be changed in all of them.
const SETTINGS: &str = "\
SET DateStyle = 'ISO, YMD'; SET TimeZone = 'UTC'; SET extra_float_digits = 1; SET standard_conforming_strings = on;
SET lock_timeout = '2min'; SET statement_timeout = '1h'";

/// Try again while somebody else uses the slot.
fn patiently<T>(mut f: impl FnMut() -> Result<T, (Option<SqlState>, String)>) -> Result<T, (Option<SqlState>, String)> {
    let begin = Instant::now();
    loop {
        match f() {
            Err((Some(SqlState::OBJECT_IN_USE), _)) if begin.elapsed() < HELD => std::thread::sleep(Duration::from_millis(100)),
            Err((Some(SqlState::OBJECT_IN_USE), e)) => return Err((Some(SqlState::OBJECT_IN_USE), format!("{e}. Lädt gerade ein zweites JSSDB dieses Projekt? Eine Kopie des Ordners braucht \
                einen eigenen Platz im Log: Lösche dort zugang/{}", crate::log::FILE))),
            done => return done,
        }
    }
}

fn told(e: Error) -> (Option<SqlState>, String) {
    (e.code().cloned(), message(&e))
}

fn place(text: &str) -> Option<u64> {
    let (high, low) = text.split_once('/')?;
    Some(u64::from_str_radix(high, 16).ok()? << 32 | u64::from_str_radix(low, 16).ok()?)
}

fn show_place(at: u64) -> String {
    format!("{:X}/{:X}", at >> 32, at & 0xffff_ffff)
}

/// Which transactions somebody has seen, as PostgreSQL writes it: `xmin:xmax:running,running`.
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    least: u64,
    next: u64,
    running: Vec<u64>,
}

impl Snapshot {
    fn parse(text: &str) -> Option<Snapshot> {
        let mut parts = text.split(':');
        let (least, next) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        let running = parts.next()?.split(',').filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<_>>()?;
        Some(Snapshot { least, next, running })
    }

    fn show(&self) -> String {
        let running: Vec<_> = self.running.iter().map(u64::to_string).collect();
        format!("{}:{}:{}", self.least, self.next, running.join(","))
    }

    /// The log only has the lower half of a number. It is near `next`, because nobody asks long after that.
    fn saw(&self, id: u32) -> bool {
        let id = self.next as i64 + i64::from(id.wrapping_sub(self.next as u32) as i32);
        let Ok(id) = u64::try_from(id) else { return true };
        id < self.least || id < self.next && !self.running.contains(&id)
    }
}

type Mark = (u64, i64, u32);

/// How far a table has read.
#[derive(Clone, Debug, PartialEq)]
struct Position {
    slot: String,
    /// All commits before this are in the table.
    at: u64,
    /// Where it was when all rows were read.
    since: u64,
    /// The last commit before `at` with its time and number, if there was one since. In a server that was set back to an
    /// earlier state and went on from there, another one is at this place.
    mark: Option<Mark>,
    /// Since when the server was running. Nobody can set it back without a new start.
    start: String,
    /// What tells that the table and its publication are still the same.
    stamp: String,
    /// The table began with this snapshot, and up to there in the log are changes that it has seen.
    still: Option<(Snapshot, u64)>,
}

impl Position {
    fn read(p: &Positions) -> Option<Position> {
        let still = match p.get(STILL) {
            None => None,
            Some(s) => {
                let (snapshot, until) = s.split_once(' ')?;
                Some((Snapshot::parse(snapshot)?, place(until)?))
            }
        };
        let mark = match p.get(MARK) {
            None => None,
            Some(m) => {
                let mut parts = m.split(' ');
                Some((place(parts.next()?)?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
            }
        };
        Some(Position { slot: p.get(SLOT)?.clone(), at: place(p.get(PLACE)?)?, since: place(p.get(SINCE)?)?, mark, start: p.get(START)?.clone(), stamp: p.get(STAMP)?.clone(), still })
    }

    fn write(&self) -> Positions {
        let mut out: Positions = [(SLOT, self.slot.clone()), (PLACE, show_place(self.at)), (SINCE, show_place(self.since)), (START, self.start.clone()), (STAMP, self.stamp.clone())].map(|(k, v)| (k.to_string(), v)).into();
        if let Some((commit, time, id)) = self.mark {
            out.insert(MARK.into(), format!("{} {time} {id}", show_place(commit)));
        }
        if let Some((s, until)) = self.still.as_ref().filter(|s| s.1 > self.at) {
            out.insert(STILL.into(), format!("{} {}", s.show(), show_place(*until)));
        }
        out
    }

    /// Whether the table has what a transaction did that was committed at this place.
    fn has(&self, commit: u64, id: u32) -> bool {
        commit < self.at || self.still.as_ref().is_some_and(|(s, until)| commit < *until && s.saw(id))
    }
}

/// A table at the server that can be followed.
struct Known {
    oid: u32,
    /// Ready to stand in a query.
    name: String,
    /// The columns that tell a row from others, with their types, unless old rows are in the log as a whole.
    key: Vec<(String, String)>,
    stamp: String,
    /// What the log says about its rows.
    columns: Vec<String>,
}

/// What a transaction did to one table.
struct Entry<'a> {
    commit: u64,
    /// In microseconds since 1970.
    time: i64,
    id: u32,
    message: &'a [u8],
}

const HEAD: usize = 24;

/// Messages from the log, in memory or in a temporary file.
#[derive(Default)]
struct Kept {
    full: Vec<Vec<u8>>,
    last: Vec<u8>,
    file: Option<Scratch>,
    /// Where the blocks are in the file. They come before those in memory.
    blocks: Vec<(u64, usize)>,
}

impl Kept {
    fn put(&mut self, e: &Entry) -> Result<(), String> {
        let wrong = |e: jssdb_types::Error| e.to_string();
        self.last.extend((e.message.len() as u32).to_le_bytes());
        self.last.extend(e.commit.to_le_bytes());
        self.last.extend(e.time.to_le_bytes());
        self.last.extend(e.id.to_le_bytes());
        self.last.extend(e.message);
        if self.last.len() < BLOCK {
            return Ok(());
        }
        self.full.push(std::mem::take(&mut self.last));
        if self.file.is_some() || self.full.iter().map(Vec::len).sum::<usize>() > IN_MEMORY {
            let file = match &mut self.file {
                Some(f) => f,
                none => none.insert(Scratch::new(None).map_err(wrong)?),
            };
            for block in self.full.drain(..) {
                self.blocks.push((file.write(&block).map_err(wrong)?, block.len()));
            }
        }
        Ok(())
    }

    fn each(&self, f: &mut dyn FnMut(Entry) -> Result<(), String>) -> Result<(), String> {
        let mut all = |block: &[u8]| {
            let mut rest = block;
            while let Some((head, after)) = rest.split_first_chunk::<HEAD>() {
                let (length, commit, time, id) = (&head[..4], &head[4..12], &head[12..20], &head[20..]);
                let length = u32::from_le_bytes(length.try_into().unwrap_or_default()) as usize;
                let (message, next) = after.split_at(length);
                f(Entry {
                    commit: u64::from_le_bytes(commit.try_into().unwrap_or_default()),
                    time: i64::from_le_bytes(time.try_into().unwrap_or_default()),
                    id: u32::from_le_bytes(id.try_into().unwrap_or_default()),
                    message,
                })?;
                rest = next;
            }
            Ok::<_, String>(())
        };
        if let Some(file) = &self.file {
            for (at, length) in &self.blocks {
                all(&file.read(*at, *length).map_err(|e| e.to_string())?)?;
            }
        }
        self.full.iter().chain([&self.last]).try_for_each(|b| all(b))
    }
}

/// Reads the parts of a message.
struct Bytes<'a>(&'a [u8]);

const ODD: &str = "das Log enthält etwas Unbekanntes. Lies die Tabelle neu: jssdb app ausfuehren PROJEKT --tabelle NAME";

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (a, b) = self.0.split_at_checked(n).ok_or(ODD)?;
        self.0 = b;
        Ok(a)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        self.take(N)?.try_into().map_err(|_| ODD.to_string())
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.array::<1>()?[0])
    }

    fn short(&mut self) -> Result<usize, String> {
        Ok(usize::from(u16::from_be_bytes(self.array()?)))
    }

    fn int(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn long(&mut self) -> Result<u64, String> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    fn text(&mut self) -> Result<String, String> {
        let end = self.0.iter().position(|b| *b == 0).ok_or(ODD)?;
        let text = String::from_utf8_lossy(self.take(end)?).into_owned();
        self.take(1)?;
        Ok(text)
    }

    fn cells(&mut self) -> Result<Vec<Cell<'a>>, String> {
        let n = self.short()?;
        (0..n).map(|_| Ok(match self.byte()? {
            b'n' => Cell::Null,
            b'u' => Cell::Same,
            b't' => {
                let length = self.int()? as usize;
                Cell::Text(std::str::from_utf8(self.take(length)?).map_err(|_| ODD)?)
            }
            _ => return Err(ODD.into()),
        })).collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Cell<'a> {
    Null,
    /// A long value that is as it was, and which the log does not repeat.
    Same,
    Text(&'a str),
}

/// How a table looked like at some place in the log.
struct Shape {
    /// For each column that is asked for, its place.
    places: Vec<Option<usize>>,
    keys: Vec<usize>,
    /// All columns.
    types: Vec<Native>,
}

/// What came out of one look at the log.
#[derive(Default)]
struct Found {
    kept: Kept,
    /// All commits before this were looked at.
    reached: u64,
    more: bool,
    /// The last commit.
    mark: Option<Mark>,
    /// Whether there was anything for one of our tables.
    any: bool,
    /// Tables that were emptied, and when.
    emptied: Vec<(u32, u64, u32)>,
}

/// All tables as they are at one moment.
struct Still {
    connection: Postgres,
    snapshot: Snapshot,
    /// Commits that the snapshot has not seen are not before this.
    from: u64,
    until: u64,
}

pub struct PostgresLog {
    access: Access,
    /// Without a transaction.
    now: Postgres,
    slot: String,
    look: bool,
    readers: Vec<(Reader, Result<Known, String>, Option<Position>)>,
    /// Positions of other tables can be used only if the slot still has what came after them.
    found: Option<Found>,
    still: Option<Still>,
    /// Since when the server is running.
    start: String,
    warnings: Vec<String>,
    /// Types by number, because those of domains must be asked for.
    types: HashMap<u32, Native>,
}

fn open(a: &Access) -> Result<Postgres, String> {
    let mut client = sign_in(a)?;
    client.batch_execute(SETTINGS).map_err(|e| message(&e))?;
    Ok(Postgres(client))
}

fn text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

impl Postgres {
    /// One value as text.
    fn one(&mut self, sql: &str) -> Result<String, String> {
        let row = self.0.query_one(&format!("SELECT ({sql})::text"), &[]).map_err(|e| message(&e))?;
        Ok(row.get::<_, Option<String>>(0).unwrap_or_default())
    }

    /// The end of the log.
    fn end(&mut self) -> Result<u64, String> {
        self.one("pg_current_wal_insert_lsn()").and_then(|t| place(&t).ok_or(ODD.into()))
    }

    /// Whether the server writes what is needed into its log.
    fn can_decode(&mut self) -> Result<(), String> {
        let version: u32 = self.one("current_setting('server_version_num')")?.parse().unwrap_or(0);
        if version < 140_000 {
            return Err("Änderungen aus dem Log gibt es erst ab PostgreSQL 14".into());
        }
        if self.one("pg_is_in_recovery()")? == "true" {
            return Err("das ist eine Kopie, die einem anderen Server folgt (Standby). Änderungen aus dem Log gibt nur der Hauptserver".into());
        }
        let level = self.one("current_setting('wal_level')")?;
        if level != "logical" {
            return Err(format!("im Log der Datenbank stehen die Änderungen nicht so, dass andere sie lesen können (wal_level ist '{level}'). Ein Verwalter der \
                Datenbank führt dort aus: ALTER SYSTEM SET wal_level = 'logical'; und startet sie danach neu"));
        }
        Ok(())
    }

    fn known(&mut self, table: &str, columns: Option<&[String]>) -> Result<Known, String> {
        let sql = "SELECT format('%I.%I', n.nspname, c.relname), c.oid, c.relkind::text, c.relreplident::text, n.nspname::text, c.relname::text,
              row_security_active(c.oid), c.relkind = 'r' AND EXISTS (SELECT FROM pg_inherits i WHERE i.inhparent = c.oid)
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.oid = to_regclass($1)";
        let row = self.0.query_opt(sql, &[&table]).map_err(|e| message(&e))?.ok_or_else(|| format!("die Tabelle {table} gibt es dort nicht"))?;
        let (name, oid, kind, identity): (String, u32, String, String) = (row.get(0), row.get(1), row.get(2), row.get(3));
        let (schema, short): (String, String) = (row.get(4), row.get(5));
        if !["r", "p"].contains(&kind.as_str()) {
            return Err(format!("{name} ist keine Tabelle, sondern etwa eine View. Im Log stehen nur Tabellen. Nimm 'abfrage'"));
        }
        if row.get(6) {
            return Err(format!("der Nutzer darf von {name} nicht alle Zeilen lesen (Row Level Security), im Log stehen aber alle. Nimm 'abfrage'"));
        }
        if row.get(7) {
            return Err(format!("von {name} sind andere Tabellen abgeleitet (INHERITS), und im Log stehen deren Zeilen nicht unter {name}. Nimm 'abfrage'"));
        }

        let sql = "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod)
            FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY (i.indkey)
            WHERE i.indrelid = $1 AND CASE WHEN $2 THEN i.indisreplident ELSE i.indisprimary END ORDER BY array_position(i.indkey::int2[], a.attnum)";
        let key = self.0.query(sql, &[&oid, &(identity == "i")]).map_err(|e| message(&e))?;
        let key: Vec<(String, String)> = key.iter().map(|r| (r.get(0), r.get(1))).collect();
        if identity == "n" || identity != "f" && key.is_empty() {
            return Err(format!("{name} hat keinen Primärschlüssel, deshalb sagt das Log nicht, welche Zeile geändert oder gelöscht wurde. Ein Verwalter der Datenbank \
                legt einen an oder führt dort aus: ALTER TABLE {name} REPLICA IDENTITY FULL; In dieser Reihenfolge, denn veröffentlichte Tabellen ohne das eine oder \
                andere lassen dort kein UPDATE und DELETE mehr zu"));
        }

        // Older versions lack some columns of the catalog. The stamp changes when the table was taken out and put back,
        // because what happened in between is not in the log.
        let sql = "SELECT concat_ws(' ', p.oid, p.xmin, r.oid, r.xmin, $3::oid), p.pubinsert AND p.pubupdate AND p.pubdelete AND p.pubtruncate,
              to_jsonb(t) ->> 'rowfilter', ARRAY(SELECT jsonb_array_elements_text(to_jsonb(t) -> 'attnames'))
            FROM pg_publication p JOIN pg_publication_tables t ON t.pubname = p.pubname AND t.schemaname = $1 AND t.tablename = $2
              LEFT JOIN pg_publication_rel r ON r.prpubid = p.oid AND r.prrelid = $3
            WHERE p.pubname = $4";
        let Some(row) = self.0.query_opt(sql, &[&schema, &short, &oid, &PUBLICATION]).map_err(|e| message(&e))? else {
            let there = self.0.query_opt("SELECT FROM pg_publication WHERE pubname = $1", &[&PUBLICATION]).map_err(|e| message(&e))?.is_some();
            let parts = kind == "p";
            let how = match (there, parts) {
                (false, false) => format!("CREATE PUBLICATION {PUBLICATION} FOR TABLE {name};"),
                (false, true) => format!("CREATE PUBLICATION {PUBLICATION} FOR TABLE {name} WITH (publish_via_partition_root = true);"),
                (true, false) => format!("ALTER PUBLICATION {PUBLICATION} ADD TABLE {name};"),
                (true, true) => format!("ALTER PUBLICATION {PUBLICATION} SET (publish_via_partition_root = true); und, falls {name} noch fehlt: ALTER PUBLICATION {PUBLICATION} ADD TABLE {name};"),
            };
            return Err(format!("{name} ist dort nicht zum Mitlesen freigegeben. Ein Verwalter der Datenbank führt dort aus: {how}"));
        };
        if !row.get::<_, bool>(1) {
            return Err(format!("die Veröffentlichung '{PUBLICATION}' gibt nicht alle Arten von Änderungen weiter. Ein Verwalter der Datenbank führt dort aus: \
                ALTER PUBLICATION {PUBLICATION} SET (publish = 'insert, update, delete, truncate');"));
        }
        if row.get::<_, Option<String>>(2).is_some() {
            return Err(format!("die Veröffentlichung '{PUBLICATION}' gibt von {name} nur bestimmte Zeilen weiter (WHERE). Dann fehlt, was aus der Auswahl herausfällt. \
                Nimm die Bedingung dort heraus und filtere in der Umrechnung"));
        }
        let published: Vec<String> = row.get(3);
        let sql = "SELECT attname::text, attgenerated <> '', concat(attnum, ':', xmin) FROM pg_attribute WHERE attrelid = $1 AND attnum > 0 AND NOT attisdropped ORDER BY attnum";
        let rows = self.0.query(sql, &[&oid]).map_err(|e| message(&e))?;
        let there: Vec<(String, bool)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        // Another type or name for a column can change what all rows say, and the log does not tell.
        let used = rows.iter().filter(|r| columns.unwrap_or_default().iter().any(|c| *c == r.get::<_, &str>(0))).map(|r| r.get::<_, String>(2));
        let shape = crate::build::checksum(used.collect::<Vec<_>>().join(" ").as_bytes());
        for c in columns.unwrap_or_default() {
            let Some((_, computed)) = there.iter().find(|t| t.0 == *c) else {
                let names: Vec<&str> = there.iter().map(|t| t.0.as_str()).collect();
                return Err(format!("die Spalte \"{c}\" gibt es in {name} nicht{} Vorhanden sind: {}", crate::model::hint(c, names.iter().copied()), names.join(", ")));
            };
            if *computed {
                return Err(format!("die Spalte \"{c}\" von {name} rechnet die Datenbank selbst aus (GENERATED), deshalb steht sie nicht im Log. Rechne sie in der Umrechnung aus"));
            }
            if !published.is_empty() && !published.contains(c) {
                return Err(format!("die Veröffentlichung '{PUBLICATION}' gibt die Spalte \"{c}\" von {name} nicht weiter"));
            }
        }
        // What the log says of old rows is read as the table is now, so it must have been the same then.
        let names: Vec<&str> = key.iter().map(|k| k.0.as_str()).collect();
        let shape = format!("{shape} {identity} {}", crate::build::checksum(format!("{names:?}").as_bytes()));
        let columns = there.into_iter().filter(|(c, computed)| !computed && (published.is_empty() || published.contains(c))).map(|t| t.0).collect();
        Ok(Known { columns, oid, name, key: if identity == "f" { Vec::new() } else { key }, stamp: format!("{} {shape}", row.get::<_, String>(0)) })
    }

    /// Where the slot begins. `None` if there is none or if the server has thrown away what it should have kept.
    fn slot(&mut self, slot: &str) -> Result<(Option<u64>, bool, String), String> {
        let sql = "SELECT confirmed_flush_lsn::text, coalesce(wal_status, ''), coalesce(to_jsonb(s) ->> 'conflicting', to_jsonb(s) ->> 'invalidation_reason') IN ('true', 'rows_removed', 'idle_timeout'),
              database = current_database() AND plugin = 'pgoutput'
            FROM pg_replication_slots s WHERE slot_name = $1";
        let Some(row) = self.0.query_opt(sql, &[&slot]).map_err(|e| message(&e))? else { return Ok((None, false, String::new())) };
        let (at, status, invalid, ours): (Option<String>, String, Option<bool>, Option<bool>) = (row.get(0), row.get(1), row.get(2), row.get(3));
        let good = status != "lost" && invalid != Some(true) && ours == Some(true);
        Ok((at.and_then(|a| place(&a)).filter(|_| good), true, status))
    }

    fn drop_slot(&mut self, slot: &str) -> Result<(), String> {
        patiently(|| self.0.execute("SELECT pg_drop_replication_slot($1)", &[&slot]).map(drop).map_err(told)).map_err(|e| e.1)
    }

    fn create_slot(&mut self, slot: &str) -> Result<(), String> {
        self.0.query_one("SELECT lsn::text FROM pg_create_logical_replication_slot($1, 'pgoutput')", &[&slot]).map(drop).map_err(|e| match e.code() {
            Some(&SqlState::INSUFFICIENT_PRIVILEGE) => format!("{}. Ein Verwalter der Datenbank führt dort aus: ALTER ROLE {} REPLICATION;", message(&e), self.one("quote_ident(current_user)").unwrap_or_default()),
            Some(&SqlState::LOCK_NOT_AVAILABLE) => BUSY.into(),
            _ => message(&e),
        })
    }
}

const BUSY: &str = "in der Datenbank läuft seit mehr als zwei Minuten eine Transaktion, die etwas ändert. Bevor Tabellen zum ersten Mal gelesen werden, muss sie zu Ende sein, sonst \
    könnten Zeilen fehlen. Versuch es danach noch einmal. Welche es ist, zeigt dort: SELECT pid, usename, xact_start, query FROM pg_stat_activity WHERE backend_xid IS NOT NULL ORDER BY xact_start";

impl PostgresLog {
    pub fn check(a: &Access, table: &str) -> Result<Logged, String> {
        let mut now = open(a)?;
        now.can_decode()?;
        let known = now.known(table, None)?;
        Ok(Logged { columns: known.columns, key: known.key.into_iter().map(|k| k.0).collect() })
    }

    pub fn end(a: &Access, slot: &str) -> Result<bool, String> {
        let mut now = open(a)?;
        let there = now.slot(slot)?.1;
        if there {
            now.drop_slot(slot)?;
        }
        Ok(there)
    }

    pub fn open(a: &Access, slot: &str, readers: Vec<Reader>, look: bool) -> Result<PostgresLog, String> {
        let mut now = open(a)?;
        now.can_decode()?;
        let start = now.one("pg_postmaster_start_time()")?;
        let readers = readers.into_iter().map(|r| {
            let known = now.known(&r.relation, Some(&r.columns));
            let position = r.from.as_ref().and_then(Position::read);
            (r, known, position)
        }).collect();
        let mut log = PostgresLog { access: a.clone(), now, slot: slot.into(), look, readers, start, found: None, still: None, warnings: Vec::new(), types: HashMap::new() };
        log.listen()?;
        Ok(log)
    }

    /// Let go of what is stored, and look at the rest.
    fn listen(&mut self) -> Result<(), String> {
        let (begin, there, status) = self.now.slot(&self.slot)?;
        // Another copy of the project or a restored one may have a position in a slot that is not ours or has gone on.
        let last = self.now.end()?;
        let mut others: Vec<String> = self.readers.iter().filter_map(|r| r.2.as_ref()).map(|p| p.slot.clone()).filter(|s| *s != self.slot).collect();
        others.sort();
        others.dedup();
        for other in others {
            if self.now.slot(&other)?.1 {
                self.warnings.push(format!("das Projekt ist eine Kopie oder kommt aus einer Sicherung, und die Datenbank hebt ihr Log noch für das frühere auf. Wird das nicht mehr \
                    gebraucht, führt ein Verwalter der Datenbank dort aus: SELECT pg_drop_replication_slot({}); Sonst läuft dort die Platte voll", text(&other)));
            }
        }
        for (_, _, position) in &mut self.readers {
            *position = position.take().filter(|p| p.slot == self.slot && p.at <= last && begin.is_some_and(|b| b <= p.at));
        }
        if let Some(begin) = begin {
            self.same_past(begin)?;
        }
        if let Some(begin) = begin {
            let places = || self.readers.iter().filter_map(|r| r.2.as_ref()).map(|p| p.at);
            let Some(stored) = places().min() else { return Ok(()) };
            let newest = places().max().unwrap_or(stored);
            if stored > begin && !self.look {
                let sql = format!("SELECT FROM pg_replication_slot_advance({}, {})", text(&self.slot), text(&show_place(stored)));
                patiently(|| self.now.0.query(&sql, &[]).map_err(told)).map_err(|e| e.1)?;
            }
            if status == "unreserved" {
                self.warnings.push("die Datenbank hebt ihr Log nicht mehr lange für JSSDB auf, weil es zu groß geworden ist (max_slot_wal_keep_size). Lade öfter, \
                    oder lass es dort größer werden. Sonst werden alle Tabellen noch einmal ganz gelesen".into());
            }
            match patiently(|| self.look_at_log(newest)) {
                Ok(found) => {
                    self.found = Some(found);
                    return Ok(());
                }
                // The publication is there now, but was not at some place in the log.
                Err((Some(SqlState::UNDEFINED_OBJECT), _)) => self.readers.iter_mut().for_each(|r| r.2 = None),
                Err((_, e)) => return Err(e),
            }
        }
        if self.look {
            return Ok(());
        }
        if there {
            self.now.drop_slot(&self.slot)?;
        }
        if !self.readers.iter().any(|r| r.1.is_ok()) {
            return Ok(());
        }
        self.now.create_slot(&self.slot)?;
        if self.now.one("current_setting('max_slot_wal_keep_size')")? == "-1" {
            self.warnings.push("von jetzt an hebt die Datenbank ihr Log auf, bis JSSDB es gelesen hat. Lädt JSSDB lange nicht, läuft dort die Platte voll. Ein Verwalter der Datenbank \
                begrenzt das mit: ALTER SYSTEM SET max_slot_wal_keep_size = '20GB'; SELECT pg_reload_conf();".into());
        }
        Ok(())
    }

    /// After a new start, forget the positions that come from a past which the server has lost, because it was set back.
    fn same_past(&mut self, begin: u64) -> Result<(), String> {
        for (_, _, position) in &mut self.readers {
            *position = position.take().filter(|p| p.start == self.start || begin >= p.since);
        }
        // What came before the slot was there when the slot was moved.
        let doubtful = |p: &Position| p.start != self.start && p.at > begin;
        let Some(until) = self.readers.iter().filter_map(|r| r.2.as_ref()).filter(|p| doubtful(p)).map(|p| p.at).max() else { return Ok(()) };
        let sql = format!("COPY (SELECT data FROM pg_logical_slot_peek_binary_changes({}, {}, NULL, 'proto_version', '1', 'publication_names', {})) TO STDOUT (FORMAT binary)",
            text(&self.slot), text(&show_place(until)), text(&ident(PUBLICATION)));
        let found = patiently(|| {
            let mut commits: Vec<Mark> = Vec::new();
            let mut rows = BinaryCopyOutIter::new(self.now.0.copy_out(&sql).map_err(told)?, &[Native::BYTEA]);
            while let Some(row) = rows.next().map_err(told)? {
                let mut m = Bytes(row.try_get(0).map_err(told)?);
                if m.byte().map_err(|e| (None, e))? == b'B' {
                    commits.push(mark(&mut m).map_err(|e| (None, e))?);
                }
            }
            Ok(commits)
        });
        let commits = match found {
            Ok(c) => c,
            Err((Some(SqlState::UNDEFINED_OBJECT), _)) => Vec::new(),
            Err((_, e)) => return Err(e),
        };
        for (_, _, position) in &mut self.readers {
            *position = position.take().filter(|p| !doubtful(p) || commits.iter().rfind(|c| c.0 < p.at) == p.mark.as_ref().filter(|m| m.0 >= begin));
        }
        Ok(())
    }

    /// Everything since the slot, or about `MOST` changes, but more if that does not lead beyond `newest`.
    fn look_at_log(&mut self, newest: u64) -> Result<Found, (Option<SqlState>, String)> {
        let plain = |e: String| (None, e);
        let end = self.now.one("pg_current_wal_flush_lsn()").and_then(|t| place(&t).ok_or(ODD.into())).map_err(plain)?;
        let ours: Vec<u32> = self.readers.iter().filter_map(|r| r.1.as_ref().ok()).map(|k| k.oid).collect();
        let mut most = MOST;
        loop {
            let sql = format!("COPY (SELECT data FROM pg_logical_slot_peek_binary_changes({}, {}, {most}, 'proto_version', '1', 'publication_names', {})) TO STDOUT (FORMAT binary)",
                text(&self.slot), text(&show_place(end)), text(&ident(PUBLICATION)));
            let (mut out, mut count, mut last) = (Found::default(), 0, 0);
            let (mut commit, mut time, mut id) = (0, 0, 0);
            let mut rows = BinaryCopyOutIter::new(self.now.0.copy_out(&sql).map_err(told)?, &[Native::BYTEA]);
            while let Some(row) = rows.next().map_err(told)? {
                count += 1;
                let whole: &[u8] = row.try_get(0).map_err(told)?;
                let mut m = Bytes(whole);
                match m.byte().map_err(plain)? {
                    b'B' => {
                        (commit, time, id) = mark(&mut m).map_err(plain)?;
                        out.mark = Some((commit, time, id));
                    }
                    b'C' => {
                        m.take(9).map_err(plain)?;
                        last = m.long().map_err(plain)?;
                    }
                    kind @ (b'R' | b'I' | b'U' | b'D') => {
                        if ours.contains(&m.int().map_err(plain)?) {
                            out.any |= kind != b'R';
                            out.kept.put(&Entry { commit, time, id, message: whole }).map_err(plain)?;
                        }
                    }
                    b'T' => {
                        let n = m.int().map_err(plain)?;
                        m.byte().map_err(plain)?;
                        for _ in 0..n {
                            let table = m.int().map_err(plain)?;
                            if ours.contains(&table) {
                                out.any = true;
                                out.emptied.push((table, commit, id));
                            }
                        }
                    }
                    // Origins, and types, whose numbers the tables have too.
                    _ => {}
                }
            }
            // If the last transaction reached the limit, nothing may come after it.
            out.more = count >= most && last < end;
            out.reached = if out.more { last } else { last.max(end) };
            if !out.more || out.reached > newest {
                return Ok(out);
            }
            most = most.saturating_mul(4);
        }
    }

    /// One moment for all tables that are read as a whole. Everything that had changed a table and was not done by the
    /// time it became ours must be done before, or nobody would ever tell of it.
    fn stand_still(&mut self) -> Result<&mut Still, String> {
        if self.still.is_none() {
            // In this order, so that a transaction is either before both or after the first.
            let from = self.now.end()?;
            // A number of our own, because the end of a snapshot is only that of the last transaction that is done. One with
            // a higher number may still wait for its commit, which is in the log before `from`, to reach a disk or a standby.
            let next: u64 = if self.look { 0 } else {
                self.now.0.batch_execute("BEGIN").map_err(|e| message(&e))?;
                let number = self.now.one("pg_current_xact_id()");
                self.now.0.batch_execute("ROLLBACK").map_err(|e| message(&e))?;
                number?.parse().map_err(|_| ODD)?
            };
            let begin = Instant::now();
            while !self.look && self.now.one("pg_snapshot_xmin(pg_current_snapshot())")?.parse::<u64>().map_err(|_| ODD)? <= next {
                if begin.elapsed() > PATIENCE {
                    return Err(BUSY.into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let mut connection = Postgres::connect(&self.access)?;
            let snapshot = connection.one("pg_current_snapshot()").and_then(|t| Snapshot::parse(&t).ok_or(ODD.into()))?;
            let until = self.now.end()?;
            self.still = Some(Still { connection, snapshot, from, until });
        }
        self.still.as_mut().ok_or_else(|| ODD.to_string())
    }

    /// The type below all domains.
    fn type_of(types: &mut HashMap<u32, Native>, now: &mut Postgres, oid: u32) -> Result<Native, String> {
        if let Some(t) = Native::from_oid(oid).or_else(|| types.get(&oid).cloned()) {
            return Ok(t);
        }
        let sql = "WITH RECURSIVE t AS (SELECT oid, typtype, typbasetype FROM pg_type WHERE oid = $1
            UNION ALL SELECT p.oid, p.typtype, p.typbasetype FROM t JOIN pg_type p ON p.oid = t.typbasetype WHERE t.typtype = 'd')
            SELECT oid FROM t WHERE typtype <> 'd'";
        let found = now.0.query_opt(sql, &[&oid]).map_err(|e| message(&e))?.and_then(|r| Native::from_oid(r.get(0)));
        let t = found.unwrap_or(Native::TEXT);
        types.insert(oid, t.clone());
        Ok(t)
    }

    /// What changed in a table since its position. Returns the rows for which something must be asked.
    fn changes(&mut self, at: usize, each: &mut dyn FnMut(Row) -> Result<(), String>) -> Result<(), String> {
        let (reader, Ok(known), Some(position)) = &self.readers[at] else { return Ok(()) };
        let Some(found) = &self.found else { return Ok(()) };
        let (now, types) = (&mut self.now, &mut self.types);
        let mut shape: Option<Shape> = None;
        let mut waiting: Vec<(Row, Vec<usize>, Vec<String>)> = Vec::new();
        found.kept.each(&mut |e| {
            let mut m = Bytes(e.message);
            let kind = m.byte()?;
            if m.int()? != known.oid {
                return Ok(());
            }
            if kind == b'R' {
                shape = Some(read_shape(&mut m, reader, known, &mut |oid| PostgresLog::type_of(types, now, oid))?);
                return Ok(());
            }
            if position.has(e.commit, e.id) {
                return Ok(());
            }
            let shape = shape.as_ref().ok_or(ODD)?;
            let places = shape.places.iter().zip(&reader.columns).map(|(p, c)| p.ok_or_else(|| {
                format!("die Spalte \"{c}\" hieß im Log von {} einmal anders oder fehlte dort. Lies die Tabelle neu: jssdb app ausfuehren PROJEKT --tabelle {}", known.name, reader.table)
            })).collect::<Result<Vec<_>, _>>()?;
            let (mut old, mut new) = (None, None);
            while !m.0.is_empty() {
                match m.byte()? {
                    b'K' => old = Some((false, m.cells()?)),
                    b'O' => old = Some((true, m.cells()?)),
                    b'N' => new = Some(m.cells()?),
                    _ => return Err(ODD.into()),
                }
            }
            let cell = |cells: &[Cell], p: usize| match cells.get(p) {
                Some(Cell::Text(t)) => Ok(Some(plain((*t).into(), &shape.types[p]))),
                Some(Cell::Null | Cell::Same) => Ok(None),
                None => Err(ODD.to_string()),
            };
            let row = |cells: &[Cell], gone: bool| {
                let values = places.iter().map(|p| cell(cells, *p)).collect::<Result<_, _>>()?;
                Ok::<_, String>(Row { time: Some(e.time), gone, values })
            };
            if let (Some((true, old)), Some(new)) = (&mut old, &mut new) {
                old.iter().zip(new.iter_mut()).filter(|(_, n)| **n == Cell::Same).for_each(|(o, n)| *n = *o);
                // The whole old row is there, so nobody needs to hear of an update of other columns.
                if places.iter().all(|p| old.get(*p) == new.get(*p)) {
                    return Ok(());
                }
            }
            let before = match (kind, &old, &new) {
                (b'I', None, Some(_)) | (b'U', None, Some(_)) => None,
                (b'U', Some((true, old)), Some(_)) | (b'D', Some((_, old)), None) => Some(old),
                // Only if something in the key has changed, or if a long value is part of it.
                (b'U', Some((false, old)), Some(new)) => Some(old).filter(|o| shape.keys.iter().any(|k| new[*k] != Cell::Same && o[*k] != new[*k])),
                _ => return Err(ODD.into()),
            };
            if let Some(old) = before {
                waiting.push((row(old, true)?, Vec::new(), Vec::new()));
            }
            if let Some(new) = &new {
                let missing: Vec<usize> = (0..places.len()).filter(|i| new[places[*i]] == Cell::Same).collect();
                let key = if missing.is_empty() { Vec::new() } else { shape.keys.iter().map(|k| cell(new, *k).map(Option::unwrap_or_default)).collect::<Result<_, _>>()? };
                waiting.push((row(new, false)?, missing, key));
            }
            if waiting.len() >= AT_ONCE { complete(now, reader, known, &mut waiting, each) } else { Ok(()) }
        })?;
        complete(now, reader, known, &mut waiting, each)
    }
}

/// What the beginning of a transaction says about its commit.
fn mark(m: &mut Bytes) -> Result<Mark, String> {
    Ok((m.long()?, m.long()? as i64 + EPOCH, m.int()?))
}

fn read_shape(m: &mut Bytes, reader: &Reader, known: &Known, type_of: &mut dyn FnMut(u32) -> Result<Native, String>) -> Result<Shape, String> {
    m.text()?;
    m.text()?;
    m.byte()?;
    let (mut names, mut types) = (Vec::new(), Vec::new());
    for _ in 0..m.short()? {
        m.byte()?;
        names.push(m.text()?);
        types.push(type_of(m.int()?)?);
        m.int()?;
    }
    let find = |n: &String| names.iter().position(|o| o == n);
    let keys = known.key.iter().filter_map(|k| find(&k.0)).collect();
    Ok(Shape { places: reader.columns.iter().map(find).collect(), keys, types })
}

/// Pass on rows in which long values are missing that did not change. They are asked for now. If such a value has changed
/// in the meantime or the row is gone, the log says so later and that is what counts in the end.
fn complete(now: &mut Postgres, reader: &Reader, known: &Known, waiting: &mut Vec<(Row, Vec<usize>, Vec<String>)>, each: &mut dyn FnMut(Row) -> Result<(), String>) -> Result<(), String> {
    let mut wanted: Vec<usize> = waiting.iter().flat_map(|w| w.1.iter().copied()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let rows: Vec<usize> = (0..waiting.len()).filter(|r| !waiting[*r].1.is_empty()).collect();
    for some in rows.chunks(1000) {
        let keys: Vec<String> = some.iter().map(|r| {
            let key = waiting[*r].2.iter().zip(&known.key).map(|(v, (_, ty))| format!(", {}::{ty}", text(v)));
            format!("({r}{})", key.collect::<String>())
        }).collect();
        let names = |p: &str| (0..known.key.len()).map(|i| format!(", {p}{i}")).collect::<String>();
        let same: Vec<String> = known.key.iter().enumerate().map(|(i, (k, _))| format!("t.{} = v.k{i}", ident(k))).collect();
        let cells: String = wanted.iter().map(|c| format!(", t.{} AS c{c}", ident(&reader.columns[*c]))).collect();
        let sql = format!("SELECT v.n{cells} FROM (VALUES {}) v(n{}) JOIN {} t ON {}", keys.join(", "), names("k"), known.name, same.join(" AND "));
        let columns: Vec<String> = std::iter::once("n".to_string()).chain(wanted.iter().map(|c| format!("c{c}"))).collect();
        now.read(&sql, &columns.iter().map(String::as_str).collect::<Vec<_>>(), None, None, &mut |mut found| {
            let Some(Ok(n)) = found.first().and_then(Option::as_deref).map(str::parse::<usize>) else { return };
            let (row, missing, _) = &mut waiting[n];
            for c in missing.iter() {
                if let Ok(i) = wanted.binary_search(c) {
                    row.values[*c] = found[i + 1].take();
                }
            }
        })?;
    }
    waiting.drain(..).try_for_each(|w| each(w.0))
}

impl Log for PostgresLog {
    fn read(&mut self, table: &str, anew: bool, each: &mut dyn FnMut(Row) -> Result<(), String>) -> Result<Heard, String> {
        let at = self.readers.iter().position(|r| r.0.table == table).ok_or(ODD)?;
        let (reader, known, position) = &self.readers[at];
        let known = known.as_ref().map_err(Clone::clone)?;
        let (stamp, name) = (known.stamp.clone(), known.name.clone());
        let mut heard = Heard { warnings: std::mem::take(&mut self.warnings), ..Heard::default() };
        let emptied = |p: &Position| self.found.iter().flat_map(|f| &f.emptied).any(|(t, commit, id)| *t == known.oid && !p.has(*commit, *id));
        let missed = "in der Datenbank ist das Log seit dem letzten Lauf nicht mehr vollständig da, deshalb wurde alles neu gelesen";
        match (position, &self.found) {
            _ if anew => {}
            (Some(p), _) if p.stamp != stamp => heard.why = format!("{name} oder die Freigabe dafür wurde in der Datenbank geändert oder neu angelegt, deshalb wurde alles neu gelesen"),
            (Some(p), Some(_)) if emptied(p) => heard.why = "die Tabelle wurde in der Datenbank geleert (TRUNCATE), deshalb wurde alles neu gelesen".into(),
            (Some(p), Some(found)) => {
                let (reached, more, any) = (found.reached, found.more, found.any);
                // A table that is further than this look keeps its own.
                let mark = if reached > p.at { found.mark.or(p.mark) } else { p.mark };
                let next = Position { at: p.at.max(reached), mark, start: self.start.clone(), ..p.clone() };
                // What is stored without need would fill our own log.
                let next = if any || next.at - p.at >= IDLE { next } else { p.clone() };
                heard.positions = next.write();
                heard.more = more;
                self.changes(at, each)?;
                return Ok(heard);
            }
            _ if reader.from.is_some() => heard.why = missed.into(),
            _ => {}
        }

        let columns = reader.columns.clone();
        let (slot, start) = (self.slot.clone(), self.start.clone());
        let still = self.stand_still()?;
        let time = crate::runs::now();
        let mut failed = None;
        still.connection.read(&format!("SELECT * FROM {name}"), &columns.iter().map(String::as_str).collect::<Vec<_>>(), None, None, &mut |values| {
            if failed.is_none() {
                failed = each(Row { time: Some(time), gone: false, values }).err();
            }
        })?;
        if let Some(e) = failed {
            return Err(e);
        }
        heard.whole = true;
        heard.positions = Position { slot, at: still.from, since: still.from, mark: None, start, stamp, still: Some((still.snapshot.clone(), still.until)) }.write();
        Ok(heard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_tells_what_it_saw() {
        let s = Snapshot::parse("10:20:10,14").unwrap();
        assert_eq!(s.show(), "10:20:10,14");
        assert_eq!([9, 10, 11, 14, 19, 20, 21].map(|i| s.saw(i)), [true, false, true, false, true, false, false]);
        // After more than four billion transactions, where the lower half begins again.
        let s = Snapshot { least: (1 << 32) + 2, next: (1 << 32) + 5, running: vec![(1 << 32) + 2] };
        assert_eq!([u32::MAX, 0, 2, 3, 5].map(|i| s.saw(i)), [true, true, false, true, false]);
        assert!(Snapshot::parse("1:2").is_none());
    }

    #[test]
    fn positions_are_read_as_written() {
        let still = Some((Snapshot::parse("7:9:7").unwrap(), 0x2_0000_0010));
        let p = Position { slot: "jssdb_x".into(), at: 0x1_0000_00ff, since: 0xff, mark: Some((0xfe, -3, 7)), start: "2027-01-02 10:00:00+00".into(), stamp: "1 2".into(), still };
        assert_eq!(p.write()["stelle"], "1/FF");
        assert_eq!(Position::read(&p.write()), Some(p.clone()));
        assert!(p.has(0xff, 7) && p.has(0x1_0000_00ff, 8) && !p.has(0x1_0000_00ff, 7) && !p.has(0x2_0000_0010, 8));
        // Nothing before is asked for any more.
        let later = Position { at: 0x2_0000_0010, ..p };
        assert_eq!(Position::read(&later.write()).unwrap().still, None);
    }

    #[test]
    fn what_has_no_room_comes_back_in_order() {
        let mut k = Kept::default();
        let message = |i: u32| vec![i as u8; 1000 + i as usize % 3000];
        for i in 0..20_000u32 {
            k.put(&Entry { commit: u64::from(i), time: -i64::from(i), id: i, message: &message(i) }).unwrap();
        }
        assert!(k.file.is_some());
        let mut n = 0;
        k.each(&mut |e| {
            assert!((e.commit, e.time, e.id) == (u64::from(n), -i64::from(n), n) && e.message == message(n));
            n += 1;
            Ok(())
        }).unwrap();
        assert_eq!(n, 20_000);
    }
}
