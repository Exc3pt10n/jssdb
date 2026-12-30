//! The queries being executed or waiting for it, and what stops them: their client
//! leaving, or the server shutting down.

use jssdb_types::Cancel;
use std::io::{self, ErrorKind};
use std::net::TcpStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A client that closed only its sending side looks just like one that is gone, until
/// something is sent to it. It has this long to get the answer.
const GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Running {
    list: Mutex<List>,
    changed: Condvar,
}

#[derive(Default)]
struct List {
    stopped: bool,
    /// The watcher sleeps until woken, because there was nothing to watch.
    idle: bool,
    queries: Vec<Query>,
}

struct Query {
    client: Arc<TcpStream>,
    cancel: Cancel,
    /// Since when the client is known to send nothing more.
    ended: Option<Instant>,
}

/// Takes the query off the list, even if it panics.
pub struct Entry<'a> {
    running: &'a Running,
    client: &'a Arc<TcpStream>,
}

impl Drop for Entry<'_> {
    fn drop(&mut self) {
        // Once this has the lock, the watcher no longer touches the socket.
        self.running.list().queries.retain(|q| !Arc::ptr_eq(&q.client, self.client));
    }
}

impl Running {
    fn list(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fire `cancel` if the client leaves or the server stops before the entry is
    /// dropped. A connection runs one query at a time.
    pub fn enter<'a>(&'a self, client: &'a Arc<TcpStream>, cancel: Cancel) -> Entry<'a> {
        let mut list = self.list();
        if list.stopped {
            cancel.cancel();
        }
        list.queries.push(Query { client: client.clone(), cancel, ended: None });
        // Not on every query: waking a thread takes longer than a short query.
        if std::mem::take(&mut list.idle) {
            self.changed.notify_one();
        }
        Entry { running: self, client }
    }

    /// Stop all queries, later ones as well, and end `watch`.
    pub fn stop(&self) {
        let mut list = self.list();
        list.stopped = true;
        list.queries.iter().for_each(|q| q.cancel.cancel());
        self.changed.notify_one();
    }

    /// Look after the clients until `stop`. One thread does this for all connections,
    /// so that a query shorter than `every` costs no more than an entry in the list.
    pub fn watch(&self, every: Duration) {
        let mut list = self.list();
        while !list.stopped {
            list.idle = list.queries.is_empty();
            if list.idle {
                list = self.changed.wait(list).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            list = self.changed.wait_timeout(list, every).unwrap_or_else(PoisonError::into_inner).0;
            list.queries.iter_mut().for_each(Query::look);
        }
    }
}

impl Query {
    fn look(&mut self) {
        let gone = match peek(&self.client) {
            // The next request, which must wait its turn. It hides a disconnect.
            Ok(1..) => false,
            Ok(0) => self.ended.get_or_insert_with(Instant::now).elapsed() >= GRACE,
            Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
        };
        if gone {
            self.cancel.cancel();
        }
    }
}

/// Is there input? Neither waits nor consumes. The connection's own thread is busy with
/// the query, so nobody notices that the socket is briefly non-blocking.
fn peek(client: &TcpStream) -> io::Result<usize> {
    client.set_nonblocking(true)?;
    let n = client.peek(&mut [0]);
    client.set_nonblocking(false)?;
    n
}
