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
}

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

/// Kind, payload length and payload checksum of a valid head at `at`.
fn head_at(log: &[u8], at: usize, salt: u64) -> Option<(u32, u64, u32)> {
    let h: &[u8; HEAD] = log.get(at..)?.first_chunk()?;
    let mut b = Bytes(h);
    let (kind, len, payload_crc, crc) = (b.u32().ok()?, b.u64().ok()?, b.u32().ok()?, b.u32().ok()?);
    let valid = (kind == FRAME || kind == SEAL && len == 0) && crc == head_crc(h, salt, at as u64);
    valid.then_some((kind, len, payload_crc))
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
    let (mut at, mut payloads) = (HEADER, Vec::new());
    // Where the last intact frame ends, and where to look for later writes.
    let (kept, behind) = loop {
        match head_at(log, at, salt) {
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
    if (behind..log.len()).any(|p| head_at(log, p, salt).is_some()) {
        return corrupt(format!("log is damaged at byte {at}, before intact entries"));
    }
    let discarded = log.len().saturating_sub(kept) as u64;
    Ok(Scan { payloads, sealed: kept > at && discarded == 0, discarded, salt, end: at })
}

pub(crate) fn read(dir: &dyn Dir, name: &str) -> Result<Vec<u8>> {
    let (reader, len) = read_existing(dir, name)?;
    let mut bytes = Vec::new();
    reader.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl Log {
    /// Start a log with the entries of `kept`. The caller must still sync the
    /// directory.
    pub fn create(dir: &dyn Dir, name: &str, id: u64, kept: &[(u64, Vec<u8>)]) -> Result<Log> {
        let salt = RandomState::new().hash_one(id);
        let mut b = MAGIC.to_vec();
        b.extend(VERSION.to_le_bytes());
        b.extend(id.to_le_bytes());
        b.extend(salt.to_le_bytes());
        b.extend(crc32c(&b).to_le_bytes());
        for (_, payload) in kept {
            b.extend(make_head(FRAME, payload, salt, b.len() as u64));
            b.extend(payload);
        }
        let end = b.len() as u64;
        b.extend(make_head(SEAL, &[], salt, end));
        let mut file = dir.create(name)?;
        file.write_at(0, &b)?;
        file.sync()?;
        Ok(Log { file, salt, end })
    }

    /// Continue a scanned log.
    pub fn resume(dir: &dyn Dir, name: &str, log: &[u8], scan: &Scan) -> Result<Log> {
        let mut out = Log { file: dir.open(name)?, salt: scan.salt, end: scan.end as u64 };
        if !scan.sealed {
            out.file.set_len(out.end)?;
            // The last frame may never have been synced, or its sync may have
            // failed, after which some systems drop the pages from their list of
            // unwritten ones. Writing it again puts it back on that list.
            let last = scan.payloads.last().map_or(0, |p| p.start - HEAD);
            out.file.write_at(last as u64, &log[last..scan.end])?;
            out.file.sync()?;
            out.seal()?;
        }
        Ok(out)
    }

    fn seal(&mut self) -> Result<()> {
        Ok(self.file.write_at(self.end, &make_head(SEAL, &[], self.salt, self.end))?)
    }

    /// Returns once the entry is durable. `frame` is `HEAD` spare bytes, then the payload.
    pub fn append(&mut self, mut frame: Vec<u8>) -> Result<()> {
        let head = make_head(FRAME, &frame[HEAD..], self.salt, self.end);
        frame[..HEAD].copy_from_slice(&head);
        self.file.write_at(self.end, &frame)?;
        self.file.sync()?;
        self.end += frame.len() as u64;
        self.seal()
    }

    /// Bytes of entries.
    pub fn len(&self) -> u64 {
        self.end - HEADER as u64
    }
}
