//! The PostgreSQL protocol, so that its drivers and tools can be used: `docs/postgres.md`. What a statement does is
//! decided where it is for the server's own protocol; this only translates.

mod catalog;
mod command;
mod settings;
mod types;
mod wire;

use crate::{Answer, Failure, Registration, Shared, discard, linger, run_plan, stopped};
use crate::session::{Session, State};
use command::{Command, classify, split};
use jssdb_execution::{Backend, QueryResult, VectorOptions};
use jssdb_jqir::{Catalog, validate};
use jssdb_sql::{Environment, ONE_ROW, ParamType, Query, Statement};
use jssdb_types::{Cancel, DataType, Field, Schema, Value, View};
use settings::Settings;
use std::cell::Cell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, BufWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use wire::{Fields, Message, Problem, Reader, Reply, Res, fail, send_problem};

/// Connections beyond the limit that are let in to be told so, or to cancel a statement.
const EXTRA: usize = 8;
/// Prepared statements and portals of a connection. Drivers keep some hundred at most.
const MAX_NAMES: usize = 10_000;

const SSL: i32 = 80_877_103;
const GSS: i32 = 80_877_104;
const CANCEL: i32 = 80_877_102;

/// The connections by their numbers.
#[derive(Default)]
pub struct Sessions(Mutex<List>);

#[derive(Default)]
struct List {
    last: i32,
    open: HashMap<i32, Stoppable>,
}

struct Stoppable {
    /// What a client must know to stop the statement.
    secret: i32,
    running: Option<Cancel>,
}

impl Sessions {
    fn list(&self) -> MutexGuard<'_, List> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// The number of a new connection and its secret.
    fn add(&self) -> (i32, i32) {
        // The standard library seeds this with random numbers of the operating system.
        let secret = RandomState::new().build_hasher().finish() as i32;
        let mut list = self.list();
        loop {
            list.last = list.last.checked_add(1).unwrap_or(1);
            let id = list.last;
            if let Entry::Vacant(e) = list.open.entry(id) {
                e.insert(Stoppable { secret, running: None });
                return (id, secret);
            }
        }
    }
    fn running(&self, id: i32, cancel: Option<Cancel>) {
        if let Some(s) = self.list().open.get_mut(&id) {
            s.running = cancel;
        }
    }
    fn cancel(&self, id: i32, secret: i32) {
        if let Some(Stoppable { secret: s, running: Some(c) }) = self.list().open.get(&id)
            && *s == secret
        {
            c.cancel();
        }
    }
}

/// Takes the connection off the list in whatever way it ends.
struct Listed<'a>(&'a Sessions, i32);

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        self.0.list().open.remove(&self.1);
    }
}

pub fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let accepted = listener.accept();
        if shared.stopping() {
            return;
        }
        let Ok((stream, _)) = accepted else {
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        let mut open = shared.connections();
        let limit = shared.options.max_connections;
        if *open >= limit.saturating_add(EXTRA) {
            continue;
        }
        let full = *open >= limit;
        *open += 1;
        drop(open);
        let registration = Registration(shared.clone());
        let stream = Arc::new(stream);
        let _ = thread::Builder::new().name("jssdb-postgres".into()).spawn(move || {
            let _ = converse(&stream, &registration.0, full);
        });
    }
}

fn converse(socket: &Arc<TcpStream>, shared: &Shared, full: bool) -> io::Result<()> {
    let stream = &**socket;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(shared.options.write_timeout))?;
    let mut reader = Reader::new(stream, shared);
    let mut out = BufWriter::with_capacity(32 * 1024, stream);
    let end = Instant::now() + shared.options.read_timeout;
    let fatal = |out: &mut BufWriter<&TcpStream>, p: &Problem| {
        send_problem(out, "FATAL", p, "", 0)?;
        out.flush()?;
        linger(stream, shared)
    };
    let (mut fields, mut asked) = (Vec::new(), 0);
    let started = loop {
        let Some(start) = reader.start(end)? else { return Ok(()) };
        fields.clear();
        fields.extend(start);
        let mut f = Fields(&fields);
        match f.i32().unwrap_or(0) {
            // Neither is offered. The client then goes on without or gives up. It can ask for each once.
            SSL | GSS if asked < 2 => {
                asked += 1;
                out.write_all(b"N")?;
                out.flush()?;
            }
            CANCEL => {
                if let (Ok(id), Ok(secret)) = (f.i32(), f.i32()) {
                    shared.sessions.cancel(id, secret);
                }
                return Ok(());
            }
            version if version >> 16 == 3 => break parse_start(version & 0xFFFF, f),
            // Whatever it is, it is no client of PostgreSQL's from this century.
            _ => return Ok(()),
        }
    };
    let start = match started {
        Ok(s) => s,
        Err(p) => return fatal(&mut out, &p),
    };
    if full {
        return fatal(&mut out, &Problem::new("53300", "too many connections"));
    }
    let user = start.get("user").unwrap_or_default().to_string();
    let database = start.get("database").filter(|d| !d.is_empty()).unwrap_or(&user).to_string();
    let mut settings = Settings::new(&user, shared.tables.writable());
    for (name, value) in start.settings() {
        let name = name.to_lowercase();
        // Unlike SET, a setting that is not known here does not keep the client out.
        if settings.get(&name).is_ok()
            && let Err(p) = settings.set(&name, value)
        {
            return fatal(&mut out, &p);
        }
    }
    settings.started();
    let (id, secret) = shared.sessions.add();
    let _listed = Listed(&shared.sessions, id);
    if start.minor > 0 || !start.unknown.is_empty() {
        let mut r = Reply::new(b'v').i32(0).i32(start.unknown.len() as i32);
        for n in &start.unknown {
            r = r.text(n);
        }
        r.send(&mut out)?;
    }
    // No password is asked for. That is why only this machine can connect.
    Reply::new(b'R').i32(0).send(&mut out)?;
    for (name, value) in settings.reported() {
        Reply::new(b'S').text(name).text(value).send(&mut out)?;
    }
    Reply::new(b'K').i32(id).i32(secret).send(&mut out)?;
    let constants = constants(&user, &database, id);
    let mut session = Connection {
        shared, socket, id, constants, settings,
        transaction: Session::new(shared),
        grouped: false,
        outside: None,
        locals: vec![],
        savepoints: vec![],
        prepared: HashMap::new(),
        portals: HashMap::new(),
        out,
    };
    session.ready()?;
    let done = session.serve(&mut reader);
    if done.is_err() && shared.stopping() {
        let p = Problem::new("57P01", "the server is shutting down");
        send_problem(&mut session.out, "FATAL", &p, "", 0)?;
        session.out.flush()?;
        return discard(stream);
    }
    done
}

struct Start {
    minor: i32,
    fields: Vec<(String, String)>,
    /// Extensions of the protocol, none of which is known.
    unknown: Vec<String>,
}

impl Start {
    fn get(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
    /// Also those in `options`, as in `-c name=value`.
    fn settings(&self) -> Vec<(&str, &str)> {
        let mut out: Vec<_> = self.fields.iter().filter(|(n, _)| !["user", "database", "options", "replication"].contains(&n.as_str()))
            .map(|(n, v)| (n.as_str(), v.as_str())).collect();
        let mut words = self.get("options").unwrap_or_default().split_whitespace();
        while let Some(w) = words.next() {
            let pair = if w == "-c" { words.next() } else { w.strip_prefix("-c").or(w.strip_prefix("--")) };
            out.extend(pair.and_then(|p| p.split_once('=')));
        }
        out
    }
}

fn parse_start(minor: i32, mut f: Fields) -> Res<Start> {
    let mut s = Start { minor, fields: vec![], unknown: vec![] };
    loop {
        let name = f.text()?;
        if name.is_empty() {
            break;
        }
        let value = f.text()?;
        if name.starts_with("_pq_.") {
            s.unknown.push(name.into());
        } else {
            s.fields.push((name.into(), value.into()));
        }
    }
    if s.get("user").is_none_or(str::is_empty) {
        return fail("28000", "no user name was given");
    }
    if s.get("replication").is_some_and(|r| !["false", "off", "no", "0"].contains(&r)) {
        return Err(Problem::unsupported("replication"));
    }
    Ok(s)
}

fn constants(user: &str, database: &str, id: i32) -> Vec<(&'static str, Value)> {
    let text = |s: &str| Value::Utf8(s.into());
    let version = format!("PostgreSQL {} (JSSDB {})", settings::VERSION, env!("CARGO_PKG_VERSION"));
    vec![
        ("version", text(&version)),
        ("current_user", text(user)),
        ("session_user", text(user)),
        ("user", text(user)),
        ("current_role", text(user)),
        ("current_database", text(database)),
        ("current_catalog", text(database)),
        ("current_schema", text("public")),
        ("pg_backend_pid", Value::Int64(id.into())),
        ("pg_is_in_recovery", Value::Bool(false)),
        // asyncpg calls it before a connection goes back to its pool.
        ("pg_advisory_unlock_all", text("")),
    ]
}

/// A column of a result as the client gets to know it.
#[derive(Clone)]
struct Column {
    name: String,
    oid: u32,
    /// In bytes, or negative if it varies.
    size: i16,
    modifier: i32,
}

impl From<&Field> for Column {
    fn from(f: &Field) -> Column {
        let (size, modifier) = types::size(f);
        Column { name: f.name.clone(), oid: types::oid((f.ty, f.meaning)), size, modifier }
    }
}

/// The parameters of a statement: for the SQL frontend, or for a query of system tables.
enum Params {
    Sql(Vec<(ParamType, Value)>),
    System(Vec<(u32, catalog::V)>),
}

struct Prepared {
    sql: String,
    command: Command,
    /// For the SQL frontend. A query of system tables has only the numbers below.
    params: Vec<ParamType>,
    /// The types as the client knows them.
    param_oids: Vec<u32>,
    /// What was announced as the columns of the result.
    columns: Option<Vec<Column>>,
}

/// A prepared statement with its parameters.
struct Portal {
    statement: Arc<Prepared>,
    params: Params,
    /// For each column, or one for all, or none.
    binary: Vec<bool>,
    /// The result and how many of its rows were sent.
    result: Option<(Rows, usize)>,
    done: bool,
}

/// The rows of a query or of SHOW.
struct Rows {
    columns: Vec<Column>,
    cells: Cells,
    /// Behind it comes the number of rows, except for SHOW.
    tag: &'static str,
}

enum Cells {
    Sql(Vec<Field>, Vec<Vec<Value>>),
    System(Vec<Vec<catalog::V>>),
}

impl Rows {
    fn sql(fields: Vec<Field>, rows: Vec<Vec<Value>>, tag: &'static str) -> Rows {
        Rows { columns: fields.iter().map(Column::from).collect(), cells: Cells::Sql(fields, rows), tag }
    }
    fn len(&self) -> usize {
        match &self.cells {
            Cells::Sql(_, rows) => rows.len(),
            Cells::System(rows) => rows.len(),
        }
    }
    /// Without its rows.
    fn emptied(self) -> Rows {
        Rows { cells: Cells::System(vec![]), ..self }
    }
}

/// Tells queries of system tables from others.
fn command(sql: &str) -> Res<Command> {
    Ok(match classify(sql)? {
        Command::Query if catalog::concerns(sql) => Command::System,
        c => c,
    })
}

enum Outcome {
    Empty,
    Rows(Rows),
    Tag(String),
}

struct Connection<'a> {
    shared: &'a Shared,
    socket: &'a Arc<TcpStream>,
    id: i32,
    constants: Vec<(&'static str, Value)>,
    settings: Settings,
    transaction: Session<'a>,
    /// The open transaction was not begun by the client. It holds statements that were sent together, and
    /// ends with them.
    grouped: bool,
    /// The settings before BEGIN, for ROLLBACK.
    outside: Option<Settings>,
    /// What SET LOCAL has replaced, for COMMIT.
    locals: Vec<(String, String)>,
    /// The savepoints of the transaction: name, settings and the number of `locals`.
    savepoints: Vec<(String, Settings, usize)>,
    prepared: HashMap<String, Arc<Prepared>>,
    portals: HashMap<String, Portal>,
    out: BufWriter<&'a TcpStream>,
}

/// The tables, and the one that a SELECT without FROM reads.
struct Tables<'a> {
    db: &'a jssdb_storage::Database,
    one: Schema,
    used: Cell<bool>,
}

impl Catalog for Tables<'_> {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        if name == ONE_ROW {
            self.used.set(true);
            return Some(&self.one);
        }
        self.db.table_schema(name)
    }
    fn view(&self, name: &str) -> Option<&View> {
        self.db.view(name)
    }
    fn largest_sum(&self, table: &str, column: usize) -> Option<u128> {
        self.db.largest_sum(table, column)
    }
}

/// The columns that a query will have.
fn columns(q: &Query, schema: &Schema) -> Vec<Field> {
    let mut schema = schema.clone();
    q.strip_hidden(&mut schema, &mut []);
    schema.fields
}

impl Connection<'_> {
    fn ready(&mut self) -> io::Result<()> {
        let state = match self.transaction.state() {
            State::Idle => b'I',
            _ if self.grouped => b'I',
            State::Open => b'T',
            State::Failed => b'E',
        };
        Reply::new(b'Z').u8(state).send(&mut self.out)?;
        self.out.flush()
    }

    fn problem(&mut self, p: &Problem, sql: &str, before: usize) -> io::Result<()> {
        self.transaction.fail();
        send_problem(&mut self.out, "ERROR", p, sql, before)
    }

    /// Answer messages until the client leaves.
    fn serve(&mut self, reader: &mut Reader) -> io::Result<()> {
        // After an error in a group of messages, the rest of the group is skipped.
        let mut skip = false;
        loop {
            let m = match reader.message()? {
                None => return Ok(()),
                Some(Ok(m)) => m,
                Some(Err(p)) => {
                    send_problem(&mut self.out, "FATAL", &p, "", 0)?;
                    self.out.flush()?;
                    return linger(self.socket, self.shared);
                }
            };
            match m.kind {
                b'X' => return Ok(()),
                b'S' => {
                    skip = false;
                    self.end_group()?;
                    if self.transaction.state() == State::Idle {
                        self.portals.clear();
                    }
                    self.ready()?;
                }
                _ if skip => {}
                b'Q' => {
                    self.simple(&m)?;
                    self.end_group()?;
                    self.ready()?;
                }
                b'H' => self.out.flush()?,
                // What is left of a COPY that was refused.
                b'd' | b'c' | b'f' => {}
                b'E' => {
                    let sql = match self.portal_of(&m) {
                        Some(p) => p.statement.sql.clone(),
                        None => String::new(),
                    };
                    let r = self.execute(&m, reader)?;
                    if let Err(p) = r {
                        self.problem(&p, &sql, 0)?;
                        // The client may wait for this before it sends Sync.
                        self.out.flush()?;
                        skip = true;
                    }
                }
                kind @ (b'P' | b'B' | b'D' | b'C') => {
                    let r = match kind {
                        b'P' => self.parse(&m),
                        b'B' => self.bind(&m),
                        b'D' => self.describe(&m),
                        _ => self.close(&m),
                    };
                    match r {
                        Ok(r) => r.send(&mut self.out)?,
                        Err((p, sql)) => {
                            self.problem(&p, &sql, 0)?;
                            self.out.flush()?;
                            skip = true;
                        }
                    }
                }
                b'F' => {
                    self.problem(&Problem::unsupported("function calls outside of a statement"), "", 0)?;
                    self.ready()?;
                }
                k => {
                    let p = Problem::new("08P01", format!("unknown kind of message {k}"));
                    send_problem(&mut self.out, "FATAL", &p, "", 0)?;
                    self.out.flush()?;
                    return linger(self.socket, self.shared);
                }
            }
        }
    }

    /// One or more statements as text.
    fn simple(&mut self, m: &Message) -> io::Result<()> {
        // Statements of this kind replace the unnamed ones.
        self.prepared.remove("");
        self.portals.remove("");
        let text = match Fields(&m.body).text() {
            Ok(t) => t,
            Err(p) => return self.problem(&p, "", 0),
        };
        let parts = split(text);
        if parts.is_empty() {
            return Reply::new(b'I').send(&mut self.out);
        }
        let alone = parts.len() == 1;
        for r in parts {
            let sql = &text[r.clone()];
            let done = command(sql).and_then(|c| self.run(sql, &c, &Params::Sql(vec![]), alone));
            let sent = match done {
                Ok(Outcome::Rows(rows)) => {
                    row_description(&rows.columns, &[]).send(&mut self.out)?;
                    self.send_rows(&rows, 0, usize::MAX, &rows.columns, &[])?
                }
                Ok(o) => {
                    self.complete(&o)?;
                    Ok(())
                }
                Err(p) => Err(p),
            };
            if let Err(p) = sent {
                return self.problem(&p, sql, text[..r.start].chars().count());
            }
        }
        Ok(())
    }

    /// Store what statements that were sent together have changed, or none of it if one has failed.
    fn end_group(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.grouped) {
            return Ok(());
        }
        let r = match self.transaction.state() {
            State::Open => self.stoppable(|c, cancel| Ok(c.transaction.commit(cancel)?)).map(|_| ()),
            State::Failed => self.transaction.rollback().map_err(Problem::from),
            State::Idle => Ok(()),
        };
        r.or_else(|p| self.problem(&p, "", 0))
    }

    fn complete(&mut self, o: &Outcome) -> io::Result<()> {
        match o {
            Outcome::Empty => Reply::new(b'I').send(&mut self.out),
            Outcome::Tag(t) => Reply::new(b'C').text(t).send(&mut self.out),
            Outcome::Rows(r) if r.tag == "SELECT" => Reply::new(b'C').text(&format!("SELECT {}", r.len())).send(&mut self.out),
            Outcome::Rows(r) => Reply::new(b'C').text(r.tag).send(&mut self.out),
        }
    }

    /// Send up to `max` rows from `from` on, as columns of the types that were announced.
    fn send_rows(&mut self, r: &Rows, from: usize, max: usize, announced: &[Column], binary: &[bool]) -> io::Result<Res<()>> {
        let to = r.len().min(from.saturating_add(max));
        for row in from..to {
            let mut m = Reply::new(b'D').i16(announced.len() as i16);
            for (i, c) in announced.iter().enumerate() {
                let binary = format(binary, i);
                let sent = m.value(|out| match &r.cells {
                    Cells::Sql(fields, rows) => types::write(out, &fields[i], &rows[row][i], c.oid, binary),
                    Cells::System(rows) => catalog::write(out, &rows[row][i], c.oid, binary),
                });
                if let Err(p) = sent {
                    return Ok(Err(p));
                }
            }
            m.send(&mut self.out)?;
        }
        if to < r.len() {
            return Reply::new(b's').send(&mut self.out).map(Ok);
        }
        let tag = if r.tag == "SELECT" { format!("SELECT {}", to - from) } else { r.tag.into() };
        Reply::new(b'C').text(&tag).send(&mut self.out).map(Ok)
    }

    /// After an error in a transaction, only its end is accepted.
    fn check(&self, command: &Command) -> Res<()> {
        match command {
            Command::Commit | Command::Rollback | Command::RollbackTo(_) | Command::Empty => Ok(()),
            _ => Ok(self.transaction.check()?),
        }
    }

    /// Execute one statement of any kind. `alone` tells that no other was sent with it.
    fn run(&mut self, sql: &str, command: &Command, params: &Params, alone: bool) -> Res<Outcome> {
        self.check(command)?;
        let tag = |t: &str| Ok(Outcome::Tag(t.into()));
        match command {
            Command::Empty => Ok(Outcome::Empty),
            Command::Nothing(t) => tag(t),
            Command::Begin { read_only } => {
                // PostgreSQL only warns if one is open. One that holds a group goes on as the client's own.
                if self.transaction.state() == State::Idle {
                    self.transaction.begin(read_only.unwrap_or(self.settings.read_only()))?;
                }
                if self.outside.is_none() {
                    self.outside = Some(self.settings.clone());
                }
                self.grouped = false;
                tag("BEGIN")
            }
            Command::Commit | Command::Rollback => {
                self.portals.clear();
                self.savepoints.clear();
                self.grouped = false;
                let outside = self.outside.take();
                let locals = std::mem::take(&mut self.locals);
                let ended = match self.transaction.state() {
                    State::Open if *command == Command::Commit => {
                        self.stoppable(|c, cancel| Ok(c.transaction.commit(cancel)?)).map(|_| true)
                    }
                    // Also a COMMIT after an error. The tag tells the client.
                    State::Open | State::Failed => self.transaction.rollback().map(|()| false).map_err(Problem::from),
                    State::Idle => return tag(if *command == Command::Commit { "COMMIT" } else { "ROLLBACK" }),
                };
                if let Ok(true) = ended {
                    for (name, value) in locals.iter().rev() {
                        self.set(name, value)?;
                    }
                } else if let Some(s) = outside {
                    self.replace_settings(s);
                }
                tag(if ended? { "COMMIT" } else { "ROLLBACK" })
            }
            Command::Savepoint(_) | Command::RollbackTo(_) | Command::Release(_) if self.grouped || self.transaction.state() == State::Idle => {
                fail("25P01", "savepoints can only be used in a transaction")
            }
            Command::Savepoint(name) => {
                self.transaction.savepoint()?;
                self.savepoints.push((name.clone(), self.settings.clone(), self.locals.len()));
                tag("SAVEPOINT")
            }
            Command::RollbackTo(name) | Command::Release(name) => {
                // Of several with the same name, the last one counts.
                let Some(i) = self.savepoints.iter().rposition(|(n, ..)| n == name) else {
                    return fail("3B001", format!("there is no savepoint \"{name}\""));
                };
                if matches!(command, Command::Release(_)) {
                    self.transaction.release(i);
                    self.savepoints.truncate(i);
                    return tag("RELEASE");
                }
                self.transaction.rollback_to(i);
                self.savepoints.truncate(i + 1);
                self.portals.clear();
                let (_, settings, locals) = &self.savepoints[i];
                let settings = settings.clone();
                self.locals.truncate(*locals);
                self.replace_settings(settings);
                tag("ROLLBACK")
            }
            Command::Set { name, value, local } => {
                if *local {
                    let Ok((_, before)) = self.settings.get(name) else { return tag("SET") };
                    // Without a transaction it would end at once.
                    if self.transaction.state() == State::Idle {
                        return tag("SET");
                    }
                    self.locals.push((name.clone(), before.into()));
                }
                self.set(name, value)?;
                tag("SET")
            }
            Command::Reset(None) => {
                self.replace_settings(self.settings.at_start());
                tag("RESET")
            }
            Command::Reset(Some(name)) => {
                let r = self.settings.reset(name)?;
                report(&mut self.out, r);
                tag("RESET")
            }
            Command::Show(name) => {
                let (name, value) = self.settings.get(name)?;
                let fields = vec![Field::new(name, DataType::Utf8, false)];
                Ok(Outcome::Rows(Rows::sql(fields, vec![vec![Value::Utf8(value.into())]], "SHOW")))
            }
            Command::Deallocate(None) => {
                self.prepared.clear();
                tag("DEALLOCATE ALL")
            }
            Command::Deallocate(Some(name)) => match self.prepared.remove(name) {
                Some(_) => tag("DEALLOCATE"),
                None => fail("26000", format!("there is no prepared statement \"{name}\"")),
            },
            Command::DiscardAll => {
                if self.transaction.state() != State::Idle {
                    return fail("25001", "DISCARD ALL cannot run inside a transaction");
                }
                self.prepared.clear();
                self.portals.clear();
                self.replace_settings(self.settings.at_start());
                tag("DISCARD ALL")
            }
            Command::Write if self.transaction.state() == State::Idle => {
                if self.settings.read_only() && self.shared.tables.writable() {
                    return fail("25006", "the connection was set to read only");
                }
                if !alone {
                    self.transaction.begin(false)?;
                    self.grouped = true;
                }
                self.sql(sql, true, params)
            }
            Command::System => self.system(sql, params),
            Command::Query | Command::Write => self.sql(sql, *command == Command::Write, params),
        }
    }

    fn set(&mut self, name: &str, value: &str) -> Res<()> {
        let r = self.settings.set(name, value)?;
        report(&mut self.out, r);
        Ok(())
    }

    /// The client is told what is different.
    fn replace_settings(&mut self, new: Settings) {
        let old = std::mem::replace(&mut self.settings, new);
        for (now, before) in self.settings.reported().zip(old.reported()) {
            if now != before {
                report(&mut self.out, Some(now));
            }
        }
    }

    fn environment(&self, write: bool) -> Environment<'_> {
        // A change runs on the stored tables, among which the one for a SELECT without FROM is missing.
        Environment { postgres: !write, constants: &self.constants }
    }

    /// Do something that the time limit, a request to cancel, a shutdown and the client's leaving can stop.
    fn stoppable<T>(&mut self, f: impl FnOnce(&mut Self, &Cancel) -> Res<T>) -> Res<T> {
        let (shared, socket, id) = (self.shared, self.socket, self.id);
        let cancel = Cancel::new();
        let limits = [shared.options.query_timeout, self.settings.timeout()];
        let limited = limits.into_iter().flatten().min().map_or_else(|| cancel.clone(), |t| cancel.with_timeout(t));
        shared.sessions.running(id, Some(cancel.clone()));
        let entry = shared.running.enter(socket, cancel);
        let r = catch_unwind(AssertUnwindSafe(|| f(self, &limited)));
        drop(entry);
        shared.sessions.running(id, None);
        r.unwrap_or_else(|_| Err(Failure::new("internal", "the query crashed").into()))
    }

    /// Execute a query of system tables. They are small, so that this waits for nobody.
    fn system(&mut self, sql: &str, params: &Params) -> Res<Outcome> {
        let params = if let Params::System(p) = params { &p[..] } else { &[] };
        self.stoppable(|c, cancel| {
            let db = c.transaction.snapshot();
            let context = catalog::Context::new(&db, &c.constants, &c.settings, c.shared.tables.writable());
            let check = || cancel.check().map_err(|e| stopped(c.shared, e).into());
            let catalog::Answer { columns, rows, changes } = catalog::run(sql, &context, params, &check)?;
            for catalog::Change { name, value, local } in changes {
                c.run("", &Command::Set { name, value, local }, &Params::Sql(vec![]), true)?;
            }
            Ok(Outcome::Rows(Rows { columns, cells: Cells::System(rows), tag: "SELECT" }))
        })
    }

    /// Compile and execute a statement that concerns tables.
    fn sql(&mut self, sql: &str, write: bool, params: &Params) -> Res<Outcome> {
        let params = if let Params::Sql(p) = params { &p[..] } else { &[] };
        self.stoppable(|c, cancel| c.sql_with(sql, write, params, cancel))
    }

    fn sql_with(&mut self, sql: &str, write: bool, params: &[(ParamType, Value)], cancel: &Cancel) -> Res<Outcome> {
        let shared = self.shared;
        let db = self.transaction.snapshot();
        if write {
            let statement = jssdb_sql::compile_with(sql, &*db, &self.environment(true), params)?;
            drop(db);
            return match self.transaction.write(&statement, cancel)? {
                Answer::Changed { rows, done: "inserted" } => Ok(Outcome::Tag(format!("INSERT 0 {rows}"))),
                Answer::Changed { rows, done: "deleted" } => Ok(Outcome::Tag(format!("DELETE {rows}"))),
                Answer::Changed { rows, done: "merged" } => Ok(Outcome::Tag(format!("MERGE {rows}"))),
                Answer::Changed { rows, done: "updated" } => Ok(Outcome::Tag(format!("UPDATE {rows}"))),
                Answer::Changed { rows, done: "loaded" } => Ok(Outcome::Tag(format!("COPY {rows}"))),
                Answer::Changed { .. } => {
                    let tag = if let Statement::Define(d) = &statement { d.tag() } else { "CREATE TABLE" };
                    Ok(Outcome::Tag(tag.into()))
                }
                Answer::Rows(_) => fail("XX000", "a change returned rows"),
            };
        }
        let one = jssdb_sql::one_row();
        let tables = Tables { db: &db, one: one.schema().clone(), used: Cell::new(false) };
        let Statement::Query(q) = jssdb_sql::compile_with(sql, &tables, &self.environment(false), params)? else {
            return Err(Problem::unsupported("this statement"));
        };
        let one_used = tables.used.get();
        let db = self.transaction.tables_for(db, &q.plan)?;
        let bad = |e: jssdb_types::Error| Problem::new("42601", e.to_string());
        let mut r: QueryResult = if one_used {
            let mut db = (*db).clone();
            db.insert(ONE_ROW, one);
            let plan = validate(q.plan.clone(), &db).map_err(bad)?;
            // What chooses among backends knows only the real tables.
            let (planner, options, limits) = (shared.planner.clone(), VectorOptions::default(), shared.options.limits);
            let run: crate::Runner = Box::new(move |p, db, running, cancel| {
                planner.execute(p, db, Backend::Vectorized(options.split(running)), limits, cancel)
            });
            run_plan(shared, &db, &plan, cancel, &run)?
        } else {
            let plan = validate(q.plan.clone(), &*db).map_err(bad)?;
            run_plan(shared, &db, &plan, cancel, &shared.run)?
        };
        q.strip_hidden(&mut r.schema, &mut r.rows);
        Ok(Outcome::Rows(Rows::sql(r.schema.fields, r.rows, "SELECT")))
    }

    /// Find out the types of the parameters and the columns of the result.
    fn prepare(&mut self, sql: &str, oids: &[u32]) -> Res<Prepared> {
        let parts = split(sql);
        if parts.len() > 1 {
            return fail("42601", "a prepared statement can only be one statement");
        }
        let command = command(sql)?;
        self.check(&command)?;
        if command == Command::System {
            let db = self.transaction.snapshot();
            let context = catalog::Context::new(&db, &self.constants, &self.settings, self.shared.tables.writable());
            let (param_oids, columns) = catalog::describe(sql, &context, oids)?;
            return Ok(Prepared { sql: sql.into(), command, params: vec![], param_oids, columns: Some(columns) });
        }
        let declared = oids.iter().map(|o| types::declared(*o)).collect::<Res<Vec<_>>>()?;
        let (mut params, mut columns_) = (vec![], None);
        match &command {
            Command::Query | Command::Write => {
                let db = self.transaction.snapshot();
                let tables = Tables { db: &db, one: jssdb_sql::one_row().schema().clone(), used: Cell::new(false) };
                let (s, found) = jssdb_sql::describe(sql, &tables, &self.environment(command == Command::Write), &declared)?;
                params = found;
                if let Statement::Query(q) = s {
                    let plan = validate(q.plan.clone(), &tables).map_err(|e| Problem::new("42601", e.to_string()))?;
                    columns_ = Some(columns(&q, plan.output_schema()).iter().map(Column::from).collect());
                }
            }
            Command::Show(name) => columns_ = Some(vec![Column::from(&Field::new(self.settings.get(name)?.0, DataType::Utf8, false))]),
            _ => {}
        }
        let param_oids = params.iter().enumerate().map(|(i, p)| match oids.get(i) {
            Some(o) if declared[i].is_some() => *o,
            _ => types::oid(*p),
        });
        Ok(Prepared { sql: sql.into(), command, param_oids: param_oids.collect(), params, columns: columns_ })
    }

    fn parse(&mut self, m: &Message) -> Result<Reply, (Problem, String)> {
        let mut f = Fields(&m.body);
        let plain = |p| (p, String::new());
        let (name, sql) = (f.text().map_err(plain)?, f.text().map_err(plain)?);
        let oids = f.list(|f| Ok(f.i32()? as u32)).map_err(plain)?;
        if name.is_empty() {
            self.prepared.remove("");
        } else if self.prepared.contains_key(name) {
            return Err(plain(Problem::new("42P05", format!("there already is a prepared statement \"{name}\""))));
        }
        if self.prepared.len() >= MAX_NAMES {
            return Err(plain(Problem::new("54000", format!("more than {MAX_NAMES} prepared statements"))));
        }
        let p = catch_unwind(AssertUnwindSafe(|| self.prepare(sql, &oids)))
            .unwrap_or_else(|_| fail("XX000", "the statement crashed the compiler"));
        self.prepared.insert(name.into(), Arc::new(p.map_err(|p| (p, sql.to_string()))?));
        Ok(Reply::new(b'1'))
    }

    fn statement(&self, name: &str) -> Res<&Arc<Prepared>> {
        self.prepared.get(name).ok_or_else(|| Problem::new("26000", format!("there is no prepared statement \"{name}\"")))
    }

    fn bind(&mut self, m: &Message) -> Result<Reply, (Problem, String)> {
        self.bind_to(m).map_err(|p| (p, String::new()))
    }

    fn bind_to(&mut self, m: &Message) -> Res<Reply> {
        let mut f = Fields(&m.body);
        let (portal, name) = (f.text()?, f.text()?);
        let statement = self.statement(name)?.clone();
        self.check(&statement.command)?;
        let is_binary = |f: &mut Fields| match f.i16()? {
            0 => Ok(false),
            1 => Ok(true),
            n => fail("08P01", format!("unknown format {n}")),
        };
        let formats = f.list(is_binary)?;
        let values = f.list(|f| {
            let len = f.i32()?;
            // -1 stands for NULL.
            usize::try_from(len).ok().map(|n| f.bytes(n)).transpose()
        })?;
        let binary = f.list(is_binary)?;
        let n = statement.param_oids.len();
        if values.len() != n {
            return fail("08P01", format!("the statement has {n} parameters, but got {}", values.len()));
        }
        if formats.len() > 1 && formats.len() != n {
            return fail("08P01", "the number of formats and that of parameters differ");
        }
        let width = statement.columns.as_ref().map_or(0, Vec::len);
        if binary.len() > 1 && binary.len() != width {
            return fail("08P01", "the number of formats and that of columns differ");
        }
        let named = |i: usize| move |p: Problem| Problem { message: format!("{} (${})", p.message, i + 1), ..p };
        let params = if statement.command == Command::System {
            let db = self.transaction.snapshot();
            let context = catalog::Context::new(&db, &self.constants, &self.settings, self.shared.tables.writable());
            let value = |(i, v): (usize, &Option<&[u8]>)| {
                let oid = statement.param_oids[i];
                let v = v.map(|b| catalog::read(b, oid, format(&formats, i), &context)).transpose().map_err(named(i))?;
                Ok((oid, v.unwrap_or(catalog::V::Null)))
            };
            Params::System(values.iter().enumerate().map(value).collect::<Res<_>>()?)
        } else {
            let value = |(i, v): (usize, &Option<&[u8]>)| {
                let ty = statement.params[i];
                match v {
                    None => Ok((ty, Value::Null)),
                    Some(b) => types::read(b, ty, statement.param_oids[i], format(&formats, i)).map_err(named(i)),
                }
            };
            Params::Sql(values.iter().enumerate().map(value).collect::<Res<_>>()?)
        };
        if !portal.is_empty() && self.portals.contains_key(portal) {
            return fail("42P03", format!("there already is a portal \"{portal}\""));
        }
        if self.portals.len() >= MAX_NAMES {
            return fail("54000", format!("more than {MAX_NAMES} portals"));
        }
        self.portals.insert(portal.into(), Portal { statement, params, binary, result: None, done: false });
        Ok(Reply::new(b'2'))
    }

    fn describe(&mut self, m: &Message) -> Result<Reply, (Problem, String)> {
        let plain = |p| (p, String::new());
        let mut f = Fields(&m.body);
        let (kind, name) = (f.u8().map_err(plain)?, f.text().map_err(plain)?);
        if kind == b'S' {
            let s = self.statement(name).map_err(plain)?.clone();
            let mut r = Reply::new(b't').i16(s.param_oids.len() as i16);
            for o in &s.param_oids {
                r = r.i32(*o as i32);
            }
            r.send(&mut self.out).map_err(|e| plain(Problem::new("08006", e.to_string())))?;
            return Ok(s.columns.as_ref().map_or_else(|| Reply::new(b'n'), |c| row_description(c, &[])));
        }
        let Some(p) = self.portals.get(name) else {
            return Err(plain(Problem::new("34000", format!("there is no portal \"{name}\""))));
        };
        Ok(p.statement.columns.as_ref().map_or_else(|| Reply::new(b'n'), |c| row_description(c, &p.binary)))
    }

    fn close(&mut self, m: &Message) -> Result<Reply, (Problem, String)> {
        let plain = |p| (p, String::new());
        let mut f = Fields(&m.body);
        let (kind, name) = (f.u8().map_err(plain)?, f.text().map_err(plain)?);
        if kind == b'S' {
            self.prepared.remove(name);
        } else {
            self.portals.remove(name);
        }
        Ok(Reply::new(b'3'))
    }

    fn portal_of(&self, m: &Message) -> Option<&Portal> {
        self.portals.get(Fields(&m.body).text().ok()?)
    }

    fn execute(&mut self, m: &Message, reader: &mut Reader) -> io::Result<Res<()>> {
        let mut f = Fields(&m.body);
        let (name, max) = match f.text().and_then(|n| Ok((n, f.i32()?))) {
            Ok(r) => r,
            Err(p) => return Ok(Err(p)),
        };
        let max = usize::try_from(max).ok().filter(|n| *n > 0).unwrap_or(usize::MAX);
        let Some(mut p) = self.portals.remove(name) else {
            return Ok(Err(Problem::new("34000", format!("there is no portal \"{name}\""))));
        };
        if p.done {
            return Ok(fail("55000", format!("the portal \"{name}\" has been executed already")));
        }
        let (rows, from) = match p.result.take() {
            Some(r) => r,
            None => {
                let s = p.statement.clone();
                // Up to the next Sync, statements belong together.
                let alone = s.command != Command::Write || self.transaction.state() != State::Idle || reader.next_is(b'S')?;
                let rows = match self.run(&s.sql, &s.command, &p.params, alone) {
                    Err(p) => return Ok(Err(p)),
                    Ok(Outcome::Rows(r)) => r,
                    Ok(o) => {
                        p.done = true;
                        // The end of a transaction has closed it.
                        if !matches!(s.command, Command::Commit | Command::Rollback | Command::RollbackTo(_)) {
                            self.portals.insert(name.into(), p);
                        }
                        return self.complete(&o).map(Ok);
                    }
                };
                if !p.statement.columns.as_ref().is_some_and(|c| fits(c, &rows.columns)) {
                    return Ok(fail("0A000", "the columns of the result have changed since the statement was prepared"));
                }
                (rows, 0)
            }
        };
        let announced = p.statement.columns.clone().unwrap_or_default();
        let sent = self.send_rows(&rows, from, max, &announced, &p.binary)?;
        if sent.is_ok() {
            let at = rows.len().min(from.saturating_add(max));
            // A finished query can be asked again and has no more rows.
            p.result = Some(if at < rows.len() { (rows, at) } else { (rows.emptied(), 0) });
            self.portals.insert(name.into(), p);
        }
        Ok(sent)
    }
}

/// Failing to write shows with the next message, which must be flushed.
fn report(out: &mut impl Write, setting: Option<(&str, &str)>) {
    if let Some((name, value)) = setting {
        let _ = Reply::new(b'S').text(name).text(value).send(out);
    }
}

fn format(binary: &[bool], i: usize) -> bool {
    match binary {
        [] => false,
        [all] => *all,
        each => each[i],
    }
}

/// Whether these columns can be sent as those that were announced. A decimal may have become an f64 or the
/// other way round, because that can depend on the digits of a parameter.
fn fits(announced: &[Column], found: &[Column]) -> bool {
    let kind = |c: &Column| match c.oid {
        types::NUMERIC => types::FLOAT8,
        o => o,
    };
    announced.len() == found.len() && announced.iter().zip(found).all(|(a, b)| kind(a) == kind(b))
}

fn row_description(columns: &[Column], binary: &[bool]) -> Reply {
    let mut r = Reply::new(b'T').i16(columns.len() as i16);
    for (i, c) in columns.iter().enumerate() {
        // Table and column are not told.
        r = r.text(&c.name).i32(0).i16(0).i32(c.oid as i32).i16(c.size).i32(c.modifier);
        r = r.i16(format(binary, i).into());
    }
    r
}
