//! Changes from the log of SQL Server. A job of the server reads its log and writes the changes of chosen tables into
//! tables of their own (change data capture), where they stay for some days. Here they are only read: nothing in the
//! source changes, and it keeps nothing longer because of us.
//!
//! A table begins with a position from before it is read. What has changed since then comes again with the next run, even
//! if the rows already have it. That does no harm, because each change says how the whole row is afterwards, as long as
//! the changes are taken at least up to the end of the first reading. So until the server has got that far, none are.

use super::{Odbc, Product, message, parts, plain};
use crate::connect::{Access, Connection};
use crate::log::{Heard, Log, Logged, Reader, Row};
use crate::stream::Positions;
use std::time::Duration;

/// About so many changes of a table are taken by one run.
const MOST: usize = 500_000;
/// A position alone is stored only if it is older than so many minutes.
const IDLE: i64 = 10;
/// The server notes every five minutes that nothing has happened. So many minutes without a word mean that it has stopped.
const SILENT: i64 = 60;
/// As long as a run waits for the server to begin with a table.
const BEGIN_SECONDS: u32 = 30;
const ODD: &str = "die Datenbank antwortet anders als erwartet";

/// A place in the log: 20 hexadecimal digits, so that their order is that of the texts.
type Place = String;

#[derive(Clone, Debug, PartialEq)]
struct Position {
    /// Everything up to here is stored.
    at: Place,
    /// Which table of which database this is about. Another one after a backup was restored.
    stamp: String,
    /// Changes count only once the log is known up to this time of the server.
    until: Option<String>,
}

impl Position {
    fn read(p: &Positions) -> Option<Position> {
        let at = p.get("stelle").filter(|a| is_place(a))?.clone();
        Some(Position { at, stamp: p.get("stempel")?.clone(), until: p.get("bis").cloned() })
    }

    fn write(self) -> Positions {
        let all = [("stelle", Some(self.at)), ("stempel", Some(self.stamp)), ("bis", self.until)];
        all.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))).collect()
    }
}

fn is_place(text: &str) -> bool {
    text.len() == 20 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One recording of a table. There can be two, so that a new column can be added without a gap.
#[derive(Clone)]
struct Recording {
    name: String,
    /// The first place from which it is complete. `None` if the server has not begun yet.
    begin: Option<Place>,
    columns: Vec<String>,
    computed: Vec<String>,
    key: Vec<String>,
}

struct Known {
    /// With its schema, in brackets.
    name: String,
    stamp: String,
    recordings: Vec<Recording>,
}

/// For reading whole tables, all as of one moment if the database allows it.
struct Still {
    connection: Odbc,
    /// A place from before it was opened.
    place: Place,
    /// The beginning of each recording that had begun before it was opened. What changes in any other table in between
    /// would be neither seen nor recorded.
    begun: Vec<Option<Place>>,
}

pub struct SqlServerLog {
    access: Access,
    now: Odbc,
    readers: Vec<(Reader, Result<Known, String>)>,
    /// The server has read its log up to here.
    end: Place,
    still: Option<Still>,
    /// What to add to a time of the server, in microseconds.
    to_utc: i64,
    warnings: Vec<String>,
}

fn text(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

fn ident(s: &str) -> String {
    format!("[{}]", s.replace(']', "]]"))
}

fn open(a: &Access) -> Result<Odbc, String> {
    let now = Odbc::open(a)?;
    if now.product != Product::SqlServer {
        return Err(crate::log::UNKNOWN.into());
    }
    now.connection.execute("SET LOCK_TIMEOUT 60000").map_err(message)?;
    Ok(now)
}

impl Odbc {
    fn rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        let mut out = Vec::new();
        self.connection.query(sql, super::QUERY_SECONDS, 0).and_then(|s| s.read(usize::MAX, &mut |r| out.push(r))).map_err(message)?;
        Ok(out)
    }

    /// The only value of the only row.
    fn one(&self, sql: &str) -> Result<Option<String>, String> {
        Ok(self.rows(&format!("SELECT {sql}"))?.into_iter().next().and_then(|r| r.into_iter().next()).flatten())
    }

    /// Whether the server makes its changes known, and to this user.
    fn can_record(&self) -> Result<(), String> {
        // In the cloud of Microsoft the number of the version says nothing.
        let old = "CASE WHEN SERVERPROPERTY('EngineEdition') IN (5, 8) THEN 0 WHEN CONVERT(int, SERVERPROPERTY('ProductMajorVersion')) >= 13 THEN 0 ELSE 1 END";
        if self.one(old)?.as_deref() != Some("0") {
            return Err("Änderungen aus dem Log gibt es erst ab SQL Server 2016".into());
        }
        if self.one("CONVERT(int, is_cdc_enabled) FROM sys.databases WHERE database_id = DB_ID()")?.as_deref() != Some("1") {
            let name = self.one("DB_NAME()")?.unwrap_or_default();
            return Err(format!("die Datenbank {name} zeichnet keine Änderungen auf (Change Data Capture). Ein Verwalter der Datenbank führt dort aus: EXEC sys.sp_cdc_enable_db; \
                Außerdem muss der Dienst 'SQL Server Agent' laufen"));
        }
        if self.one("HAS_PERMS_BY_NAME('cdc', 'SCHEMA', 'SELECT')")?.as_deref() != Some("1") {
            let user = self.one("USER_NAME()")?.unwrap_or_default();
            return Err(format!("der Nutzer darf die aufgezeichneten Änderungen nicht lesen. Ein Verwalter der Datenbank führt dort aus: GRANT SELECT ON SCHEMA::cdc TO {};", ident(&user)));
        }
        Ok(())
    }

    fn known(&self, table: &str, columns: &[String]) -> Result<Known, String> {
        let there: Vec<String> = parts(table).iter().map(|p| ident(p)).collect();
        let sql = format!("SELECT object_id, SCHEMA_NAME(schema_id), name, RTRIM(type) FROM sys.objects WHERE object_id = OBJECT_ID({})", text(&there.join(".")));
        let row: Vec<String> = self.rows(&sql)?.into_iter().next().unwrap_or_default().into_iter().map(Option::unwrap_or_default).collect();
        let [id, schema, short, kind] = &row[..] else {
            return Err(format!("die Tabelle {table} gibt es dort nicht, oder der Nutzer darf sie nicht lesen"));
        };
        let name = format!("{}.{}", ident(schema), ident(short));
        if kind != "U" {
            return Err(format!("{name} ist keine Tabelle, sondern etwa eine View. Aufgezeichnet werden nur Tabellen. Nimm 'abfrage'"));
        }
        let all = format!("SELECT object_id, capture_instance, CONVERT(varchar(20), start_lsn, 2) FROM cdc.change_tables \
            WHERE source_object_id = {id} AND ISNULL(has_drop_pending, 0) = 0 ORDER BY create_date DESC");
        let mut recordings = Vec::new();
        for r in self.rows(&all)? {
            let [Some(of), Some(name), begin] = &r[..] else { return Err(ODD.into()) };
            let (mut columns, mut computed) = (Vec::new(), Vec::new());
            for c in self.rows(&format!("SELECT column_name, CONVERT(int, is_computed) FROM cdc.captured_columns WHERE object_id = {of} ORDER BY column_ordinal"))? {
                let [Some(column), is_computed] = &c[..] else { return Err(ODD.into()) };
                if is_computed.as_deref() == Some("1") { &mut computed } else { &mut columns }.push(column.clone());
            }
            let key = self.rows(&format!("SELECT column_name FROM cdc.index_columns WHERE object_id = {of} ORDER BY index_ordinal"))?;
            let key = key.into_iter().filter_map(|k| k.into_iter().next().flatten()).collect();
            recordings.push(Recording { name: name.clone(), begin: begin.clone(), columns, computed, key });
        }
        if recordings.is_empty() {
            let long = "CASE WHEN EXISTS (SELECT 1 FROM sys.columns WHERE object_id = {id} AND (max_length = -1 OR TYPE_NAME(system_type_id) IN ('text', 'ntext', 'image'))) \
                THEN CONVERT(varchar(20), value_in_use) END FROM sys.configurations WHERE name = 'max text repl size (B)'".replace("{id}", id);
            let long = match self.one(&long)? {
                Some(most) if most != "-1" => format!(" Die Tabelle hat Spalten für lange Texte oder Dateien. Danach scheitert dort jede Änderung mit mehr als {most} Bytes in einer \
                    solchen Spalte, wenn vorher nicht auch das ausgeführt wird: EXEC sp_configure 'max text repl size', -1; RECONFIGURE;"),
                _ => String::new(),
            };
            return Err(format!("Änderungen von {name} werden dort nicht aufgezeichnet. Ein Verwalter der Datenbank führt dort aus: {}{long}", enable(schema, short)));
        }
        let fork = self.one("CONVERT(varchar(36), recovery_fork_guid) FROM sys.database_recovery_status WHERE database_id = DB_ID()")?.unwrap_or_default();
        // Another type for a column changes values, and nothing is recorded about that.
        let sql = format!("SELECT name, CONCAT(column_id, ':', system_type_id, ':', max_length, ':', precision, ':', scale) FROM sys.columns WHERE object_id = {id} ORDER BY column_id");
        let used = self.rows(&sql)?.into_iter().filter(|r| r[0].as_ref().is_some_and(|n| columns.contains(n))).filter_map(|mut r| r.pop().flatten());
        let shape = crate::build::checksum(used.collect::<Vec<_>>().join(" ").as_bytes());
        Ok(Known { name, stamp: format!("{fork} {id} {shape}"), recordings })
    }
}

fn enable(schema: &str, table: &str) -> String {
    format!("EXEC sys.sp_cdc_enable_table @source_schema = {}, @source_name = {}, @role_name = NULL;", text(schema), text(table))
}

impl Known {
    /// Those that have all of these columns.
    fn with(&self, columns: &[String]) -> Result<Vec<&Recording>, String> {
        let fit: Vec<&Recording> = self.recordings.iter().filter(|r| columns.iter().all(|c| r.columns.contains(c))).collect();
        if !fit.is_empty() {
            return Ok(fit);
        }
        let (name, newest) = (&self.name, &self.recordings[0]);
        let missing = columns.iter().find(|c| !newest.columns.contains(c)).map_or("", String::as_str);
        if newest.computed.iter().any(|c| c == missing) {
            return Err(format!("die Spalte \"{missing}\" von {name} rechnet die Datenbank selbst aus, deshalb wird sie nicht aufgezeichnet. Rechne sie in der Umrechnung aus"));
        }
        let names = newest.columns.iter().map(String::as_str);
        Err(format!("die Spalte \"{missing}\" von {name} wird dort nicht aufgezeichnet{} Aufgezeichnet werden: {}. Ist sie in der Tabelle neu, legt ein Verwalter der Datenbank \
            mit sys.sp_cdc_enable_table und einem neuen Namen für @capture_instance eine zweite Aufzeichnung an. Danach wird die Tabelle einmal ganz gelesen",
            crate::model::hint(missing, names), newest.columns.join(", ")))
    }

    /// The one that has everything since this place.
    fn since(&self, columns: &[String], at: &Place) -> Result<Option<Recording>, String> {
        Ok(self.with(columns)?.into_iter().find(|r| r.begin.as_ref().is_some_and(|b| b <= at)).cloned())
    }
}

impl SqlServerLog {
    pub fn check(a: &Access, table: &str) -> Result<Logged, String> {
        let now = open(a)?;
        now.can_record()?;
        let newest = now.known(table, &[])?.recordings.swap_remove(0);
        Ok(Logged { columns: newest.columns, key: newest.key })
    }

    pub fn open(a: &Access, readers: Vec<Reader>) -> Result<SqlServerLog, String> {
        let now = open(a)?;
        now.can_record()?;
        let readers = readers.into_iter().map(|r| {
            let known = now.known(&r.relation, &r.columns);
            (r, known)
        }).collect();
        let end = now.one("CONVERT(varchar(20), sys.fn_cdc_get_max_lsn(), 2)")?.unwrap_or_else(|| "0".repeat(20));
        let ahead = now.one("DATEDIFF(minute, GETUTCDATE(), GETDATE())")?.and_then(|m| m.parse::<i64>().ok()).ok_or(ODD)?;
        let silent = now.one("DATEDIFF(minute, MAX(tran_end_time), GETDATE()) FROM cdc.lsn_time_mapping")?.and_then(|m| m.parse::<i64>().ok());
        let mut warnings = Vec::new();
        if let Some(minutes) = silent.filter(|m| *m >= SILENT) {
            warnings.push(format!("die Datenbank hat seit {} Stunden keine Änderungen mehr aufgezeichnet. Wahrscheinlich steht dort der SQL Server Agent oder der Auftrag 'cdc...capture'. \
                Bis er wieder läuft, kommt hier nichts an, und das Log der Datenbank wächst", minutes / 60));
        }
        Ok(SqlServerLog { access: a.clone(), now, readers, end, still: None, to_utc: -ahead * 60_000_000, warnings })
    }

    /// What changed in a table since a position, and the position after it.
    fn changes(&mut self, at: usize, from: Position, r: &Recording, heard: &mut Heard, each: &mut dyn FnMut(Row) -> Result<(), String>) -> Result<(), String> {
        let (reader, now) = (&self.readers[at].0, &self.now);
        heard.positions = from.clone().write();
        // A new recording can begin a little after the last place that the server knows of.
        if from.at > self.end {
            return Ok(());
        }
        // What is in the log twice must not lead back behind what the first reading has seen.
        let least = match &from.until {
            None => from.at.clone(),
            Some(until) => {
                let sql = format!("CONVERT(varchar(20), MIN(start_lsn), 2) FROM cdc.lsn_time_mapping WHERE start_lsn <= 0x{} AND tran_end_time >= {}", self.end, text(until));
                match now.one(&sql)? {
                    Some(least) => least.max(from.at.clone()),
                    None => return Ok(()),
                }
            }
        };
        let table = format!("cdc.{}", ident(&format!("{}_CT", r.name)));
        let between = |a: &str, b: &str| format!("FROM {table} c WHERE c.__$start_lsn > 0x{a} AND c.__$start_lsn <= 0x{b}");
        let sql = format!("SELECT COUNT(*), CONVERT(varchar(20), MAX(l), 2) FROM (SELECT TOP {MOST} c.__$start_lsn l {} ORDER BY c.__$start_lsn) q", between(&from.at, &self.end));
        let (count, last) = match now.rows(&sql)?.into_iter().next().as_deref() {
            Some([Some(n), last]) => (n.parse::<usize>().map_err(|_| ODD)?, last.clone()),
            _ => return Err(ODD.into()),
        };
        // Only whole transactions.
        let to = last.filter(|_| count >= MOST).map_or(self.end.clone(), |l| l.max(least));
        heard.more = to < self.end && now.one(&format!("TOP 1 1 {}", between(&to, &self.end)))?.is_some();

        if count > 0 {
            // Servers without the newest corrections do not number the commands of a transaction.
            let numbered = now.one(&format!("COL_LENGTH({}, '__$command_id')", text(&table)))?.is_some();
            let names: String = reader.columns.iter().chain(&r.key).map(|c| format!(", c.{}", ident(c))).collect();
            let sql = format!("SELECT c.__$operation, DATEDIFF_BIG(microsecond, '19700101', (SELECT m.tran_end_time FROM cdc.lsn_time_mapping m WHERE m.start_lsn = c.__$start_lsn)){names} {} \
                ORDER BY c.__$start_lsn, {}c.__$seqval, c.__$operation", between(&from.at, &to), if numbered { "c.__$command_id, " } else { "" });
            let s = now.connection.query(&sql, super::QUERY_SECONDS, 0).map_err(message)?;
            let types = s.describe().map_err(message)?;
            let (width, to_utc) = (reader.columns.len(), self.to_utc);
            let mut before: Option<Vec<Option<String>>> = None;
            let mut one = |r: Vec<Option<String>>| -> Result<(), String> {
                let mut cells = r.into_iter().zip(&types).map(|(v, c)| v.map(|v| plain(v, c)));
                let operation = cells.next().flatten().unwrap_or_default();
                let time = cells.next().flatten().and_then(|t| t.parse::<i64>().ok()).map(|t| t + to_utc);
                let values: Vec<_> = cells.collect();
                let row = |mut values: Vec<Option<String>>, gone| {
                    values.truncate(width);
                    Row { time, gone, values }
                };
                match operation.as_str() {
                    "1" => each(row(values, true)),
                    "2" => each(row(values, false)),
                    "3" => {
                        before = Some(values);
                        Ok(())
                    }
                    "4" => {
                        // Without a key nobody could tell which row it was.
                        if let Some(old) = before.take() && (old.len() == width || old[width..] != values[width..]) {
                            each(row(old, true))?;
                        }
                        each(row(values, false))
                    }
                    _ => Err(ODD.into()),
                }
            };
            let mut failed = None;
            s.read(usize::MAX, &mut |r| {
                if failed.is_none() {
                    failed = one(r).err();
                }
            }).map_err(message)?;
            if let Some(e) = failed {
                return Err(e);
            }
        }
        // The server may have thrown away old changes while they were read here.
        let begin = now.one(&format!("CONVERT(varchar(20), start_lsn, 2) FROM cdc.change_tables WHERE capture_instance = {}", text(&r.name)))?;
        if begin.is_none_or(|b| b > from.at) {
            return Err("die Datenbank hat ältere Änderungen weggeräumt, während sie gelesen wurden. Der nächste Lauf liest die Tabelle ganz".into());
        }
        let time = |at: &str| format!("(SELECT tran_end_time FROM cdc.lsn_time_mapping WHERE start_lsn = 0x{at})");
        let idle = count == 0 && from.until.is_none()
            && now.one(&format!("DATEDIFF(minute, {}, {})", time(&from.at), time(&to)))?.and_then(|m| m.parse::<i64>().ok()).is_some_and(|m| m < IDLE);
        if !idle {
            heard.positions = Position { at: to, until: None, ..from }.write();
        }
        Ok(())
    }

    /// Where the recording of a table begins, if it has begun.
    fn begun(&self, at: usize) -> Result<Option<Place>, String> {
        let reader = &self.readers[at].0;
        let all = self.now.known(&reader.relation, &reader.columns)?;
        Ok(all.with(&reader.columns)?.into_iter().filter_map(|r| r.begin.clone()).min())
    }

    /// A connection for reading a whole table whose recording had begun before, and where the changes begin that count
    /// afterwards.
    fn stand_still(&mut self, at: usize) -> Result<(&mut Odbc, Place), String> {
        if !self.still.as_ref().is_some_and(|s| s.begun[at].is_some()) {
            for second in 0.. {
                if self.begun(at)?.is_some() {
                    break;
                }
                if second == BEGIN_SECONDS {
                    return Err(format!("die Datenbank hat noch nicht angefangen, Änderungen von {} aufzuzeichnen. Wahrscheinlich läuft dort der Dienst 'SQL Server Agent' nicht. \
                        Ein Verwalter der Datenbank startet ihn", self.readers[at].0.relation));
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            // What is wrong with another table is told when its turn comes.
            let begun = (0..self.readers.len()).map(|i| self.begun(i).ok().flatten()).collect();
            // A change is in the log a little before everybody sees it.
            let place = self.now.one("CONVERT(varchar(20), MAX(start_lsn), 2) FROM cdc.lsn_time_mapping WHERE tran_end_time < DATEADD(second, -10, GETDATE())")?;
            self.still = Some(Still { connection: Odbc::connect(&self.access)?, place: place.unwrap_or_default(), begun });
        }
        let still = self.still.as_mut().ok_or(ODD)?;
        let begin = still.begun[at].clone().ok_or(ODD)?;
        Ok((&mut still.connection, begin.max(still.place.clone())))
    }
}

impl Log for SqlServerLog {
    fn read(&mut self, table: &str, anew: bool, each: &mut dyn FnMut(Row) -> Result<(), String>) -> Result<Heard, String> {
        let at = self.readers.iter().position(|r| r.0.table == table).ok_or(ODD)?;
        let (reader, known) = &self.readers[at];
        let known = known.as_ref().map_err(Clone::clone)?;
        known.with(&reader.columns)?;
        let mut heard = Heard { warnings: std::mem::take(&mut self.warnings), ..Heard::default() };
        let position = reader.from.as_ref().and_then(Position::read);
        match position {
            _ if anew => {}
            // If the server does not say which restored state this is, only an earlier end of the log tells.
            Some(p) if p.stamp != known.stamp || p.at > self.end && p.stamp.starts_with(' ') => {
                heard.why = format!("{} oder die ganze Datenbank wurde geändert, neu angelegt oder aus einer Sicherung geholt, deshalb wurde alles neu gelesen", known.name);
            }
            Some(p) => match known.since(&reader.columns, &p.at)? {
                Some(r) => {
                    self.changes(at, p, &r, &mut heard, each)?;
                    return Ok(heard);
                }
                None => heard.why = "in der Datenbank sind die Änderungen seit dem letzten Lauf nicht mehr vollständig da, deshalb wurde alles neu gelesen".into(),
            },
            None if reader.from.is_some() => heard.why = "die Stelle im Log ist unlesbar, deshalb wurde alles neu gelesen".into(),
            None => {}
        }

        let (name, stamp, columns) = (known.name.clone(), known.stamp.clone(), reader.columns.clone());
        let (still, from) = self.stand_still(at)?;
        let time = crate::runs::now();
        let mut failed = None;
        still.read(&format!("SELECT * FROM {name}"), &columns.iter().map(String::as_str).collect::<Vec<_>>(), None, None, &mut |values| {
            if failed.is_none() {
                failed = each(Row { time: Some(time), gone: false, values }).err();
            }
        })?;
        if let Some(e) = failed {
            return Err(e);
        }
        heard.whole = true;
        let until = self.now.one("CONVERT(varchar(23), GETDATE(), 126)")?;
        heard.positions = Position { at: from, stamp, until }.write();
        Ok(heard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_are_read_as_written() {
        let p = Position { at: "0000002B000007480026".into(), stamp: "x 12".into(), until: Some("2027-01-02T02:35:16.877".into()) };
        assert_eq!(Position::read(&p.clone().write()), Some(p.clone()));
        let p = Position { until: None, ..p };
        assert_eq!(Position::read(&p.clone().write()), Some(p.clone()));
        // It becomes part of a query.
        assert_eq!(Position::read(&Position { at: "0000002B0000074800 6".into(), ..p }.write()), None);
    }

    #[test]
    fn the_recording_with_all_changes_is_taken() {
        let r = |name: &str, begin: Option<&str>, columns: &[&str]| Recording {
            name: name.into(), begin: begin.map(Into::into), columns: columns.iter().map(|c| c.to_string()).collect(), computed: vec!["s".into()], key: Vec::new() };
        let k = Known { name: "[dbo].[t]".into(), stamp: String::new(), recordings: vec![r("new", Some("5"), &["a", "b"]), r("old", Some("2"), &["a"])] };
        let name = |columns: &[&str], at: &str| k.since(&columns.iter().map(|c| c.to_string()).collect::<Vec<_>>(), &at.into()).map(|r| r.map(|r| r.name));
        assert_eq!(name(&["a"], "3"), Ok(Some("old".into())));
        assert_eq!(name(&["a"], "5"), Ok(Some("new".into())));
        assert_eq!(name(&["a", "b"], "3"), Ok(None));
        assert!(name(&["c"], "3").unwrap_err().contains("wird dort nicht aufgezeichnet"));
        assert!(name(&["s"], "3").unwrap_err().contains("rechnet die Datenbank selbst aus"));
    }
}
