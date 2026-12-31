//! A directory in memory, and servers that store their tables there.
#![allow(dead_code)]

use jssdb_execution::{Backend, Limits, execute_with};
use jssdb_persist::{Dir, DirFile, ReadAt, Store};
use jssdb_server::{Options, Runner, ServerHandle, Writes, serve_writes};
use jssdb_storage::load_csv;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

pub const SOON: Duration = Duration::from_secs(20);

/// Called when a file is to be made durable.
pub type OnSync = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;

/// A directory in memory that outlives its stores.
#[derive(Clone, Default)]
pub struct Disk {
    pub files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    on_sync: Arc<Mutex<Option<OnSync>>>,
}

pub struct Open(Disk, String);

/// What a file contained when it was opened. Table files never change.
struct Content(Vec<u8>);

impl ReadAt for Content {
    fn read_at(&self, offset: u64, mut out: &mut [u8]) -> io::Result<usize> {
        out.write(&self.0[offset as usize..])
    }
}

impl Disk {
    pub fn on_sync(&self, f: impl Fn() -> io::Result<()> + Send + Sync + 'static) {
        *self.on_sync.lock().unwrap() = Some(Arc::new(f));
    }
    pub fn store(&self) -> Store {
        Store::open_in(Box::new(self.clone())).unwrap()
    }
}

impl Dir for Disk {
    fn list(&self) -> io::Result<Vec<String>> {
        Ok(self.files.lock().unwrap().keys().cloned().collect())
    }
    fn read(&self, name: &str) -> io::Result<(Box<dyn Read>, u64)> {
        let bytes = self.files.lock().unwrap().get(name).cloned().ok_or(io::ErrorKind::NotFound)?;
        let len = bytes.len() as u64;
        Ok((Box::new(io::Cursor::new(bytes)), len))
    }
    fn open_to_read(&self, name: &str) -> io::Result<(Box<dyn ReadAt>, u64)> {
        let bytes = self.files.lock().unwrap().get(name).cloned().ok_or(io::ErrorKind::NotFound)?;
        let len = bytes.len() as u64;
        Ok((Box::new(Content(bytes)), len))
    }
    /// So that small tables are treated like large ones.
    fn read_at_once(&self) -> u64 {
        0
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        self.files.lock().unwrap().insert(name.into(), vec![]);
        self.open(name)
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        Ok(Box::new(Open(self.clone(), name.into())))
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let mut files = self.files.lock().unwrap();
        let bytes = files.remove(from).ok_or(io::ErrorKind::NotFound)?;
        files.insert(to.into(), bytes);
        Ok(())
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        self.files.lock().unwrap().remove(name).map(|_| ()).ok_or(io::ErrorKind::NotFound.into())
    }
    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

impl DirFile for Open {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut files = self.0.files.lock().unwrap();
        let file = files.get_mut(&self.1).unwrap();
        let end = offset as usize + bytes.len();
        file.resize(file.len().max(end), 0);
        file[offset as usize..end].copy_from_slice(bytes);
        Ok(())
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.0.files.lock().unwrap().get_mut(&self.1).unwrap().resize(len as usize, 0);
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        let f = self.0.on_sync.lock().unwrap().clone();
        f.map_or(Ok(()), |f| f())
    }
}

/// Table `t` holds k = 1..=4 with v = 100 each, `big` has 200,000 rows.
pub fn disk() -> Disk {
    let disk = Disk::default();
    let mut store = disk.store();
    store.create_table("t", load_csv("k:i64,v:i64,s:utf8?\n1,100,a\n2,100,\n3,100,b\n4,100,a\n").unwrap()).unwrap();
    let rows: String = (0..200_000).map(|i| format!("{i},{}\n", i % 97)).collect();
    store.create_table("big", load_csv(&format!("i:i64,k:i64\n{rows}")).unwrap()).unwrap();
    disk
}

pub fn vectorized() -> Runner {
    Box::new(|p, db, _, cancel| execute_with(p, db, Backend::Vectorized(Default::default()), Limits::default(), cancel))
}

/// Forgets all columns that can be read again after each query, which nobody should notice.
pub fn start_with(disk: &Disk, options: Options, read: Runner, write: Runner) -> ServerHandle {
    let options = Options { cache_bytes: 0, ..options };
    serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes(disk, write), options, read).unwrap()
}

pub fn writes(disk: &Disk, run: Runner) -> Writes {
    let (changed, checkpoint_failed) = (Box::new(|_: &_, _: &_, _| {}), Box::new(|e: &_| panic!("{e}")));
    Writes { store: disk.store(), run, changed, checkpoint_at: None, checkpoint_failed, files: None }
}

/// A server that makes a checkpoint as soon as it is worth it.
pub fn start_with_checkpoints(disk: &Disk, read: Runner, failed: mpsc::Sender<String>) -> ServerHandle {
    let checkpoint_failed = Box::new(move |e: &_| failed.send(format!("{e}")).unwrap());
    let writes = Writes { checkpoint_at: Some(1), checkpoint_failed, ..writes(disk, vectorized()) };
    serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes, Options { cache_bytes: 0, ..Options::default() }, read).unwrap()
}

pub fn start(disk: &Disk, options: Options) -> ServerHandle {
    start_with(disk, options, vectorized(), vectorized())
}

pub fn assert_error(answer: &[String], want: &str) {
    assert!(answer.len() == 1 && answer[0].starts_with(&format!("ERROR {want}")), "{answer:?}, not {want}");
}
