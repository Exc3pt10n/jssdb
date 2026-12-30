//! A minimal query server for local use. Protocol and limits: `docs/server.md`.
//! It has no authentication, so it serves loopback addresses only.
#![forbid(unsafe_code)]

mod protocol;

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_jqir::{MAX_TEXT_BYTES, ValidatedPlan, validate};
use jssdb_storage::Database;
use protocol::{Failure, Language};
use std::io::{self, BufWriter, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// How often a connection waiting for input checks for a shutdown.
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub max_request_bytes: usize,
    /// Further connections are answered with `ERROR busy` and closed.
    pub max_connections: usize,
    /// Time in which a whole request must arrive, counted from the previous
    /// response. It therefore also limits how long a connection may be idle.
    pub read_timeout: Duration,
    /// Time a client may take to accept any single write.
    pub write_timeout: Duration,
    /// Larger results are an error; they are never cut short.
    pub max_result_rows: usize,
    pub backend: Backend,
    pub limits: Limits,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            max_request_bytes: MAX_TEXT_BYTES,
            max_connections: 32,
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            max_result_rows: 1_000_000,
            backend: Backend::Vectorized(VectorOptions::default()),
            limits: Limits::default(),
        }
    }
}

/// Start serving in background threads. Fails unless `listener` is bound to a
/// loopback address.
pub fn serve(listener: TcpListener, db: Arc<Database>, options: Options) -> io::Result<ServerHandle> {
    let run = move |p: &ValidatedPlan, db: &Database| execute(p, db, options.backend, options.limits);
    serve_with(listener, db, options, Box::new(run))
}

/// Executes a plan, from several threads at once.
pub type Runner = Box<dyn Fn(&ValidatedPlan, &Database) -> jssdb_types::Result<QueryResult> + Send + Sync>;

/// Like `serve`, but `run` executes the queries; `backend` and `limits` are ignored.
pub fn serve_with(
    listener: TcpListener,
    db: Arc<Database>,
    options: Options,
    run: Runner,
) -> io::Result<ServerHandle> {
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        let m = format!("refusing to serve on {addr}: there is no authentication, so only loopback is allowed");
        return Err(io::Error::new(ErrorKind::PermissionDenied, m));
    }
    let shared = Arc::new(Shared {
        db,
        run,
        options,
        stopping: AtomicBool::new(false),
        connections: Mutex::new(0),
        closed: Condvar::new(),
    });
    let s = shared.clone();
    let acceptor = thread::Builder::new().name("jssdb-accept".into()).spawn(move || accept(&listener, &s))?;
    Ok(ServerHandle { addr, shared, acceptor: Some(acceptor) })
}

/// Dropping the handle also shuts the server down.
pub struct ServerHandle {
    addr: SocketAddr,
    shared: Arc<Shared>,
    acceptor: Option<thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop accepting, close connections that are waiting for a request, let
    /// running queries finish and answer, and wait for all of that.
    pub fn shutdown(self) {}
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        if let Some(t) = self.acceptor.take() {
            // The acceptor blocks in accept(); a connection wakes it up.
            while !t.is_finished() {
                let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
                thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
        let mut open = self.shared.connections();
        while *open > 0 {
            open = self.shared.closed.wait(open).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct Shared {
    db: Arc<Database>,
    run: Runner,
    options: Options,
    stopping: AtomicBool,
    /// Number of open connections.
    connections: Mutex<usize>,
    /// Signalled whenever a connection ends.
    closed: Condvar,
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
    end: Instant,
    shared: &'a Shared,
}

impl Read for Input<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.shared.stopping() {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            let left = self.end.saturating_duration_since(Instant::now());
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

fn converse(stream: &TcpStream, shared: &Shared) -> io::Result<()> {
    let options = &shared.options;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(options.write_timeout))?;
    loop {
        let mut input = Input { stream, end: Instant::now() + options.read_timeout, shared };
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
                let answer = catch_unwind(AssertUnwindSafe(|| answer(shared, language, &text)))
                    .unwrap_or_else(|_| Err(Failure::new("internal", "the query crashed")));
                match answer {
                    Ok(r) => protocol::write_result(&mut out, &r)?,
                    Err(f) => protocol::write_error(&mut out, f.code, &f.message)?,
                }
            }
        }
        out.flush()?;
    }
}

/// Closing a socket with unread input resets it, and the client may then lose the
/// error message. So discard what is in flight, for a short time.
fn linger(stream: &TcpStream, shared: &Shared) -> io::Result<()> {
    stream.shutdown(Shutdown::Write)?;
    let mut input = Input { stream, end: Instant::now() + Duration::from_millis(500), shared };
    let mut sink = [0; 4096];
    while input.read(&mut sink)? > 0 {}
    Ok(())
}

fn answer(shared: &Shared, language: Language, text: &[u8]) -> Result<QueryResult, Failure> {
    let options = &shared.options;
    let db = &*shared.db;
    let Ok(text) = std::str::from_utf8(text) else {
        return Err(Failure::new("request", "the query is not valid UTF-8"));
    };
    let bad_plan = |e: jssdb_types::Error| Failure::new("plan", e.to_string());
    let (plan, query) = match language {
        Language::Sql => {
            let q = jssdb_sql::compile(text, db).map_err(|e| Failure::new("sql", e.to_string()))?;
            (q.plan.clone(), Some(q))
        }
        Language::Jqir => (jssdb_jqir::parse(text).map_err(bad_plan)?, None),
    };
    let plan = validate(plan, db).map_err(bad_plan)?;
    let mut r = (shared.run)(&plan, db)
        .map_err(|e| Failure::new("execution", e.to_string()))?;
    if r.rows.len() > options.max_result_rows {
        let m = format!("the result has {} rows, the limit is {}", r.rows.len(), options.max_result_rows);
        return Err(Failure::new("limit", m));
    }
    if let Some(q) = query {
        q.strip_hidden(&mut r.schema, &mut r.rows);
    }
    Ok(r)
}
