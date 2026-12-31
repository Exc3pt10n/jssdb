//! The files that statements load. Whoever sends a statement could otherwise read whatever the server
//! can, so a statement names files in one directory only.

use jssdb_parquet::{is_parquet, read_parquet_in};
use jssdb_sql::{Format, Load};
use jssdb_storage::{CsvOptions, Room, Table, read_csv_in};
use jssdb_types::{Cancel, Error, Result};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

/// The directory with the files that clients may load.
pub(crate) struct Files(PathBuf);

impl Files {
    pub fn new(dir: &Path) -> io::Result<Files> {
        let about = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));
        let root = fs::canonicalize(dir).map_err(about)?;
        if !root.is_dir() {
            return Err(about(io::ErrorKind::NotADirectory.into()));
        }
        Ok(Files(root))
    }

    /// Open a file by its path in the directory. Links may not lead out of it.
    pub fn open(&self, path: &str) -> Result<File> {
        let refused = |why: &str| Err(Error::Storage(format!("cannot load '{}': {why}", shown(path))));
        let inside = Path::new(path);
        let plain = inside.components().next().is_some() && inside.components().all(|c| matches!(c, Component::Normal(_)));
        // On Windows a colon names a drive or a hidden part of a file.
        if !plain || cfg!(windows) && path.contains(':') {
            return refused("only paths inside the directory for files are allowed, without '..'");
        }
        let real = match fs::canonicalize(self.0.join(inside)) {
            Ok(real) => real,
            Err(e) => return refused(&e.to_string()),
        };
        if !real.starts_with(&self.0) {
            return refused("it is a link that leads out of the directory for files");
        }
        // Opening a pipe would wait for somebody who writes to it.
        match fs::metadata(&real) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return refused("it is not a regular file"),
            Err(e) => return refused(&e.to_string()),
        }
        File::open(&real).or_else(|e| refused(&e.to_string()))
    }
}

/// A path for a message.
fn shown(path: &str) -> String {
    let short: String = path.chars().take(200).collect();
    if short.len() < path.len() { short + "..." } else { short }
}

/// A file that cannot be read any more once the token has fired.
struct Stoppable<'a>(File, &'a Cancel);

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.1.check().map_err(io::Error::other)?;
        self.0.read(buf)
    }
}

impl Seek for Stoppable<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

/// Read what `load` wants from its file, which the caller has opened, and give it the columns of its table.
/// It is a Parquet file if the statement, its name or its content says so, and CSV otherwise.
/// What there is no `room` for stays on disk.
pub fn read_file(file: File, load: &Load, room: Room, cancel: &Cancel) -> Result<Table> {
    let content = read(file, load, room, cancel);
    // The loader only knows that it could not read on.
    cancel.check()?;
    let about = |e| match e {
        Error::Storage(m) => Error::Storage(format!("cannot load '{}': {m}", shown(&load.file.path))),
        e => e,
    };
    let table = content.and_then(|t| load.fit(t)).map_err(about)?;
    cancel.check()?;
    Ok(table)
}

fn read(mut file: File, load: &Load, room: Room, cancel: &Cancel) -> Result<Table> {
    let said = &load.file;
    let named = Path::new(&said.path).extension().is_some_and(|e| e.eq_ignore_ascii_case("parquet"));
    let parquet = match said.format {
        Some(f) => f == Format::Parquet,
        None => named || is_parquet(&file).unwrap_or(false),
    };
    if parquet {
        if said.header.is_some() || said.delimiter.is_some() {
            return Err(Error::Storage("HEADER and DELIMITER are for CSV files, and this is a Parquet file".into()));
        }
        return read_parquet_in(Stoppable(file, cancel), &jssdb_parquet::Options::default(), room);
    }
    let rewound = file.rewind();
    // What cannot be searched, such as a pipe, has not been read either.
    if let Err(e) = rewound && e.kind() != io::ErrorKind::NotSeekable {
        return Err(Error::Storage(e.to_string()));
    }
    let types = load.types();
    let options = CsvOptions { delimiter: said.delimiter.unwrap_or(b','), header: said.header.unwrap_or(true), types };
    read_csv_in(Stoppable(file, cancel), &options, room)
}
