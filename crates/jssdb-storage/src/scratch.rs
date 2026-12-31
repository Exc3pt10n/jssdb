//! Temporary files for what does not fit into memory.

use jssdb_types::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// A file without a name that several threads use. It is gone as soon as it is closed, whatever ends the process.
pub struct Scratch {
    file: File,
    end: AtomicU64,
}

pub(crate) fn failed(e: io::Error) -> Error {
    Error::Storage(format!("cannot use a temporary file: {e}"))
}

impl Scratch {
    /// In `dir`, or in the directory of the system for such files if that does not work.
    pub fn new(dir: Option<&Path>) -> Result<Self> {
        // Somebody may only be allowed to read the database.
        let own = dir.map(Scratch::create);
        let file = match own {
            Some(Ok(f)) => f,
            _ => Scratch::create(&std::env::temp_dir()).map_err(failed)?,
        };
        Ok(Scratch { file, end: AtomicU64::new(0) })
    }

    fn create(dir: &Path) -> io::Result<File> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = dir.join(format!("jssdb-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            /// To read, write and delete it.
            const ACCESS: u32 = 0x8000_0000 | 0x4000_0000 | 0x0001_0000;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            options.access_mode(ACCESS).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
        }
        let file = options.open(&path)?;
        #[cfg(not(windows))]
        std::fs::remove_file(&path)?;
        Ok(file)
    }

    /// Returns where the bytes are.
    pub fn write(&self, mut bytes: &[u8]) -> Result<u64> {
        let start = self.end.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let mut at = start;
        while !bytes.is_empty() {
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::write_at(&self.file, bytes, at);
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_write(&self.file, bytes, at);
            match n {
                Ok(0) => return Err(failed(io::ErrorKind::WriteZero.into())),
                Ok(n) => (bytes, at) = (&bytes[n..], at + n as u64),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(failed(e)),
            }
        }
        Ok(start)
    }

    pub fn read(&self, mut at: u64, len: usize) -> Result<Vec<u8>> {
        let (mut out, mut done) = (vec![0; len], 0);
        while done < len {
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::read_at(&self.file, &mut out[done..], at);
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_read(&self.file, &mut out[done..], at);
            match n {
                Ok(0) => return Err(failed(io::ErrorKind::UnexpectedEof.into())),
                Ok(n) => (done, at) = (done + n, at + n as u64),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(failed(e)),
            }
        }
        Ok(out)
    }
}
