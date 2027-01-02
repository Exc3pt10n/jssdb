//! The few file operations the store needs, so that tests can make them fail.

use crate::{Error, Result};
use jssdb_storage::Handles;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// A flat directory. Names never contain a path separator.
pub trait Dir: Send + Sync {
    fn list(&self) -> io::Result<Vec<String>>;
    /// A reader from the start of the file, and the file's length.
    fn read(&self, name: &str) -> io::Result<(Box<dyn Read>, u64)>;
    /// A reader for any part of the file, and the file's length. It must go on working after the file is
    /// removed and after this directory is closed.
    fn open_to_read(&self, name: &str) -> io::Result<(Box<dyn ReadAt>, u64)>;
    /// The size up to which table files are read when the database is opened, instead of
    /// keeping them open and reading each column when it is needed.
    fn read_at_once(&self) -> u64 {
        1 << 20
    }
    /// Create the file, or empty an existing one.
    fn create(&self, name: &str) -> io::Result<Box<dyn DirFile>>;
    /// Open an existing file for writing.
    fn open(&self, name: &str) -> io::Result<Box<dyn DirFile>>;
    /// Replaces an existing `to`.
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    fn remove(&self, name: &str) -> io::Result<()>;
    /// Make creations, renames and removals durable.
    fn sync(&self) -> io::Result<()>;
    /// Keep `fixed` files, which never change, and copies of the `others` in the directory `to` below this one, durably and
    /// all at once. Files that are missing are left out, and an earlier `to` is replaced.
    fn keep(&self, _to: &str, _fixed: &[String], _others: &[String]) -> io::Result<()> {
        Ok(())
    }
}

/// A file that several threads read at once.
pub trait ReadAt: Send + Sync {
    /// Read some bytes from `offset` on. None are left if the result is 0.
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize>;
}

impl ReadAt for Handles {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        Handles::read_at(self, offset, out)
    }
}

pub trait DirFile: Send {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()>;
    fn set_len(&mut self, len: u64) -> io::Result<()>;
    /// Make contents and length durable.
    fn sync(&mut self) -> io::Result<()>;
}

/// The size from which a file gets more than one handle.
const SEVERAL_HANDLES: u64 = 16 << 20;

/// A directory on disk, locked against other stores while this value lives.
pub(crate) struct RealDir {
    path: PathBuf,
    /// `None` only when reading a directory without a lock file.
    lock: Option<File>,
}

impl Drop for RealDir {
    /// Closing the file is not enough: a process that this one is just starting shares it for
    /// a moment on Unix, and would keep the lock that long.
    fn drop(&mut self) {
        if let Some(lock) = &self.lock {
            let _ = lock.unlock();
        }
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        /// Needed to open a directory; flushing also needs write access.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options.write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    options.open(path)?.sync_all()
}

impl RealDir {
    pub fn open(path: &Path) -> Result<RealDir> {
        match std::fs::create_dir(path) {
            Ok(()) => {
                let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
                sync_directory(parent.unwrap_or(Path::new(".")))?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let mut options = OpenOptions::new();
        let lock = options.read(true).write(true).create(true).truncate(false).open(path.join(crate::LOCK))?;
        match lock.try_lock() {
            Ok(()) => Ok(RealDir { path: path.into(), lock: Some(lock) }),
            Err(TryLockError::WouldBlock) => Err(Error::Locked),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// For reading only: creates neither the directory nor the lock file. The
    /// lock is shared, so checks do not exclude one another. Without a lock file
    /// no store has the directory open, but one that opens it now is not kept out.
    pub fn open_to_read(path: &Path) -> Result<RealDir> {
        let lock = match File::open(path.join(crate::LOCK)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RealDir { path: path.into(), lock: None }),
            Err(e) => return Err(e.into()),
        };
        match lock.try_lock_shared() {
            Ok(()) => Ok(RealDir { path: path.into(), lock: Some(lock) }),
            Err(TryLockError::WouldBlock) => Err(Error::Locked),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl Dir for RealDir {
    fn list(&self) -> io::Result<Vec<String>> {
        let entries = std::fs::read_dir(&self.path)?;
        entries.map(|e| Ok(e?.file_name().to_string_lossy().into_owned())).collect()
    }
    fn read(&self, name: &str) -> io::Result<(Box<dyn Read>, u64)> {
        let f = File::open(self.path.join(name))?;
        let len = f.metadata()?.len();
        Ok((Box::new(f), len))
    }
    fn open_to_read(&self, name: &str) -> io::Result<(Box<dyn ReadAt>, u64)> {
        // On Windows, too, others may remove a file that is opened like this.
        let path = self.path.join(name);
        let f = File::open(&path)?;
        let len = f.metadata()?.len();
        // Few threads at a time read from a small file.
        let again = || if len < SEVERAL_HANDLES { Err(io::ErrorKind::Other.into()) } else { File::open(&path) };
        Ok((Box::new(Handles::new(f, again)), len))
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        Ok(Box::new(File::create(self.path.join(name))?))
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        Ok(Box::new(OpenOptions::new().write(true).open(self.path.join(name))?))
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        std::fs::rename(self.path.join(from), self.path.join(to))
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.path.join(name))
    }
    fn sync(&self) -> io::Result<()> {
        sync_directory(&self.path)
    }
    fn keep(&self, to: &str, fixed: &[String], others: &[String]) -> io::Result<()> {
        let remove = |dir: &Path| match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        let (new, to) = (self.path.join(format!("{to}.tmp")), self.path.join(to));
        remove(&new)?;
        // What is not complete only takes room, which may be what was missing.
        struct Unfinished<'a>(&'a Path);
        impl Drop for Unfinished<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(self.0);
            }
        }
        let _unfinished = Unfinished(&new);
        std::fs::create_dir(&new)?;
        for (name, is_fixed) in fixed.iter().map(|n| (n, true)).chain(others.iter().map(|n| (n, false))) {
            let (from, copy) = (self.path.join(name), new.join(name));
            // A second name costs neither time nor space, but not every file system has that.
            if is_fixed && std::fs::hard_link(&from, &copy).is_ok() {
                continue;
            }
            match std::fs::copy(&from, &copy) {
                Ok(_) => OpenOptions::new().write(true).open(&copy)?.sync_all()?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        sync_directory(&new)?;
        remove(&to)?;
        std::fs::rename(&new, &to)?;
        sync_directory(&self.path)
    }
}

impl DirFile for File {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.seek(SeekFrom::Start(offset))?;
        self.write_all(bytes)
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        File::set_len(self, len)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}
