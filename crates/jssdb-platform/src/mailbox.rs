//! Messages that were received and wait for the next run, in files. A broker of MQTT forgets a
//! message once it was confirmed, so it must be on the disk before that.
//!
//! The files are called after the number of their first message. New ones are written at the end of
//! the last file; a file whose messages are all stored in the database is deleted.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// A longer file is followed by another one.
const LONG: u64 = 8 << 20;

const IDENTITY: &str = "kennung";
const LOCK: &str = "sperre";
const STATE: &str = "zustand";
const SUBSCRIBED: &str = "angemeldet";
const END: &str = "nachrichten";

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    /// When it came, in microseconds since 1970, its topic and content, and the number that its
    /// sender uses until it is sure that the message has arrived once.
    Message { time: i64, topic: String, content: Vec<u8>, open: Option<u16> },
    /// Said again at the beginning of a file, because the one before may be deleted.
    Open(u16),
    /// The sender is sure, and may use the number for another message.
    Closed(u16),
    /// All such numbers are void.
    Forgotten,
    /// What somebody should know.
    Note(String),
}

pub struct Mailbox {
    dir: PathBuf,
}

/// Whoever may write. There is only one at a time, in all programs.
pub struct Writer {
    dir: PathBuf,
    _lock: File,
    file: File,
    length: u64,
    /// Number of the next entry.
    next: u64,
    pub open: BTreeSet<u16>,
}

/// FNV-1a. Finds an entry that was cut off by a crash.
fn sum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193))
}

fn encode(e: &Entry) -> Vec<u8> {
    let mut body = Vec::new();
    match e {
        Entry::Message { time, topic, content, open } => {
            body.push(1);
            body.extend(time.to_le_bytes());
            body.push(u8::from(open.is_some()));
            body.extend(open.unwrap_or(0).to_le_bytes());
            body.extend((topic.len() as u32).to_le_bytes());
            body.extend(topic.as_bytes());
            body.extend(content);
        }
        Entry::Closed(n) => {
            body.push(2);
            body.extend(n.to_le_bytes());
        }
        Entry::Open(n) => {
            body.push(5);
            body.extend(n.to_le_bytes());
        }
        Entry::Forgotten => body.push(3),
        Entry::Note(text) => {
            body.push(4);
            body.extend(text.as_bytes());
        }
    }
    [&(body.len() as u32).to_le_bytes()[..], &sum(&body).to_le_bytes(), &body].concat()
}

/// The entry at the beginning of `bytes` and its length, unless it is cut off or damaged.
fn decode(bytes: &[u8]) -> Option<(Entry, usize)> {
    let four = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let end = 8 + four(0)? as usize;
    let body = bytes.get(8..end).filter(|b| Some(sum(b)) == four(4))?;
    let (kind, rest) = body.split_first()?;
    let entry = match kind {
        1 => {
            let time = i64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
            let open = (rest.get(8)? == &1).then_some(u16::from_le_bytes(rest.get(9..11)?.try_into().ok()?));
            let topic = 15 + u32::from_le_bytes(rest.get(11..15)?.try_into().ok()?) as usize;
            Entry::Message { time, topic: String::from_utf8_lossy(rest.get(15..topic)?).into_owned(), content: rest[topic..].to_vec(), open }
        }
        2 => Entry::Closed(u16::from_le_bytes(rest.try_into().ok()?)),
        5 => Entry::Open(u16::from_le_bytes(rest.try_into().ok()?)),
        3 => Entry::Forgotten,
        4 => Entry::Note(String::from_utf8_lossy(rest).into_owned()),
        _ => return None,
    };
    Some((entry, end))
}

fn file_name(first: u64) -> String {
    format!("{first:020}.{END}")
}

impl Mailbox {
    pub fn at(dir: PathBuf) -> Mailbox {
        Mailbox { dir }
    }

    fn failed(&self, e: &io::Error) -> String {
        format!("{}: {e}", self.dir.display())
    }

    /// Tells this mailbox from one that was at the same place before.
    pub fn identity(&self) -> Result<String, String> {
        fs::read_to_string(self.dir.join(IDENTITY)).map_err(|e| self.failed(&e))
    }

    /// First number and path, in order.
    fn files(&self) -> Result<Vec<(u64, PathBuf)>, String> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|e| self.failed(&e))? {
            let path = entry.map_err(|e| self.failed(&e))?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if let Some(first) = name.strip_suffix(END).and_then(|n| n.strip_suffix('.')?.parse().ok()) {
                out.push((first, path));
            }
        }
        out.sort();
        Ok(out)
    }

    /// The entries from number `from` on, but not more than `most`, and the number after them.
    /// Those before are stored elsewhere by now, so their files go.
    pub fn read(&self, from: u64, most: usize) -> Result<(Vec<Entry>, u64), String> {
        let files = self.files()?;
        let (mut out, mut next) = (Vec::new(), from);
        if let Some((first, _)) = files.first().filter(|f| f.0 > from) {
            next = *first;
            out.push(Entry::Note(format!("{} empfangene Nachrichten fehlen. Wurde ein älterer Stand der Daten zurückgeholt?", first - from)));
        }
        for (i, (first, path)) in files.iter().enumerate() {
            if files.get(i + 1).is_some_and(|f| f.0 <= from) {
                fs::remove_file(path).map_err(|e| self.failed(&e))?;
                continue;
            }
            let bytes = fs::read(path).map_err(|e| self.failed(&e))?;
            let (mut at, mut number) = (0, *first);
            while let Some((entry, length)) = decode(&bytes[at..]) {
                if number >= next {
                    if out.len() == most {
                        return Ok((out, next));
                    }
                    out.push(entry);
                    next = number + 1;
                }
                (at, number) = (at + length, number + 1);
            }
            // Only the last file can grow while it is read.
            if at < bytes.len() && let Some((after, _)) = files.get(i + 1) {
                return Err(format!("{}: die Datei ist beschädigt, {} empfangene Nachrichten sind nicht lesbar", path.display(), after.saturating_sub(number)));
            }
        }
        Ok((out, next))
    }

    /// `None` if somebody else writes.
    pub fn write(&self) -> Result<Option<Writer>, String> {
        let failed = |e: io::Error| self.failed(&e);
        fs::create_dir_all(&self.dir).map_err(failed)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(self.dir.join(LOCK)).map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(e)) => return Err(failed(e)),
        }
        if !self.dir.join(IDENTITY).exists() {
            let mut id = [0; 8];
            getrandom::fill(&mut id).map_err(|e| e.to_string())?;
            let new = self.dir.join("kennung.neu");
            fs::write(&new, id.iter().map(|b| format!("{b:02x}")).collect::<String>()).map_err(failed)?;
            crate::users::patiently(|| fs::rename(&new, self.dir.join(IDENTITY))).map_err(failed)?;
        }
        let files = self.files()?;
        let (mut open, mut next) = (BTreeSet::new(), files.first().map_or(1, |f| f.0));
        let mut length = 0;
        for (first, path) in &files {
            let bytes = fs::read(path).map_err(failed)?;
            (length, next) = (0, *first);
            while let Some((entry, n)) = decode(&bytes[length..]) {
                note(&entry, &mut open);
                (length, next) = (length + n, next + 1);
            }
        }
        let path = files.last().map_or_else(|| self.dir.join(file_name(next)), |f| f.1.clone());
        // What a crash cut off was never confirmed, so it will come again.
        let mut file = OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(failed)?;
        file.set_len(length as u64).and_then(|()| file.seek(SeekFrom::End(0))).and_then(|_| settled(&self.dir)).map_err(failed)?;
        Ok(Some(Writer { dir: self.dir.clone(), _lock: lock, file, length: length as u64, next, open }))
    }

    /// Whether the broker knows the topic: nothing if it was never told, or whether that is sure.
    pub fn subscribed(&self) -> Option<bool> {
        fs::read_to_string(self.dir.join(SUBSCRIBED)).ok().map(|t| t == "ja")
    }

    pub fn set_subscribed(&self, sure: bool) -> Result<(), String> {
        fs::write(self.dir.join(SUBSCRIBED), if sure { "ja" } else { "unsicher" }).map_err(|e| self.failed(&e))
    }

    /// What keeps messages from coming, if whoever writes has said so.
    pub fn trouble(&self) -> Option<String> {
        fs::read_to_string(self.dir.join(STATE)).ok().filter(|t| !t.is_empty())
    }
}

/// A new file is only sure to be there after a crash once its folder is written too.
fn settled(dir: &Path) -> io::Result<()> {
    if cfg!(unix) { File::open(dir)?.sync_all() } else { Ok(()) }
}

fn note(e: &Entry, open: &mut BTreeSet<u16>) {
    match e {
        Entry::Message { open: Some(n), .. } | Entry::Open(n) => _ = open.insert(*n),
        Entry::Closed(n) => _ = open.remove(n),
        Entry::Forgotten => open.clear(),
        _ => {}
    }
}

impl Writer {
    /// They are on the disk when this returns.
    pub fn add(&mut self, entries: &[Entry]) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let failed = |e: io::Error| format!("{}: {e}", self.dir.display());
        let mut all: Vec<Entry> = Vec::new();
        if self.length > LONG {
            let path = self.dir.join(file_name(self.next));
            self.file = OpenOptions::new().create(true).append(true).open(path).and_then(|f| settled(&self.dir).map(|()| f)).map_err(failed)?;
            self.length = 0;
            all.extend(self.open.iter().map(|n| Entry::Open(*n)));
        }
        all.extend_from_slice(entries);
        let entries = &all;
        let bytes: Vec<u8> = entries.iter().flat_map(encode).collect();
        self.file.write_all(&bytes).and_then(|()| self.file.sync_data()).map_err(failed)?;
        self.length += bytes.len() as u64;
        self.next += entries.len() as u64;
        entries.iter().for_each(|e| note(e, &mut self.open));
        Ok(())
    }

    pub fn say(&self, trouble: &str) {
        // Only for the page and the log.
        let _ = fs::write(self.dir.join(STATE), trouble);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(n: u32, open: Option<u16>, size: usize) -> Entry {
        Entry::Message { time: i64::from(n), topic: format!("t/{n}"), content: vec![n as u8; size], open }
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jssdb-mailbox-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn what_a_crash_cut_off_is_dropped_and_nothing_else() {
        let dir = folder("cut");
        let all = [message(1, Some(7), 20), Entry::Closed(7), message(2, Some(8), 0), Entry::Note("ä".into()), Entry::Forgotten, message(3, Some(9), 3)];
        let whole: Vec<u8> = all.iter().flat_map(encode).collect();
        let ends: Vec<usize> = all.iter().scan(0, |at, e| { *at += encode(e).len(); Some(*at) }).collect();
        for cut in 0..=whole.len() {
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(file_name(1)), &whole[..cut]).unwrap();
            let left = ends.iter().filter(|e| **e <= cut).count();
            let m = Mailbox::at(dir.clone());
            assert_eq!(m.read(1, 100).unwrap(), (all[..left].to_vec(), left as u64 + 1));
            let mut w = m.write().unwrap().unwrap();
            w.add(&[message(4, None, 1)]).unwrap();
            assert_eq!(m.read(left as u64 + 1, 100).unwrap().0, [message(4, None, 1)], "cut at {cut}");
            assert_eq!(w.open.iter().copied().collect::<Vec<_>>(), match left { 1 => vec![7], 3 | 4 => vec![8], 6 => vec![9], _ => vec![] });
            assert!(m.write().unwrap().is_none(), "only one may write");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stored_files_go_and_open_numbers_stay() {
        let dir = folder("long");
        let m = Mailbox::at(dir.clone());
        let mut w = m.write().unwrap().unwrap();
        w.add(&[message(1, Some(3), LONG as usize)]).unwrap();
        for n in 2..5 {
            w.add(&[message(n, None, LONG as usize)]).unwrap();
        }
        drop(w);
        assert_eq!(m.files().unwrap().len(), 4);
        let (first, next) = m.read(1, 1).unwrap();
        assert_eq!((first.len(), next), (1, 2));
        let (mut rest, end) = m.read(next, 100).unwrap();
        rest.retain(|e| matches!(e, Entry::Message { .. }));
        assert_eq!(rest.len(), 3);
        assert_eq!(m.read(end, 100).unwrap(), (Vec::new(), end));
        assert_eq!(m.files().unwrap().len(), 1);
        let mut w = m.write().unwrap().unwrap();
        assert_eq!(w.open.first(), Some(&3));
        w.add(&[message(9, None, 1)]).unwrap();
        assert_eq!(m.read(end, 100).unwrap().0.last(), Some(&message(9, None, 1)));
        fs::remove_dir_all(dir).unwrap();
    }
}
