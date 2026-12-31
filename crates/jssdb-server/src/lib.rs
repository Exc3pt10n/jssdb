//! A minimal query server for local use. Protocol and limits: `docs/server.md`.
//! It has no authentication, so it serves loopback addresses only.
#![forbid(unsafe_code)]

mod files;
mod postgres;
mod protocol;
mod running;
mod session;
mod tables;

pub use files::read_file;
pub use tables::{Listener, Writes};

use jssdb_execution::{Backend, Gate, Limits, QueryResult, VectorOptions};
use jssdb_jqir::{MAX_TEXT_BYTES, ValidatedPlan, validate};
use jssdb_optimizer::Planner;
use jssdb_sql::Statement;
use jssdb_storage::Database;
use jssdb_types::{Cancel, Error};
use postgres::Sessions;
use protocol::{Failure, Language};
use running::Running;
use session::Session;
use tables::Tables;
use std::io::{self, BufWriter, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// How often a connection waiting for input checks for a shutdown, and how often the
/// clients of running queries are checked for having left.
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub max_request_bytes: usize,
    /// Further connections are answered with `ERROR busy` and closed.
    pub max_connections: usize,
    /// Queries executed at once, at least one. Others wait in order of arrival, and the
    /// wait counts towards `query_timeout`.
    pub max_running: usize,
    /// A query that has waited this long, or arrives when no query got a turn for this long,
    /// is tried beside the running ones: one at a time, each once, and for at most this long.
    /// One that does not finish starts again at its regular turn. Zero: no trials.
    pub short_query: Duration,
    /// Time in which a whole request must arrive, counted from the previous
    /// response. It therefore also limits how long a connection may be idle.
    pub read_timeout: Duration,
    /// Time a client may take to accept any single write.
    pub write_timeout: Duration,
    /// A query that runs longer is stopped. `None` lets it run as long as it takes.
    pub query_timeout: Option<Duration>,
    /// Larger results are an error; they are never cut short.
    pub max_result_rows: usize,
    /// Columns that a query has read from table files stay in memory for the next ones, up to this many bytes
    /// between two queries. Then those not used for the longest time are given back. What is only in memory or in the
    /// log does not count, since it cannot be read again.
    pub cache_bytes: usize,
    pub backend: Backend,
    pub limits: Limits,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            max_request_bytes: MAX_TEXT_BYTES,
            max_connections: 32,
            max_running: 8,
            short_query: Duration::from_millis(100),
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            query_timeout: Some(Duration::from_secs(300)),
            max_result_rows: 1_000_000,
            cache_bytes: usize::MAX,
            backend: Backend::Vectorized(VectorOptions::default()),
            limits: Limits::default(),
        }
    }
}

/// Start serving in background threads. Fails unless `listener` is bound to a
/// loopback address.
pub fn serve(listener: TcpListener, db: Arc<Database>, options: Options) -> io::Result<ServerHandle> {
    let planner = Planner::new();
    let run = move |p: &ValidatedPlan, db: &Database, running: usize, cancel: &Cancel| {
        let backend = match options.backend {
            Backend::Vectorized(v) => Backend::Vectorized(v.split(running)),
            b => b,
        };
        planner.execute(p, db, backend, options.limits, cancel)
    };
    serve_with(listener, db, options, Box::new(run))
}

/// Executes a plan, from several threads at once. The number tells how many queries are
/// running, this one included, so that they can share the processor. It should return an error soon after
/// the token fires. One that ignores the token still works, but then neither the time
/// limit nor a shutdown nor a client that leaves can stop a query. It may be called twice for one
/// query, see `Options::short_query`.
pub type Runner =
    Box<dyn Fn(&ValidatedPlan, &Database, usize, &Cancel) -> jssdb_types::Result<QueryResult> + Send + Sync>;

/// Like `serve`, but `run` executes the queries; `backend` and `limits` are ignored.
pub fn serve_with(
    listener: TcpListener,
    db: Arc<Database>,
    options: Options,
    run: Runner,
) -> io::Result<ServerHandle> {
    start(listener, Tables::fixed(db), options, run)
}

/// Like `serve_with`, but clients can also change the tables. There is no authentication, so every program
/// and user on this machine can. The store is closed when the server has stopped.
pub fn serve_writes(listener: TcpListener, writes: Writes, options: Options, run: Runner) -> io::Result<ServerHandle> {
    start(listener, Tables::stored(writes)?, options, run)
}

fn start(listener: TcpListener, tables: Tables, options: Options, run: Runner) -> io::Result<ServerHandle> {
    let addr = local_only(&listener)?;
    let shared = Arc::new(Shared {
        tables,
        run,
        planner: Arc::default(),
        options,
        stopping: AtomicBool::new(false),
        running: Running::default(),
        gate: Gate::new(options.max_running).with_trials(options.short_query),
        connections: Mutex::new(0),
        closed: Condvar::new(),
        sessions: Sessions::default(),
    });
    // From here on, dropping the handle ends whatever was started.
    let mut handle = ServerHandle { addr, shared: shared.clone(), acceptors: vec![], watcher: None, checkpoints: None };
    let s = shared.clone();
    let watch = move || s.running.watch(POLL);
    handle.watcher = Some(thread::Builder::new().name("jssdb-watch".into()).spawn(watch)?);
    let s = shared.clone();
    let checkpoints = move || s.tables.make_checkpoints();
    handle.checkpoints = Some(thread::Builder::new().name("jssdb-checkpoint".into()).spawn(checkpoints)?);
    handle.listen(addr, move || accept(&listener, &shared))?;
    Ok(handle)
}

/// The address, if only programs on this machine can reach it.
fn local_only(listener: &TcpListener) -> io::Result<SocketAddr> {
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        let m = format!("refusing to serve on {addr}: there is no authentication, so only loopback is allowed");
        return Err(io::Error::new(ErrorKind::PermissionDenied, m));
    }
    Ok(addr)
}

/// Dropping the handle also shuts the server down.
pub struct ServerHandle {
    addr: SocketAddr,
    shared: Arc<Shared>,
    acceptors: Vec<(SocketAddr, thread::JoinHandle<()>)>,
    watcher: Option<thread::JoinHandle<()>>,
    checkpoints: Option<thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Also answer clients that speak the protocol of PostgreSQL, on a listener of their own. They see the
    /// same tables and share all limits. Fails unless `listener` is bound to a loopback address.
    pub fn serve_postgres(&mut self, listener: TcpListener) -> io::Result<SocketAddr> {
        let addr = local_only(&listener)?;
        let shared = self.shared.clone();
        self.listen(addr, move || postgres::accept(&listener, &shared))?;
        Ok(addr)
    }

    fn listen(&mut self, addr: SocketAddr, accept: impl FnOnce() + Send + 'static) -> io::Result<()> {
        self.acceptors.push((addr, thread::Builder::new().name("jssdb-accept".into()).spawn(accept)?));
        Ok(())
    }

    /// Stop accepting, close connections that are waiting for a request, stop running
    /// queries, whose clients get an error, and wait for all of that. Answers that
    /// are already being sent are completed, and so are changes that are being stored
    /// and a checkpoint that is being made.
    pub fn shutdown(self) {}
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.running.stop();
        self.shared.tables.stop_checkpoints();
        for (addr, t) in self.acceptors.drain(..) {
            // The acceptor blocks in accept(); a connection wakes it up.
            while !t.is_finished() {
                let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(100));
                thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
        if let Some(t) = self.watcher.take() {
            let _ = t.join();
        }
        let mut open = self.shared.connections();
        while *open > 0 {
            open = self.shared.closed.wait(open).unwrap_or_else(PoisonError::into_inner);
        }
        if let Some(t) = self.checkpoints.take() {
            let _ = t.join();
        }
        self.shared.tables.close();
    }
}

struct Shared {
    tables: Tables,
    run: Runner,
    /// For what `run` does not do.
    planner: Arc<Planner>,
    options: Options,
    stopping: AtomicBool,
    /// The queries being executed or waiting for it.
    running: Running,
    gate: Gate,
    /// Number of open connections.
    connections: Mutex<usize>,
    /// Signalled whenever a connection ends.
    closed: Condvar,
    /// Those of the PostgreSQL protocol, whose queries can be cancelled from another connection.
    sessions: Sessions,
}

impl Shared {
    fn connections(&self) -> MutexGuard<'_, usize> {
        self.connections.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

/// Counts a connection until its thread ends, in whatever way.
struct Registration(Arc<Shared>);

impl Drop for Registration {
    fn drop(&mut self) {
        *self.0.connections() -= 1;
        self.0.closed.notify_all();
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let accepted = listener.accept();
        if shared.stopping() {
            return;
        }
        let Ok((mut stream, _)) = accepted else {
            // For example out of handles: do not spin.
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        let mut open = shared.connections();
        if *open >= shared.options.max_connections {
            drop(open);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
            let _ = protocol::write_error(&mut stream, "busy", "too many connections");
            continue;
        }
        *open += 1;
        drop(open);
        let registration = Registration(shared.clone());
        let stream = Arc::new(stream);
        // If no thread can be started, dropping the closure unregisters and closes.
        let _ = thread::Builder::new().name("jssdb-client".into()).spawn(move || {
            let _ = converse(&stream, &registration.0);
        });
    }
}

/// Reads with one deadline for a whole request, however slowly it trickles in, and
/// fails when the server stops.
struct Input<'a> {
    stream: &'a TcpStream,
    /// `None` waits for ever.
    end: Option<Instant>,
    shared: &'a Shared,
}

impl Read for Input<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.shared.stopping() {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            let left = self.end.map_or(POLL, |end| end.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            // Windows does not interrupt a blocked read when the socket is shut down
            // from another thread, hence the polling. It also warns that a read which
            // times out may lose data, so wait with a peek, which consumes nothing.
            self.stream.set_read_timeout(Some(left.min(POLL)))?;
            match self.stream.peek(&mut [0]) {
                Ok(_) => return self.stream.read(buf),
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

fn converse(socket: &Arc<TcpStream>, shared: &Shared) -> io::Result<()> {
    let stream = &**socket;
    let options = &shared.options;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(options.write_timeout))?;
    let mut session = Session::new(shared);
    loop {
        let mut input = Input { stream, end: Some(Instant::now() + options.read_timeout), shared };
        let request = protocol::read_request(&mut input, options.max_request_bytes)?;
        let mut out = BufWriter::new(stream);
        match request {
            // The client closed the connection between requests.
            None => return Ok(()),
            // The rest of the stream cannot be interpreted.
            Some(Err(f)) => {
                protocol::write_error(&mut out, f.code, &f.message)?;
                out.flush()?;
                return linger(stream, shared);
            }
            Some(Ok((language, text))) => {
                // A bug in a query must not take the connection down silently.
                let answer = catch_unwind(AssertUnwindSafe(|| answer(shared, socket, &mut session, language, &text)))
                    .unwrap_or_else(|_| Err(Failure::new("internal", "the query crashed")));
                if answer.is_err() {
                    session.fail();
                }
                match answer {
                    Ok(Answer::Rows(r)) => protocol::write_result(&mut out, &r)?,
                    Ok(Answer::Changed { rows, done }) => protocol::write_done(&mut out, rows, done)?,
                    Err(f) => protocol::write_error(&mut out, f.code, &f.message)?,
                }
            }
        }
        out.flush()?;
        if shared.stopping() {
            return discard(stream);
        }
    }
}

/// Closing a socket with unread input resets it, and the client may then lose the
/// error message. So discard what is in flight, for a short time.
fn linger(stream: &TcpStream, shared: &Shared) -> io::Result<()> {
    stream.shutdown(Shutdown::Write)?;
    let mut input = Input { stream, end: Some(Instant::now() + Duration::from_millis(500)), shared };
    let mut sink = [0; 4096];
    while input.read(&mut sink)? > 0 {}
    Ok(())
}

/// Like `linger`, but without waiting: throw away what has already arrived.
fn discard(mut stream: &TcpStream) -> io::Result<()> {
    stream.shutdown(Shutdown::Write)?;
    stream.set_nonblocking(true)?;
    let end = Instant::now() + POLL;
    while stream.read(&mut [0; 4096])? > 0 && Instant::now() < end {}
    Ok(())
}

enum Answer {
    Rows(QueryResult),
    /// How many rows, and what was done to them.
    Changed { rows: usize, done: &'static str },
}

/// The failure of a query that was stopped or went wrong.
fn stopped(shared: &Shared, e: Error) -> Failure {
    match e {
        Error::DeadlineExceeded => Failure::new("timeout", e.to_string()),
        Error::Cancelled if shared.stopping() => Failure::new("shutdown", "the server is shutting down"),
        Error::Cancelled => Failure::new("cancelled", "the client closed its side of the connection"),
        e => Failure::new("execution", e.to_string()),
    }
}

fn answer(
    shared: &Shared,
    socket: &Arc<TcpStream>,
    session: &mut Session,
    language: Language,
    text: &[u8],
) -> Result<Answer, Failure> {
    let options = &shared.options;
    // The query sees this version to its end, also if it starts twice.
    let db = session.snapshot();
    let cancel = Cancel::new();
    let limited = options.query_timeout.map_or_else(|| cancel.clone(), |t| cancel.with_timeout(t));
    // Until the end of this function, a shutdown or a client that leaves fires the token.
    let _running = shared.running.enter(socket, cancel);
    let Ok(text) = std::str::from_utf8(text) else {
        return Err(Failure::new("request", "the query is not valid UTF-8"));
    };
    let bad_plan = |e: jssdb_types::Error| Failure::new("plan", e.to_string());
    let (plan, query) = match language {
        Language::Sql => {
            match jssdb_sql::compile_statement(text, &*db).map_err(|e| Failure::new("sql", e.to_string()))? {
                Statement::Query(q) => (q.plan.clone(), Some(q)),
                Statement::Begin { read_only } => {
                    return session.begin(read_only).map(|()| Answer::Changed { rows: 0, done: "begun" });
                }
                Statement::Commit => {
                    return session.commit(&limited).map(|rows| Answer::Changed { rows, done: "committed" });
                }
                Statement::Rollback => {
                    return session.rollback().map(|()| Answer::Changed { rows: 0, done: "rolled back" });
                }
                write => {
                    // The session could not change its own version in place while this holds it.
                    drop(db);
                    return session.write(&write, &limited);
                }
            }
        }
        Language::Jqir => (jssdb_jqir::parse(text).map_err(bad_plan)?, None),
    };
    let db = session.tables_for(db, &plan)?;
    let plan = validate(plan, &*db).map_err(bad_plan)?;
    let mut r = run_plan(shared, &db, &plan, &limited, &shared.run)?;
    if let Some(q) = query {
        q.strip_hidden(&mut r.schema, &mut r.rows);
    }
    Ok(Answer::Rows(r))
}

/// Execute a query when it is its turn.
fn run_plan(shared: &Shared, db: &Database, plan: &ValidatedPlan, cancel: &Cancel, run: &Runner) -> Result<QueryResult, Failure> {
    let r = shared.gate.run(cancel, |running, token| run(plan, db, running, token));
    shared.tables.trim(shared.options.cache_bytes);
    let r = r.map_err(|e| stopped(shared, e))?;
    let limit = shared.options.max_result_rows;
    if r.rows.len() > limit {
        return Err(Failure::new("limit", format!("the result has {} rows, the limit is {limit}", r.rows.len())));
    }
    Ok(r)
}
