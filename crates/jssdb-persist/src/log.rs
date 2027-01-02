//! The write-ahead log.
//!
//! A 32-byte header, then frames. A frame is a 20-byte head and a payload. The
//! head's checksum also covers the log's random salt and the head's position, so
//! a head is only valid where it was written, in the log it was written to.
//!
//! After a frame is synced, a *seal* (a head without payload) is written behind
//! it, unsynced, and the next frame overwrites it. A seal therefore proves that
//! everything before it had reached the disk. Any valid head behind a broken
//! frame means damage; a broken frame with nothing behind it is a torn write.

use crate::dir::{Dir, DirFile};
use crate::format::{Bytes, corrupt, crc32c};
use crate::{Error, Recovery, Result, VERSION, read_existing};
use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use std::io::Read;
use std::ops::Range;

const MAGIC: &[u8; 8] = b"JSSDBLOG";
const HEADER: usize = 32;
pub(crate) const HEAD: usize = 20;
const FRAME: u32 = u32::from_le_bytes(*b"JFRM");
const SEAL: u32 = u32::from_le_bytes(*b"JEND");

pub(crate) struct Log {
    file: Box<dyn DirFile>,
    salt: u64,
    /// Where the next frame goes. All before it is synced.
    end: u64,
    /// What is before `end`, back to where the failed write of a block could begin. See `undo`.
    tail: Vec<u8>,
}

/// No common file system has larger blocks.
const BLOCK: u64 = 1 << 16;

fn make_head(kind: u32, payload: &[u8], salt: u64, at: u64) -> [u8; HEAD] {
    let mut h = [0; HEAD];
    h[..4].copy_from_slice(&kind.to_le_bytes());
    h[4..12].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    h[12..16].copy_from_slice(&crc32c(payload).to_le_bytes());
    let crc = head_crc(&h, salt, at);
    h[16..].copy_from_slice(&crc.to_le_bytes());
    h
}

fn head_crc(head: &[u8; HEAD], salt: u64, at: u64) -> u32 {
    let mut b = [0; 32];
    b[..16].copy_from_slice(&head[..16]);
    b[16..24].copy_from_slice(&salt.to_le_bytes());
    b[24..].copy_from_slice(&at.to_le_bytes());
    crc32c(&b)
}

/// What the salt contributes to the checksum of every head, wherever it is: a
/// CRC of the exclusive or of messages is the exclusive or of their CRCs, up to
/// a constant.
fn mark_of(salt: u64) -> u32 {
    head_crc(&[0; HEAD], salt, 0) ^ head_crc(&[0; HEAD], 0, 0)
}

/// Kind, payload length and payload checksum of what may be a head at `at`, and
/// the mark of the log it would belong to.
fn candidate(log: &[u8], at: usize) -> Option<((u32, u64, u32), u32)> {
    let h: &[u8; HEAD] = log.get(at..)?.first_chunk()?;
    let mut b = Bytes(h);
    let (kind, len, payload_crc, crc) = (b.u32().ok()?, b.u64().ok()?, b.u32().ok()?, b.u32().ok()?);
    let possible = kind == FRAME || kind == SEAL && len == 0;
    possible.then(|| ((kind, len, payload_crc), crc ^ head_crc(h, 0, at as u64)))
}

/// Kind, payload length and payload checksum of a valid head at `at`.
fn head_at(log: &[u8], at: usize, mark: u32) -> Option<(u32, u64, u32)> {
    candidate(log, at).filter(|(_, m)| *m == mark).map(|(head, _)| head)
}

/// Whether an intact frame or seal of this log is at `at` that was written to another place. No torn
/// write leaves one, so bytes before it were inserted or are missing.
fn moved(log: &[u8], at: usize, mark: u32) -> bool {
    let Some(((_, len, payload_crc), _)) = candidate(log, at) else { return false };
    let from = at + HEAD;
    let end = usize::try_from(len).ok().and_then(|n| from.checked_add(n)).filter(|e| *e <= log.len());
    if end.is_none_or(|e| crc32c(&log[from..e]) != payload_crc) {
        return false;
    }
    let head: &[u8; HEAD] = log[at..from].try_into().expect("a whole head");
    let crc = u32::from_le_bytes(head[16..].try_into().expect("4 bytes")) ^ mark;
    // Seldom gets here, so it may take as long as reading the log.
    (HEADER..log.len() * 2).any(|p| p != at && head_crc(head, 0, p as u64) == crc)
}

/// The intact content of a log.
pub(crate) struct Scan {
    pub payloads: Vec<Range<usize>>,
    /// The log ends in a seal, so nothing is missing from it.
    pub sealed: bool,
    /// Bytes of an unfinished write.
    pub discarded: u64,
    salt: u64,
    end: usize,
}

impl Scan {
    pub fn recovery(&self) -> Recovery {
        Recovery { replayed: self.payloads.len(), discarded_bytes: self.discarded, sealed: self.sealed }
    }
}

pub(crate) fn scan(log: &[u8], id: u64) -> Result<Scan> {
    let mut b = Bytes(log);
    if b.take(8)? != MAGIC {
        return corrupt("not a log");
    }
    let version = b.u32()?;
    if version != VERSION {
        return Err(Error::Version(version));
    }
    let (got, salt) = (b.u64()?, b.u64()?);
    if b.u32()? != crc32c(&log[..HEADER - 4]) || got != id {
        return corrupt("log header is damaged");
    }
    let (mut at, mut payloads, mark) = (HEADER, Vec::new(), mark_of(salt));
    // Where the last intact frame ends, and where to look for later writes.
    let (kept, behind) = loop {
        match head_at(log, at, mark) {
            Some((FRAME, len, crc)) => {
                let end = usize::try_from(len).ok().and_then(|n| (at + HEAD).checked_add(n));
                let Some(end) = end.filter(|e| *e <= log.len()) else { break (at, log.len()) };
                if crc32c(&log[at + HEAD..end]) != crc {
                    break (at, end);
                }
                payloads.push(at + HEAD..end);
                at = end;
            }
            Some(_) => break (at + HEAD, at + HEAD),
            None => break (at, at + 1),
        }
    };
    // Where bytes are missing, what came behind a broken frame now begins inside of it. Nothing
    // came behind a seal.
    let shifted = || kept == at && (at + 1..log.len()).any(|p| moved(log, p, mark));
    if (behind..log.len()).any(|p| head_at(log, p, mark).is_some()) || shifted() {
        return corrupt(format!("log is damaged at byte {at}, before intact entries"));
    }
    let discarded = log.len().saturating_sub(kept) as u64;
    Ok(Scan { payloads, sealed: kept > at && discarded == 0, discarded, salt, end: at })
}

/// What can be read of a damaged log.
#[derive(Default)]
pub(crate) struct Fragments {
    /// The payloads of all intact entries, in order.
    pub payloads: Vec<Range<usize>>,
    /// The bytes behind the header that belong to neither an intact entry nor
    /// the end mark, ascending and not adjacent.
    pub lost: Vec<Range<usize>>,
    /// The file ends in an intact end mark.
    pub sealed: bool,
}

/// The mark of a log whose header may be damaged. At least two of its salt and
/// its heads must agree on it.
fn find_mark(log: &[u8]) -> Option<u32> {
    let salt = log.get(20..28).map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")));
    let stored = log.get(28..HEADER).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")));
    let by_salt = salt.map(mark_of);
    if stored.is_some_and(|crc| crc == crc32c(&log[..HEADER - 4])) {
        return by_salt;
    }
    let mut votes: BTreeMap<u32, usize> = by_salt.map(|m| (m, 1)).into_iter().collect();
    for (_, mark) in (HEADER..log.len()).filter_map(|p| candidate(log, p)) {
        *votes.entry(mark).or_default() += 1;
    }
    votes.into_iter().filter(|(_, n)| *n > 1).max_by_key(|(_, n)| *n).map(|(mark, _)| mark)
}

/// Read a log whether it is damaged or not, and go on behind any damage.
pub(crate) fn fragments(log: &[u8]) -> Fragments {
    let mut out = Fragments::default();
    let mark = find_mark(log);
    let mut at = HEADER;
    while at < log.len() {
        let head = mark.and_then(|m| head_at(log, at, m));
        out.sealed = false;
        let next = match head {
            Some((FRAME, len, crc)) => {
                let end = usize::try_from(len).ok().and_then(|n| (at + HEAD).checked_add(n));
                let end = end.filter(|e| *e <= log.len());
                if let Some(end) = end.filter(|e| crc32c(&log[at + HEAD..*e]) == crc) {
                    out.payloads.push(at + HEAD..end);
                    at = end;
                    continue;
                }
                end.unwrap_or(log.len())
            }
            Some(_) => {
                at += HEAD;
                out.sealed = at == log.len();
                continue;
            }
            None => {
                let found = mark.and_then(|m| (at + 1..log.len()).find(|p| head_at(log, *p, m).is_some()));
                found.unwrap_or(log.len())
            }
        };
        match out.lost.last_mut() {
            Some(l) if l.end == at => l.end = next,
            _ => out.lost.push(at..next),
        }
        at = next;
    }
    out
}

pub(crate) fn read(dir: &dyn Dir, name: &str) -> Result<Vec<u8>> {
    let (reader, len) = read_existing(dir, name)?;
    let mut bytes = Vec::new();
    reader.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl Log {
    /// Start a log with some entries. The caller must still sync the directory.
    pub fn create<'a>(dir: &dyn Dir, name: &str, id: u64, payloads: impl Iterator<Item = &'a [u8]>) -> Result<Log> {
        let salt = RandomState::new().hash_one(id);
        let mut b = MAGIC.to_vec();
        b.extend(VERSION.to_le_bytes());
        b.extend(id.to_le_bytes());
        b.extend(salt.to_le_bytes());
        b.extend(crc32c(&b).to_le_bytes());
        for payload in payloads {
            b.extend(make_head(FRAME, payload, salt, b.len() as u64));
            b.extend(payload);
        }
        let end = b.len() as u64;
        b.extend(make_head(SEAL, &[], salt, end));
        let mut file = dir.create(name)?;
        file.write_at(0, &b)?;
        file.sync()?;
        let mut log = Log { file, salt, end, tail: vec![] };
        log.keep_tail(&b[..end as usize]);
        Ok(log)
    }

    /// Continue a scanned log.
    pub fn resume(dir: &dyn Dir, name: &str, log: &[u8], scan: &Scan) -> Result<Log> {
        let mut out = Log { file: dir.open(name)?, salt: scan.salt, end: scan.end as u64, tail: vec![] };
        out.keep_tail(&log[..scan.end]);
        if !scan.sealed {
            out.file.set_len(out.end)?;
            // The last frame may never have been synced, or its sync may have
            // failed, after which some systems drop the pages from their list of
            // unwritten ones. Writing it again puts it back on that list. The same goes
            // for what stands before it in its block, which shares a page with it or which
            // an `undo` that failed had written again.
            let last = scan.payloads.last().map_or(0, |p| p.start - HEAD);
            let last = last - last % BLOCK as usize;
            out.file.write_at(last as u64, &log[last..scan.end])?;
            out.file.sync()?;
            // This one needs room, and a full disk must not keep anybody from reading.
            let _ = out.seal();
        }
        Ok(out)
    }

    /// Remember the start of the block in which the next frame begins. `written` ends at `end`.
    fn keep_tail(&mut self, written: &[u8]) {
        let len = (self.end % BLOCK) as usize;
        match written.len().checked_sub(len) {
            Some(from) => self.tail = written[from..].to_vec(),
            None => self.tail.extend_from_slice(written),
        }
    }

    /// Take back what a failed `append` may have left. After an error this may be tried again. An entry that was
    /// taken back is not there after a crash either.
    pub fn undo(&mut self) -> Result<()> {
        self.file.set_len(self.end)?;
        // The failed write or sync may also have hit the acknowledged bytes in the same block, see `resume`.
        self.file.write_at(self.end - self.tail.len() as u64, &self.tail)?;
        self.file.sync()?;
        let _ = self.seal();
        Ok(())
    }

    fn seal(&mut self) -> Result<()> {
        Ok(self.file.write_at(self.end, &make_head(SEAL, &[], self.salt, self.end))?)
    }

    /// Returns once the entry is durable. `frame` is `HEAD` spare bytes, then the payload.
    pub fn append(&mut self, frame: &mut [u8]) -> Result<()> {
        let head = make_head(FRAME, &frame[HEAD..], self.salt, self.end);
        frame[..HEAD].copy_from_slice(&head);
        self.file.write_at(self.end, frame)?;
        self.file.sync()?;
        self.end += frame.len() as u64;
        self.keep_tail(frame);
        // The entry is durable. Without its mark it only looks as if the process had died here.
        let _ = self.seal();
        Ok(())
    }

    /// Where the acknowledged entries end, and the mark that belongs there.
    pub fn sealed_end(&self) -> (u64, Vec<u8>) {
        (self.end, make_head(SEAL, &[], self.salt, self.end).to_vec())
    }

    /// Bytes of entries.
    pub fn len(&self) -> u64 {
        self.end - HEADER as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dir::RealDir;

    #[test]
    fn what_is_written_again_is_what_was_there() {
        let path = std::env::temp_dir().join(format!("jssdb-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let dir = RealDir::open(&path).unwrap();
        let mut log = Log::create(&dir, "l", 1, [&[7; 90_000][..]].into_iter()).unwrap();
        for round in 0..40_u8 {
            let mut frame = vec![round; HEAD + [3, 20_000, 200_000][round as usize % 3]];
            log.append(&mut frame).unwrap();
            if round % 8 == 0 {
                log = Log::resume(&dir, "l", &read(&dir, "l").unwrap(), &scan(&read(&dir, "l").unwrap(), 1).unwrap()).unwrap();
            }
            let (bytes, end) = (read(&dir, "l").unwrap(), log.end as usize);
            assert_eq!(log.tail, bytes[end - end % BLOCK as usize..end]);
            // An entry that was written, but not acknowledged, and damage in the same block.
            let mut more = vec![9; HEAD + 500];
            let (before, head) = (end, make_head(FRAME, &more[HEAD..], log.salt, log.end));
            more[..HEAD].copy_from_slice(&head);
            log.file.write_at(log.end, &more).unwrap();
            log.file.write_at(log.end - log.tail.len() as u64, &vec![0; log.tail.len()]).unwrap();
            log.undo().unwrap();
            assert_eq!(read(&dir, "l").unwrap()[..before], bytes[..before]);
            assert_eq!(read(&dir, "l").unwrap().len(), before + HEAD);
        }
        drop(dir);
        std::fs::remove_dir_all(&path).unwrap();
    }

    #[test]
    fn a_log_whose_bytes_have_moved_is_damaged() {
        let path = std::env::temp_dir().join(format!("jssdb-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let dir = RealDir::open(&path).unwrap();
        let entries: Vec<Vec<u8>> = (1..6).map(|n| vec![n; 300]).collect();
        drop(Log::create(&dir, "l", 1, entries.iter().map(Vec::as_slice)).unwrap());
        let whole = read(&dir, "l").unwrap();
        for at in (HEADER..whole.len() - HEAD).step_by(7) {
            for bytes in [[&whole[..at], b"x", &whole[at..]].concat(), [&whole[..at], &whole[at + 1..]].concat(), [&whole[..at], &[0; 700], &whole[at..]].concat()] {
                assert!(scan(&bytes, 1).is_err(), "{at}");
            }
            // What a crash leaves is no damage, neither with an entry of another log in it.
            assert!(scan(&whole[..at], 1).is_ok(), "{at}");
        }
        let other = whole[HEADER..HEADER + 340].to_vec();
        drop(Log::create(&dir, "m", 1, [&other[..], &other].into_iter()).unwrap());
        let mut torn = read(&dir, "m").unwrap();
        torn[HEADER + HEAD + 1] ^= 1;
        torn.truncate(HEADER + HEAD + 340);
        assert!(scan(&torn, 1).is_ok());
        drop(dir);
        std::fs::remove_dir_all(&path).unwrap();
    }
}
