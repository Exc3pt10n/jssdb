//! The manifest names the files that make up the database and describes their
//! content. Replacing it is the commit point of every operation but `append` and `replace_rows`.

use crate::change::{LogEntry, put_ranges, ranges};
use crate::dir::Dir;
use crate::format::{BLOCK, Bytes, Layout, check_size, corrupt, crc32c};
use crate::format::{put_list, put_string, put_value, read_columns, total_size, write_plain};
use crate::piece::write_packed;
use crate::recover::{Recovered, Remains, recover};
use crate::{Error, MANIFEST, MANIFEST_COPY, MANIFEST_TMP, Result, VERSION, log};
use jssdb_storage::{Column, Table, each_column};
use jssdb_types::{Check, DataType, Field, Foreign, Key, Meaning, Rules, Schema, View, decimal, long};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::sync::Arc;

/// Of a manifest that describes compressed columns.
const VERSION_PACKED: u32 = 2;
/// Of a manifest with sections behind the tables. It is only used if there is something to say in them, so that other
/// databases can still be read by the builds that do not know it.
const VERSION_SECTIONS: u32 = 3;
/// A section with the views: their number, and for each its name, its text and the names of its columns.
const VIEWS: u8 = 1;
/// A section with the rules of tables: their number, and for each the name of the table and the four lists of `Rules`.
const RULES: u8 = 2;
const MAGIC: &[u8; 8] = b"JSSDBMAN";
/// Marks the table id of a log entry that removes rows. Builds from before there were such
/// entries take it for an unknown table and refuse the log.
const CHANGE: u64 = 1 << 63;
/// Begins a log entry that consists of several, which happen together. No file has this id, so a
/// build that does not know it refuses the log.
const GROUP: u64 = u64::MAX;
/// Bytes in front of each entry of a group.
pub(crate) const PART_HEAD: usize = 8;
/// The byte of a decimal type is this plus the scale.
const DECIMAL: u8 = 6;

/// Only from format version 3 on, because 0.2 takes it for damage.
const INSTANT: u8 = DECIMAL + decimal::MAX_SCALE + 1;
/// The same for decimals with more than 18 digits, plus the scale.
const LONG: u8 = INSTANT + 1;
const LAST: u8 = LONG + long::MAX_DIGITS;

fn type_byte(f: &Field) -> u8 {
    match (f.ty, f.meaning) {
        (DataType::Bool, _) => 0,
        (DataType::Int64, Meaning::Plain) => 1,
        (DataType::Float64, _) => 2,
        (DataType::Utf8, Meaning::Long(scale)) => LONG + scale,
        (DataType::Utf8, _) => 3,
        (DataType::Int64, Meaning::Date) => 4,
        (DataType::Int64, Meaning::Timestamp) => 5,
        (DataType::Int64, Meaning::Decimal(scale)) => DECIMAL + scale,
        (DataType::Int64, Meaning::Instant) => INSTANT,
        (DataType::Int64, Meaning::Long(_)) => unreachable!("only texts are long decimals"),
    }
}

/// The inverse of `type_byte`.
fn type_of(byte: u8) -> Option<(DataType, Meaning)> {
    Some(match byte {
        0 => (DataType::Bool, Meaning::Plain),
        1 => (DataType::Int64, Meaning::Plain),
        2 => (DataType::Float64, Meaning::Plain),
        3 => (DataType::Utf8, Meaning::Plain),
        4 => (DataType::Int64, Meaning::Date),
        5 => (DataType::Int64, Meaning::Timestamp),
        INSTANT => (DataType::Int64, Meaning::Instant),
        LONG..=LAST => (DataType::Utf8, Meaning::Long(byte - LONG)),
        _ => (DataType::Int64, Meaning::Decimal(byte.checked_sub(DECIMAL).filter(|s| *s <= decimal::MAX_SCALE)?)),
    })
}

/// A table file: its id, and everything needed to check and decode it.
#[derive(Clone)]
pub(crate) struct Entry {
    pub id: u64,
    pub schema: Schema,
    pub rows: u64,
    pub layouts: Vec<Layout>,
    /// Checksum of each `BLOCK` of the file.
    pub blocks: Vec<u32>,
    /// Those of the table, which are not in its file.
    pub rules: Option<Arc<Rules>>,
}

#[derive(Clone)]
pub(crate) struct Manifest {
    /// Greater than every id ever used for a table or log that was committed.
    pub next_id: u64,
    pub log: u64,
    pub tables: BTreeMap<String, Entry>,
    /// None has the name of a table.
    pub views: BTreeMap<String, View>,
}

pub(crate) fn table_file(id: u64) -> String {
    format!("table-{id}.dat")
}
pub(crate) fn log_file(id: u64) -> String {
    format!("log-{id}.wal")
}

/// Splits a stream into blocks and keeps their checksums.
struct BlockWriter<'a> {
    file: &'a mut dyn crate::dir::DirFile,
    offset: u64,
    buf: Vec<u8>,
    blocks: Vec<u32>,
}

impl BlockWriter<'_> {
    fn emit(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            self.file.write_at(self.offset, &self.buf)?;
            self.blocks.push(crc32c(&self.buf));
            self.offset += self.buf.len() as u64;
            self.buf.clear();
        }
        Ok(())
    }
}

impl Write for BlockWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(BLOCK - self.buf.len());
        self.buf.extend_from_slice(&bytes[..n]);
        if self.buf.len() == BLOCK {
            self.emit()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.emit()
    }
}

impl Entry {
    /// Write and sync the file. The caller must still sync the directory. Columns that are not loaded are read
    /// one after the other and not kept. Fails with `Corrupt` only if that finds damage.
    /// Those that take more than `room` bytes are never in memory as a whole.
    pub fn write(dir: &dyn Dir, id: u64, table: &Table, room: usize) -> Result<Entry> {
        let mut file = dir.create(&table_file(id))?;
        let mut w = BlockWriter { file: &mut *file, offset: 0, buf: Vec::new(), blocks: Vec::new() };
        let mut layouts = Vec::new();
        for c in table.columns() {
            if c.is_elsewhere() && c.heap_bytes() > room {
                layouts.push(write_packed(c, &mut w)?);
                c.rest(0);
            } else {
                layouts.push(write_packed(&c.fetch()?, &mut w)?);
            }
        }
        w.flush()?;
        let blocks = w.blocks;
        file.sync()?;
        Ok(Entry { id, schema: table.schema().clone(), rows: table.rows() as u64, layouts, blocks, rules: table.rules().cloned() })
    }

    /// The size that the file must have, if its description makes sense.
    pub fn size(&self) -> Option<u64> {
        let size = total_size(&self.schema, &self.layouts, self.rows);
        size.filter(|s| s.div_ceil(BLOCK as u64) == self.blocks.len() as u64)
    }

    /// About what the table takes in memory.
    pub fn plain_size(&self) -> Option<u64> {
        let mut sizes = self.schema.fields.iter().zip(&self.layouts).map(|(f, l)| l.plain_size(f.ty, self.rows));
        sizes.try_fold(0u64, |sum, s| sum.checked_add(s?))
    }

    /// The rows of the file in which all `chosen` columns are intact. A missing
    /// file has none.
    pub fn recover(&self, dir: &dyn Dir, chosen: &[usize]) -> Result<Recovered> {
        let Some(size) = self.size() else { return corrupt("wrong number of blocks") };
        let mut bytes = Vec::new();
        match dir.read(&table_file(self.id)) {
            Ok((file, _)) => drop(file.take(size).read_to_end(&mut bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let intact = self.blocks.iter().enumerate().map(|(i, crc)| {
            let end = size.min((i as u64 + 1) * BLOCK as u64);
            // A shorter block is not even compared.
            let block = usize::try_from(end).ok().and_then(|end| bytes.get(i * BLOCK..end));
            block.is_some_and(|b| crc32c(b) == *crc)
        });
        let intact = intact.collect();
        recover(&self.schema, &self.layouts, self.rows, chosen, &Remains { bytes, block: BLOCK, intact })
    }
}

/// Whether all columns that rules name are there, and the defaults have their types. Later code relies on it.
pub fn fit(rules: &Rules, schema: &Schema) -> bool {
    let type_of = |c: &String| schema.index_of(c).map(|i| schema.fields[i].ty);
    let lists = || rules.keys.iter().map(|k| &k.columns).chain(rules.foreign.iter().map(|f| &f.columns));
    !rules.is_empty()
        && lists().all(|l| !l.is_empty() && l.iter().all(|c| type_of(c).is_some()))
        && rules.defaults.iter().all(|(c, v)| v.data_type().is_some() && type_of(c) == v.data_type())
        && rules.foreign.iter().all(|f| f.columns.len() == f.to.len())
}

impl Manifest {
    /// An id for a new file.
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }

    /// Whether a file is compressed. Older builds can read a database only as long as none is.
    pub fn is_packed(&self) -> bool {
        self.tables.values().flat_map(|t| &t.layouts).any(|l| l.packed.is_some())
    }

    /// The lowest format version that can hold this.
    pub fn version(&self) -> u32 {
        match self.is_packed() {
            _ if !self.views.is_empty() || self.has_rules() || self.has_new_types() => VERSION_SECTIONS,
            true => VERSION_PACKED,
            false => VERSION,
        }
    }

    fn has_new_types(&self) -> bool {
        self.tables.values().flat_map(|t| &t.schema.fields).any(|f| type_byte(f) >= INSTANT)
    }

    fn has_rules(&self) -> bool {
        self.tables.values().any(|t| t.rules.is_some())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend(self.version().to_le_bytes());
        for n in [self.next_id, self.log, self.tables.len() as u64] {
            b.extend(n.to_le_bytes());
        }
        for (name, t) in &self.tables {
            put_string(&mut b, name);
            for n in [t.id, t.rows, t.blocks.len() as u64] {
                b.extend(n.to_le_bytes());
            }
            t.blocks.iter().for_each(|c| b.extend(c.to_le_bytes()));
            b.extend((t.layouts.len() as u64).to_le_bytes());
            for (f, l) in t.schema.fields.iter().zip(&t.layouts) {
                put_string(&mut b, &f.name);
                b.extend([type_byte(f), u8::from(f.nullable)]);
                l.put(&mut b);
            }
        }
        if self.version() >= VERSION_SECTIONS {
            let mut sections = Vec::new();
            if !self.views.is_empty() {
                sections.push((VIEWS, self.views_section()));
            }
            if self.has_rules() {
                sections.push((RULES, self.rules_section()));
            }
            b.extend((sections.len() as u64).to_le_bytes());
            for (kind, content) in sections {
                b.push(kind);
                b.extend((content.len() as u64).to_le_bytes());
                b.extend(content);
            }
        }
        b.extend(crc32c(&b).to_le_bytes());
        b
    }

    fn views_section(&self) -> Vec<u8> {
        let mut b = (self.views.len() as u64).to_le_bytes().to_vec();
        for (name, v) in &self.views {
            put_string(&mut b, name);
            put_string(&mut b, &v.sql);
            b.extend((v.columns.len() as u64).to_le_bytes());
            v.columns.iter().for_each(|c| put_string(&mut b, c));
        }
        b
    }

    fn rules_section(&self) -> Vec<u8> {
        let with: Vec<_> = self.tables.iter().filter_map(|(n, t)| Some((n, t.rules.as_deref()?))).collect();
        let mut b = (with.len() as u64).to_le_bytes().to_vec();
        for (table, r) in with {
            put_string(&mut b, table);
            put_list(&mut b, &r.defaults, |b, (c, v)| {
                put_string(b, c);
                put_value(b, v);
            });
            put_list(&mut b, &r.checks, |b, c| {
                put_string(b, &c.name);
                put_string(b, &c.sql);
            });
            put_list(&mut b, &r.keys, |b, k| {
                put_string(b, &k.name);
                b.push(k.primary.into());
                put_list(b, &k.columns, |b, c| put_string(b, c));
            });
            put_list(&mut b, &r.foreign, |b, f| {
                put_string(b, &f.name);
                put_string(b, &f.table);
                put_list(b, &f.columns, |b, c| put_string(b, c));
                put_list(b, &f.to, |b, c| put_string(b, c));
            });
        }
        b
    }

    fn read_rules(b: &mut Bytes, tables: &mut BTreeMap<String, Entry>) -> Result<()> {
        for _ in 0..b.u64()? {
            let table = b.string()?;
            let Some(entry) = tables.get_mut(&table).filter(|t| t.rules.is_none()) else {
                return corrupt("rules without a table");
            };
            let rules = Rules {
                defaults: b.list(|b| Ok((b.string()?, b.value()?)))?,
                checks: b.list(|b| Ok(Check { name: b.string()?, sql: b.string()? }))?,
                keys: b.list(|b| {
                    let (name, primary) = (b.string()?, b.u8()?);
                    if primary > 1 {
                        return corrupt("invalid key");
                    }
                    Ok(Key { name, primary: primary == 1, columns: b.list(Bytes::string)? })
                })?,
                foreign: b.list(|b| Ok(Foreign { name: b.string()?, table: b.string()?, columns: b.list(Bytes::string)?, to: b.list(Bytes::string)? }))?,
            };
            if !fit(&rules, &entry.schema) {
                return corrupt("rules that do not fit their table");
            }
            entry.rules = Some(rules.into());
        }
        Ok(())
    }

    fn read_views(b: &mut Bytes, tables: &BTreeMap<String, Entry>) -> Result<BTreeMap<String, View>> {
        let mut views = BTreeMap::new();
        for _ in 0..b.u64()? {
            let (name, sql, n) = (b.string()?, b.string()?, b.u64()?);
            let columns = (0..n).map(|_| b.string()).collect::<Result<_>>()?;
            if tables.contains_key(&name) || views.insert(name, View { sql, columns }).is_some() {
                return corrupt("duplicate view");
            }
        }
        Ok(views)
    }

    fn decode(bytes: &[u8]) -> Result<Manifest> {
        let mut b = Bytes(bytes);
        if b.take(8)? != MAGIC {
            return corrupt("not a manifest");
        }
        let version = b.u32()?;
        if !(VERSION..=VERSION_SECTIONS).contains(&version) {
            return Err(Error::Version(version));
        }
        let Some((body, crc)) = b.0.split_last_chunk() else { return corrupt("too short") };
        if crc32c(&bytes[..bytes.len() - 4]) != u32::from_le_bytes(*crc) {
            return corrupt("checksum mismatch");
        }
        let mut b = Bytes(body);
        let (next_id, log, count) = (b.u64()?, b.u64()?, b.u64()?);
        let (mut tables, mut ids) = (BTreeMap::new(), BTreeSet::from([log]));
        for _ in 0..count {
            let name = b.string()?;
            let (id, rows, n) = (b.u64()?, b.u64()?, b.u64()?);
            let mut blocks = Bytes(b.take(n.saturating_mul(4))?);
            let blocks = (0..n).map(|_| blocks.u32()).collect::<Result<_>>()?;
            let (mut fields, mut layouts) = (Vec::new(), Vec::new());
            for _ in 0..b.u64()? {
                let name = b.string()?;
                let (ty, nullable) = (b.u8()?, b.u8()?);
                let Some((ty, meaning)) = type_of(ty) else { return corrupt("unknown column type") };
                if nullable > 1 {
                    return corrupt("invalid nullable flag");
                }
                fields.push(Field::new(name, ty, nullable == 1).meaning(meaning));
                layouts.push(Layout::get(&mut b, ty, version >= VERSION_PACKED)?);
            }
            let entry = Entry { id, schema: Schema::new(fields), rows, layouts, blocks, rules: None };
            if !ids.insert(id) || tables.insert(name, entry).is_some() {
                return corrupt("duplicate table");
            }
        }
        let mut views = BTreeMap::new();
        if version >= VERSION_SECTIONS {
            for _ in 0..b.u64()? {
                let (kind, len) = (b.u8()?, b.u64()?);
                let mut section = Bytes(b.take(len)?);
                match kind {
                    VIEWS => views = Manifest::read_views(&mut section, &tables)?,
                    RULES => Manifest::read_rules(&mut section, &mut tables)?,
                    _ => return corrupt("unknown section"),
                }
                if !section.0.is_empty() {
                    return corrupt("a section has a wrong size");
                }
            }
        }
        if !b.0.is_empty() || ids.last().is_some_and(|id| *id >= next_id) {
            return corrupt("inconsistent");
        }
        Ok(Manifest { next_id, log, tables, views })
    }

    pub fn read(dir: &dyn Dir) -> Result<Manifest> {
        Manifest::decode(&log::read(dir, MANIFEST)?)
    }

    /// Read `MANIFEST` or its copy to recover from damage. A version counts as
    /// unknown only if the checksum confirms it. Otherwise the file is damaged.
    pub fn read_remains(dir: &dyn Dir, name: &str) -> Result<Manifest> {
        let bytes = log::read(dir, name)?;
        Manifest::decode(&bytes).map_err(|e| match (e, bytes.split_last_chunk()) {
            (Error::Version(v), Some((body, crc))) if crc32c(body) != u32::from_le_bytes(*crc) => {
                Error::Corrupt(format!("checksum mismatch, and it claims format version {v}"))
            }
            (e, _) => e,
        })
    }

    /// Replace the manifest on disk, then its copy. All files it names must be
    /// durable. Files that only the old one names must stay until this returns,
    /// because a crash in between leaves the old copy.
    pub fn commit(&self, dir: &dyn Dir) -> Result<()> {
        self.prepare(dir)?;
        self.publish(dir)
    }

    /// The first half of `commit`. Until the second one nothing has changed.
    pub fn prepare(&self, dir: &dyn Dir) -> Result<()> {
        let mut file = dir.create(MANIFEST_TMP)?;
        file.write_at(0, &self.encode())?;
        file.sync()?;
        Ok(())
    }

    /// The second half. After an error the old or the new manifest counts, and the copy may be incomplete.
    pub fn publish(&self, dir: &dyn Dir) -> Result<()> {
        dir.rename(MANIFEST_TMP, MANIFEST)?;
        dir.sync()?;
        self.write_copy(dir)
    }

    /// Written in place: at no time are both files incomplete.
    pub fn write_copy(&self, dir: &dyn Dir) -> Result<()> {
        let mut file = dir.create(MANIFEST_COPY)?;
        file.write_at(0, &self.encode())?;
        file.sync()?;
        drop(file);
        Ok(dir.sync()?)
    }

    /// Whether the copy is there and says the same.
    pub fn has_copy(&self, dir: &dyn Dir) -> bool {
        log::read(dir, MANIFEST_COPY).is_ok_and(|b| b == self.encode())
    }

    /// Payload of a log entry that adds the rows of `batch` to table `id`.
    /// `out` already holds the space for the frame head. Text is always plain:
    /// otherwise a small damaged entry could expand to any amount of memory.
    pub fn put_append(out: &mut Vec<u8>, id: u64, batch: &Table) {
        out.extend(id.to_le_bytes());
        Manifest::put_rows(out, batch);
    }

    /// Payload of a log entry that takes the rows `removed` out of table `id` and then adds
    /// those of `added`. The table has `rows` rows and `entries` entries in the log.
    pub fn put_change(out: &mut Vec<u8>, id: u64, (entries, rows): (u64, u64), removed: &[Range<usize>], added: &Table) {
        for n in [id | CHANGE, entries, rows] {
            out.extend(n.to_le_bytes());
        }
        put_ranges(out, removed);
        Manifest::put_rows(out, added);
    }

    /// The table that a log entry names, which is no group.
    pub fn entry_id(payload: &[u8]) -> Result<u64> {
        Ok(Bytes(payload).u64()? & !CHANGE)
    }

    /// A log entry, now that the first `folded` entries of its table are in the file `id`. Positions and the number
    /// of rows stay as they are, because the file has the rows in the same order.
    pub fn moved_entry(payload: &[u8], id: u64, folded: u64) -> Result<Vec<u8>> {
        let mut out = payload.to_vec();
        let mut b = Bytes(payload);
        let mark = b.u64()? & CHANGE;
        out[..8].copy_from_slice(&(id | mark).to_le_bytes());
        if mark != 0 {
            let Some(entries) = b.u64()?.checked_sub(folded) else { return corrupt("a log entry is out of order") };
            out[8..16].copy_from_slice(&entries.to_le_bytes());
        }
        Ok(out)
    }

    /// Payload of a log entry that consists of several. Each of `parts` writes one.
    pub fn put_group<T>(out: &mut Vec<u8>, parts: &[T], put: impl Fn(&mut Vec<u8>, &T)) {
        out.extend(GROUP.to_le_bytes());
        out.extend((parts.len() as u64).to_le_bytes());
        for p in parts {
            let at = out.len();
            out.extend([0; PART_HEAD]);
            put(out, p);
            let len = (out.len() - at - PART_HEAD) as u64;
            out[at..at + PART_HEAD].copy_from_slice(&len.to_le_bytes());
        }
    }

    /// The entries in a group, or the payload itself if it is none.
    pub fn parts(payload: &[u8]) -> Result<Vec<&[u8]>> {
        let mut b = Bytes(payload);
        if b.u64()? != GROUP {
            return Ok(vec![payload]);
        }
        let n = b.u64()?;
        let mut parts = Vec::new();
        for _ in 0..n {
            let len = b.u64()?;
            parts.push(b.take(len)?);
        }
        if n < 2 || !b.0.is_empty() {
            return corrupt("invalid group of log entries");
        }
        Ok(parts)
    }

    fn put_rows(out: &mut Vec<u8>, batch: &Table) {
        out.extend((batch.rows() as u64).to_le_bytes());
        let rows = batch.rows();
        // Loading a column here and not below is done on several threads, too.
        let layouts = each_column(batch.columns().iter().collect(), rows, |c| Ok(Layout::plain(c))).expect("nothing fails");
        layouts.iter().for_each(|l| l.put(out));
        let sizes: Vec<usize> = batch.columns().iter().zip(&layouts).map(|(c, l)| l.size(c.data_type(), rows as u64).expect("is in memory") as usize).collect();
        let (from, all) = (out.len(), sizes.iter().sum::<usize>());
        if out.capacity() - from < all {
            // Unlike those of `resize`, these zeros cost nothing. The values replace them on several threads.
            let mut larger = vec![0; from + all];
            larger[..from].copy_from_slice(out);
            *out = larger;
        } else {
            out.resize(from + all, 0);
        }
        let mut rest = &mut out[from..];
        let mut places = Vec::new();
        for (c, size) in batch.columns().iter().zip(sizes) {
            let (place, more) = rest.split_at_mut(size);
            places.push((c, place));
            rest = more;
        }
        // The largest first, so that no thread has to wait for it at the end.
        places.sort_by_key(|(_, place)| std::cmp::Reverse(place.len()));
        let write = |(c, mut place): (&Column, &mut [u8])| {
            write_plain(c, &mut place).expect("has room in memory");
            assert!(place.is_empty(), "a column takes what its layout says");
            Ok(())
        };
        each_column(places, rows, write).expect("nothing fails");
    }

    /// The table name, file id and content of a log entry that is no group. `None` if that
    /// table was dropped or replaced after it.
    pub fn read_entry(&self, payload: &[u8]) -> Result<Option<(&str, u64, LogEntry)>> {
        let mut b = Bytes(payload);
        let marked = b.u64()?;
        let id = marked & !CHANGE;
        let Some((name, entry)) = self.tables.iter().find(|(_, e)| e.id == id) else {
            return if id < self.next_id { Ok(None) } else { corrupt("log names an unknown table") };
        };
        let (mut expects, mut removed) = (None, Vec::new());
        if marked != id {
            let (entries, rows) = (b.u64()?, b.u64()?);
            expects = Some((entries, rows));
            removed = ranges(&mut b, rows)?;
        }
        let rows = b.u64()?;
        let fields = &entry.schema.fields;
        let layouts = fields.iter().map(|f| Layout::get(&mut b, f.ty, false)).collect::<Result<Vec<_>>>()?;
        if layouts.iter().any(Layout::is_encoded) {
            return corrupt("dictionary in the log");
        }
        check_size(&entry.schema, &layouts, rows, b.0.len() as u64)?;
        let added = read_columns(&entry.schema, &layouts, rows, &mut b.0)?;
        Ok(Some((name, id, LogEntry { expects, removed, added })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::Value;

    #[test]
    fn log_entry_bytes() {
        let schema = Schema::new(vec![Field::new("a", DataType::Bool, true)]);
        let t = Table::from_rows(schema.fields.clone(), &[vec![Value::Bool(true)], vec![Value::Null]]).unwrap();
        // Two rows; validity bits, no text, no dictionary; the validity and the values.
        let mut rows = vec![2, 0, 0, 0, 0, 0, 0, 0, 1];
        rows.extend([0; 16]);
        rows.extend([1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        let mut got = Vec::new();
        Manifest::put_append(&mut got, 7, &t);
        assert_eq!(got, [&[7, 0, 0, 0, 0, 0, 0, 0], &rows[..]].concat());
        let mut got = Vec::new();
        Manifest::put_change(&mut got, 7, (3, 400), &[2..3, 5..305], &t);
        let mut want = vec![7, 0, 0, 0, 0, 0, 0, 0x80];
        for n in [3u64, 400, 2] {
            want.extend(n.to_le_bytes());
        }
        want.extend([2, 1, 2, 0xac, 2]);
        want.extend(rows);
        assert_eq!(got, want);
    }

    /// Files outlive this code, so the bytes must never change.
    #[test]
    fn type_bytes() {
        let bytes = |b: u8| type_of(b).map(|(ty, m)| type_byte(&Field::new("a", ty, true).meaning(m)));
        for b in 0..=u8::MAX {
            assert_eq!(bytes(b), (b <= LAST).then_some(b));
        }
        assert_eq!(type_of(8), Some((DataType::Int64, Meaning::Decimal(2))));
        assert_eq!(type_of(25), Some((DataType::Int64, Meaning::Instant)));
        assert_eq!(type_of(28), Some((DataType::Utf8, Meaning::Long(2))));
        assert_eq!(type_of(4), Some((DataType::Int64, Meaning::Date)));
    }
}
