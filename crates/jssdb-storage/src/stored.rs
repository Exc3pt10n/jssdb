//! Columns whose values stay in a file until somebody needs them.
//!
//! Such a column knows its type and its length, where its values are, and which rows were removed and added
//! since the file was written. Reading any value loads all of them. All clones share what is loaded, so
//! it happens once. `Database::release` gives the memory back by putting a column that is not loaded
//! in the place of one that is. Older clones of the database keep theirs until they are gone.
//!
//! If there is no room for all columns of a query, `Database::load_within` names those to read with `Column::piece`.

use crate::changed::Changed;
use crate::coded::Cell;
use crate::piece::collect;
use crate::{Bits, Column, ColumnData, ColumnStats, Database, Dictionary, Table, ZONE_ROWS, Zones, fresh_identity, parallel};
use jssdb_jqir::Node;
use jssdb_types::{Cancel, DataType, Error, Result};
use std::fmt;
use std::ops::{Deref, Range};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

/// Rows as ascending ranges that are not empty and do not overlap.
pub type Rows = Vec<Range<u64>>;

/// Why the values of a column cannot be loaded.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadError {
    /// The file breaks a rule of its format. Otherwise it could not be read, which may pass.
    pub damaged: bool,
    pub message: String,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<LoadError> for Error {
    fn from(e: LoadError) -> Error {
        Error::Storage(e.message)
    }
}

/// The columns of a table that somebody keeps elsewhere. They never change.
pub trait Source: Send + Sync {
    /// Read and check one column. There should be room for `more` further rows.
    fn read(&self, column: usize, more: usize) -> std::result::Result<Column, LoadError>;
    /// What a column takes there.
    fn bytes(&self, column: usize) -> usize;
    /// Read and check some rows of a column, without statistics and zones. Text that has a dictionary comes as codes
    /// of `dictionary`.
    fn piece(&self, column: usize, rows: Range<usize>) -> std::result::Result<Column, LoadError>;
    /// The dictionary of a text column that has one.
    fn dictionary(&self, column: usize) -> std::result::Result<Option<Dictionary>, LoadError>;
    /// The zones of a number column. The first call may have to read all of it.
    fn zones(&self, column: usize) -> std::result::Result<Arc<Zones>, LoadError>;
    /// Whether `zones` need not read the values for that.
    fn has_zones(&self, _column: usize) -> bool {
        false
    }
    /// What was read may be kept for later pieces as long as all sources together keep at most `room` bytes of that,
    /// besides what is needed to read from one piece to the next.
    fn keep(&self, _room: usize) {}
    /// A query that read pieces has ended, so that only `room` bytes remain, as in `keep`.
    fn rest(&self, _room: usize) {}
}

/// What a column in memory consists of. Only the methods of `Column` show it.
#[derive(Clone, Debug)]
pub struct Values {
    pub(crate) data: ColumnData,
    /// Set bits are non-null. Absent when the column holds no NULL.
    pub(crate) validity: Option<Bits>,
    pub(crate) len: usize,
    pub(crate) stats: ColumnStats,
    pub(crate) zones: Zones,
    pub(crate) coded: Cell,
}

#[derive(Clone)]
pub(crate) enum Held {
    /// Nowhere else.
    Own(Arc<Values>),
    Stored(Arc<Stored>),
    /// Nowhere else, and perhaps not put together yet.
    Changed(Arc<Changed>),
}

pub(crate) struct Stored {
    origin: Arc<Origin>,
    loaded: OnceLock<Arc<Values>>,
    /// The time of `CLOCK` at the last `Column::load`.
    used: AtomicU64,
}

/// Counts how often columns were asked for.
static CLOCK: AtomicU64 = AtomicU64::new(0);

/// Removed rows, of which there can be millions. The columns of a table share them.
#[derive(Default)]
pub(crate) struct Gone {
    pub(crate) rows: Rows,
    /// The rows gone before each range, for reading in pieces.
    before: OnceLock<Vec<u64>>,
}

impl Gone {
    pub(crate) fn count(&self) -> usize {
        self.rows.iter().map(|r| r.end - r.start).sum::<u64>() as usize
    }

    /// Where a row is, counted as if no row was gone.
    pub(crate) fn place(&self, row: usize) -> usize {
        let rows_gone = &self.rows;
        let before = self.before.get_or_init(|| {
            let sum = |n: &mut u64, r: &Range<u64>| Some(std::mem::replace(n, *n + r.end - r.start));
            rows_gone.iter().scan(0, sum).collect()
        });
        // The ranges in front of the row are those that start, by the numbers of the rows that are left, at most there.
        let (mut lo, mut hi) = (0, rows_gone.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if rows_gone[mid].start - before[mid] <= row as u64 { lo = mid + 1 } else { hi = mid }
        }
        let gone = lo.checked_sub(1).map_or(0, |i| before[i] + rows_gone[i].end - rows_gone[i].start);
        row + gone as usize
    }

    /// Call `f` with the places of some rows, as ranges in which none is gone.
    pub(crate) fn each_place(&self, rows: Range<usize>, f: &mut impl FnMut(usize, usize)) {
        let (mut left, mut at) = (rows.len(), if rows.is_empty() { 0 } else { self.place(rows.start) });
        let first = self.rows.partition_point(|g| g.end <= at as u64);
        let mut gone = self.rows[first..].iter();
        while left > 0 {
            let next = gone.next();
            let n = next.map_or(left, |g| left.min(g.start as usize - at));
            if n > 0 {
                f(at, at + n);
            }
            left -= n;
            at = next.map_or(at + n, |g| g.end as usize);
        }
    }
}

/// Rows to remove from the columns of a table, one after the other.
pub(crate) struct Removal {
    removed: Rows,
    /// The rows gone before and after, of the last column.
    last: Option<(Arc<Gone>, Arc<Gone>)>,
}

impl Removal {
    pub(crate) fn new(removed: &[Range<usize>]) -> Removal {
        Removal { removed: removed.iter().map(|r| r.start as u64..r.end as u64).collect(), last: None }
    }

    pub(crate) fn after(&mut self, gone: &Arc<Gone>) -> Arc<Gone> {
        match &self.last {
            Some((old, new)) if Arc::ptr_eq(old, gone) || old.rows == gone.rows => new.clone(),
            _ => {
                let new = Arc::new(Gone { rows: remove_more(&gone.rows, &self.removed), before: OnceLock::new() });
                self.last = Some((gone.clone(), new.clone()));
                new
            }
        }
    }
}

/// How to get the values.
struct Origin {
    source: Arc<dyn Source>,
    column: usize,
    /// Rows in the source.
    rows: usize,
    /// Whether there may be NULLs.
    nullable: bool,
    /// Rows added since, including those removed again.
    added: Option<Column>,
    /// Which rows are gone, counted as if they were still there: first those of the source, then those added.
    gone: Arc<Gone>,
    /// The values, as long as anybody has them. Locked while they are read, so that others wait for them.
    known: Mutex<Weak<Values>>,
    dictionary: OnceLock<Option<Dictionary>>,
    /// Or why they cannot be read. To ask for that again for each batch could mean reading the whole column each time.
    zones: OnceLock<std::result::Result<Arc<Zones>, LoadError>>,
}

impl Origin {
    fn new(source: Arc<dyn Source>, column: usize, rows: usize, nullable: bool, added: Option<Column>, gone: Arc<Gone>) -> Origin {
        let (dictionary, zones) = Default::default();
        Origin { source, column, rows, nullable, added, gone, known: Mutex::default(), dictionary, zones }
    }

    fn len(&self) -> usize {
        self.rows + self.added.as_ref().map_or(0, Column::len) - self.gone.count()
    }

    /// The smallest range of places that has all of some rows, of which there is at least one.
    fn places(&self, rows: &Range<usize>) -> Range<usize> {
        if self.gone.rows.is_empty() { rows.clone() } else { self.gone.place(rows.start)..self.gone.place(rows.end - 1) + 1 }
    }

    /// Some rows. Only codes of the dictionary of the source are used as codes.
    fn piece(&self, rows: Range<usize>, ty: DataType) -> std::result::Result<Column, LoadError> {
        if rows.is_empty() {
            return Ok(Column::empty(ty));
        }
        let all = self.places(&rows);
        if self.gone.rows.is_empty() && all.end <= self.rows {
            return self.source.piece(self.column, all);
        }
        let mut parts = vec![];
        // Between the rows there can be any number of others that are gone.
        for start in all.clone().step_by(ZONE_ROWS) {
            let part = start..all.end.min(start + ZONE_ROWS);
            let first = self.gone.rows.partition_point(|g| g.end <= part.start as u64);
            let (mut kept, mut at) = (vec![], part.start);
            for g in self.gone.rows[first..].iter().take_while(|g| g.start < part.end as u64) {
                kept.push(at..(g.start as usize).max(at));
                at = (g.end as usize).min(part.end);
            }
            kept.push(at..part.end);
            // What is in the source and what was added.
            for (from, to) in [(0, self.rows), (self.rows, usize::MAX)] {
                let mine = kept.iter().map(|k| k.start.max(from)..k.end.min(to)).filter(|k| k.start < k.end);
                let mine: Vec<_> = mine.collect();
                let (Some(a), Some(b)) = (mine.first(), mine.last()) else { continue };
                match &self.added {
                    Some(added) if from > 0 || self.rows == 0 => {
                        parts.push((added.clone(), mine.iter().map(|k| k.start - from..k.end - from).collect()));
                    }
                    _ => {
                        let c = self.source.piece(self.column, a.start..b.end)?;
                        // Only the rows that stay, so that no more than those are held.
                        let rows = mine.iter().map(|k| k.start - a.start..k.end - a.start).collect();
                        let codes = c.dictionary().is_some();
                        let c = collect(ty, &[(c, rows)], codes);
                        let all = std::iter::once(0..c.len).collect();
                        parts.push((c, all));
                    }
                }
            }
        }
        Ok(collect(ty, &parts, all.end <= self.rows))
    }

    fn values(&self) -> std::result::Result<Arc<Values>, LoadError> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(v) = known.upgrade() {
            return Ok(v);
        }
        let mut c = self.source.read(self.column, self.added.as_ref().map_or(0, Column::len))?;
        if let Some(added) = &self.added {
            c.append(added);
        }
        if !self.gone.rows.is_empty() {
            c = c.without(&in_memory(&self.gone.rows));
        }
        let c = c.narrow().unwrap_or(c);
        let Held::Own(values) = c.held else { unreachable!("a source reads the values") };
        *known = Arc::downgrade(&values);
        Ok(values)
    }
}

/// Ranges as they are passed to a table whose rows can all be in memory.
fn in_memory(rows: &[Range<u64>]) -> Vec<Range<usize>> {
    rows.iter().map(|r| r.start as usize..r.end as usize).collect()
}

impl Stored {
    fn new(origin: Origin) -> Stored {
        Stored { origin: Arc::new(origin), loaded: OnceLock::new(), used: AtomicU64::new(0) }
    }

    fn values(&self) -> std::result::Result<&Arc<Values>, LoadError> {
        if let Some(v) = self.loaded.get() {
            return Ok(v);
        }
        let values = self.origin.values()?;
        Ok(self.loaded.get_or_init(|| values))
    }
}

/// Loads the values. Panics if that fails, so whoever can report an error calls `load` before.
impl Deref for Column {
    type Target = Values;
    #[inline]
    fn deref(&self) -> &Values {
        match &self.held {
            Held::Own(v) => v,
            Held::Stored(s) => match s.loaded.get() {
                Some(v) => v,
                None => s.values().unwrap_or_else(|e| panic!("{e}")),
            },
            Held::Changed(c) => c.values(),
        }
    }
}

/// Does not load anything.
impl fmt::Debug for Column {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.is_loaded() {
            true => (**self).fmt(f),
            false => write!(f, "{} values of type {}, not loaded", self.len, self.ty),
        }
    }
}

impl Column {
    pub(crate) fn own(values: Values) -> Column {
        Column::holding(Arc::new(values))
    }

    pub(crate) fn holding(values: Arc<Values>) -> Column {
        let (ty, len) = (values.data.data_type(), values.len);
        Column { ty, len, identity: fresh_identity(), held: Held::Own(values) }
    }

    /// The values of a column that is loaded, or whose change was noted.
    pub(crate) fn shared_values(&self) -> Arc<Values> {
        match &self.held {
            Held::Own(v) => v.clone(),
            Held::Stored(s) => s.values().expect("loaded").clone(),
            Held::Changed(c) => c.values().clone(),
        }
    }

    pub(crate) fn into_values(self) -> Arc<Values> {
        if let Held::Own(v) = self.held { v } else { self.shared_values() }
    }

    /// Other values that are got in another way.
    pub(crate) fn change_to(&mut self, len: usize, held: Held) {
        (self.len, self.held) = (len, held);
        // Copies cached under the old identity no longer match.
        self.identity = fresh_identity();
    }

    pub(crate) fn empty(ty: DataType) -> Column {
        Column::from_values(ty, []).expect("no value has a wrong type")
    }

    /// A column whose values are in `source` and not loaded yet.
    pub fn stored(source: Arc<dyn Source>, column: usize, ty: DataType, rows: usize, nullable: bool) -> Column {
        let origin = Origin::new(source, column, rows, nullable, None, Arc::default());
        Column { ty, len: rows, identity: fresh_identity(), held: Held::Stored(Arc::new(Stored::new(origin))) }
    }

    /// This column, now that `origin` has exactly its values, too. It is loaded if it was before.
    fn moved_to(&self, origin: Origin) -> Column {
        let s = Arc::new(Stored::new(origin));
        let (values, used) = match &self.held {
            Held::Own(v) => (Some(v), CLOCK.load(Ordering::Relaxed)),
            Held::Stored(s) => (s.loaded.get(), s.used.load(Ordering::Relaxed)),
            // Otherwise it is read from there.
            Held::Changed(c) => (c.ready(), CLOCK.load(Ordering::Relaxed)),
        };
        if let Some(v) = values {
            *s.origin.known.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(v);
            let _ = s.loaded.set(v.clone());
        }
        s.used.store(used, Ordering::Relaxed);
        Column { held: Held::Stored(s), ..self.clone() }
    }

    /// Whether reading values takes no longer than usual.
    pub fn is_loaded(&self) -> bool {
        match &self.held {
            Held::Own(_) => true,
            Held::Stored(s) => s.loaded.get().is_some(),
            Held::Changed(c) => c.ready().is_some(),
        }
    }

    /// Whether the values would have to be read from a file. Those of a change that was only noted are in memory, too.
    pub fn is_elsewhere(&self) -> bool {
        matches!(&self.held, Held::Stored(s) if s.loaded.get().is_none())
    }

    /// Get the values into memory, if they are not there yet. From then on, reading them cannot fail.
    pub fn load(&self) -> std::result::Result<(), LoadError> {
        match &self.held {
            Held::Own(_) => {}
            Held::Stored(s) => {
                s.values()?;
                s.used.store(CLOCK.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            }
            Held::Changed(c) => drop(c.values()),
        }
        Ok(())
    }

    /// The same column with its values in memory. If they were not there, only the result holds them.
    pub fn fetch(&self) -> std::result::Result<Column, LoadError> {
        let values = match &self.held {
            Held::Own(_) => return Ok(self.clone()),
            Held::Changed(c) => c.values().clone(),
            Held::Stored(s) => s.loaded.get().map_or_else(|| s.origin.values(), |v| Ok(v.clone()))?,
        };
        Ok(Column { held: Held::Own(values), ..self.clone() })
    }

    fn origin(&self) -> Option<&Origin> {
        if let Held::Stored(s) = &self.held { Some(&s.origin) } else { None }
    }

    /// Read some rows without loading the others. The result has no statistics and no zones. Text comes
    /// as codes only if they are those of `stored_dictionary`.
    pub fn piece(&self, rows: Range<usize>) -> std::result::Result<Column, LoadError> {
        match self.origin() {
            Some(o) => o.piece(rows, self.ty),
            None => Ok(match self.noted_rows(std::slice::from_ref(&rows)) {
                Some(c) => collect(self.ty, &[(c, std::iter::once(0..rows.len()).collect())], false),
                None => collect(self.ty, &[(self.clone(), vec![rows])], false),
            }),
        }
    }

    /// See `Source::keep`.
    pub(crate) fn keep(&self, room: usize) {
        if let Some(o) = self.origin() {
            o.source.keep(room);
        }
    }

    /// See `Source::rest`.
    pub fn rest(&self, room: usize) {
        if let Some(o) = self.origin() {
            o.source.rest(room);
        }
    }

    /// The dictionary that this column has in its file, which need not have the texts of `stored_added`.
    pub fn stored_dictionary(&self) -> std::result::Result<Option<&Dictionary>, LoadError> {
        let Some(o) = self.origin() else { return Ok(None) };
        if o.dictionary.get().is_none() {
            let d = o.source.dictionary(o.column)?;
            let _ = o.dictionary.set(d);
        }
        Ok(o.dictionary.get().and_then(Option::as_ref))
    }

    /// Rows that are not in the file yet. Some may be gone again.
    pub fn stored_added(&self) -> Option<&Column> {
        self.origin()?.added.as_ref()
    }

    /// The zones of a stored column that together cover these rows, as zones and which of them.
    pub fn stored_zones(&self, rows: Range<usize>) -> std::result::Result<Vec<(&Zones, Range<usize>)>, LoadError> {
        let Some(o) = self.origin().filter(|_| !rows.is_empty()) else { return Ok(vec![]) };
        // Others that need them wait.
        let zones = o.zones.get_or_init(|| o.source.zones(o.column)).as_ref().map_err(Clone::clone)?;
        let covered = |r: Range<usize>| r.start / ZONE_ROWS..r.end.div_ceil(ZONE_ROWS);
        let (places, mut out) = (o.places(&rows), vec![]);
        if places.start < o.rows {
            out.push((&**zones, covered(places.start..places.end.min(o.rows))));
        }
        if let Some(a) = o.added.as_ref().filter(|_| places.end > o.rows) {
            out.push((&a.zones, covered(places.start.max(o.rows) - o.rows..places.end - o.rows)));
        }
        Ok(out)
    }

    /// Whether `stored_zones` only looks them up.
    pub fn has_stored_zones(&self) -> bool {
        self.origin().is_some_and(|o| o.zones.get().is_some() || o.source.has_zones(o.column))
    }

    /// Whether there can be NULLs, without reading anything.
    pub fn may_have_nulls(&self) -> bool {
        match &self.held {
            Held::Stored(s) if s.loaded.get().is_none() => s.origin.nullable,
            Held::Changed(c) if c.ready().is_none() => c.may_have_nulls(),
            _ => self.validity.is_some(),
        }
    }

    /// Whether there are NULLs. Loads the values only if they are allowed.
    pub(crate) fn has_nulls(&self) -> std::result::Result<bool, LoadError> {
        if matches!(&self.held, Held::Stored(s) if !s.origin.nullable) || !self.may_have_nulls() {
            return Ok(false);
        }
        self.load()?;
        Ok(self.stats.null_count > 0)
    }

    /// Whether it may be worth encoding again. It is not if it is neither loaded nor changed since it was written.
    /// Loads a changed one if it takes no more than `left` bytes, and counts them.
    pub(crate) fn is_due(&self, left: &mut usize) -> bool {
        match &self.held {
            Held::Stored(s) if s.loaded.get().is_none() => {
                let bytes = self.heap_bytes();
                let due = s.origin.added.is_some() && bytes <= *left && self.load().is_ok();
                if due {
                    *left -= bytes;
                }
                due
            }
            _ => true,
        }
    }

    /// What a column that is not loaded takes where it is, with what was added since.
    pub(crate) fn stored_bytes(&self) -> Option<usize> {
        match &self.held {
            Held::Stored(s) if s.loaded.get().is_none() => {
                let o = &s.origin;
                Some(o.source.bytes(o.column) + o.added.as_ref().map_or(0, Column::heap_bytes))
            }
            Held::Changed(c) if c.ready().is_none() => Some(c.bytes()),
            _ => None,
        }
    }

    /// The origin, if the values are not in memory. Then changes are only noted.
    fn unloaded(&self) -> Option<Arc<Origin>> {
        match &self.held {
            Held::Stored(s) if s.loaded.get().is_none() => Some(s.origin.clone()),
            _ => None,
        }
    }

    /// Note a change of the column that has the origin `o`.
    fn change(&mut self, o: &Origin, added: Option<Column>, gone: Arc<Gone>) {
        let nullable = o.nullable || added.as_ref().is_some_and(|a| a.stats.null_count > 0);
        let origin = Origin::new(o.source.clone(), o.column, o.rows, nullable, added, gone);
        self.change_to(origin.len(), Held::Stored(Arc::new(Stored::new(origin))));
    }

    /// Append a column of the same type, whose values are loaded.
    pub(crate) fn append(&mut self, more: &Column) {
        if let Some(o) = self.unloaded() {
            let mut added = o.added.clone().unwrap_or_else(|| Column::empty(self.ty));
            added.append(more);
            return self.change(&o, Some(added), o.gone.clone());
        }
        if self.note_added(more) {
            return;
        }
        // While this one is the only one that has the values, they are not copied.
        if !matches!(self.held, Held::Own(_)) {
            self.held = Held::Own(self.shared_values());
        }
        let Held::Own(values) = &mut self.held else { unreachable!("just made") };
        let values = Arc::make_mut(values);
        values.append(more);
        values.coded = Cell::default();
        self.len = values.len;
        // Copies cached under the old identity no longer match.
        self.identity = fresh_identity();
    }

    /// Note which rows are removed, if the values are not loaded.
    pub(crate) fn remove_later(&mut self, removal: &mut Removal) -> bool {
        let Some(o) = self.unloaded() else { return false };
        self.change(&o, o.added.clone(), removal.after(&o.gone));
        true
    }
}

/// Load columns on several threads, one column on each. Reading a column that was not loaded before works, too,
/// but if it is damaged or unreadable, that panics.
fn load<'a>(columns: impl Iterator<Item = &'a Column>, cancel: &Cancel) -> Result<()> {
    let mut missing = Vec::new();
    for c in columns {
        // Also says that they are in use.
        if c.is_loaded() { c.load()? } else { missing.push(c) }
    }
    let small = missing.iter().map(|c| c.heap_bytes()).sum::<usize>() < 1 << 20;
    let threads = if small { 1 } else { parallel::available().min(missing.len()) };
    let one = |c: &Column| {
        cancel.check()?;
        Ok(c.load()?)
    };
    parallel::map(missing.into_iter(), threads, one).into_iter().collect()
}

impl Table {
    /// Load all columns.
    pub fn load(&self) -> Result<()> {
        load(self.columns.iter(), &Cancel::new())
    }

    /// Load some columns.
    pub fn load_columns(&self, columns: &[usize]) -> Result<()> {
        load(columns.iter().filter_map(|c| self.columns.get(*c)), &Cancel::new())
    }

    /// This table, now that `source` has its columns, too. Those that are loaded stay so.
    pub fn moved_to(&self, source: &Arc<dyn Source>) -> Table {
        self.moved_behind(source, self.rows, None, vec![]).expect("the same rows")
    }

    /// This table, now that `source` has it as it was some time ago, with `rows` rows. `added` are all rows added
    /// since, also those that are gone again. `gone` are the rows removed since, counted as if they were still there:
    /// first those of the source, then those added. `None` if this does not make the number of rows that the table has.
    pub fn moved_behind(&self, source: &Arc<dyn Source>, rows: usize, added: Option<&Table>, gone: Rows) -> Option<Table> {
        let gone = Arc::new(Gone { rows: gone, before: OnceLock::new() });
        let columns = self.schema.fields.iter().zip(&self.columns).enumerate().map(|(i, (f, c))| {
            let added = added.map(|a| a.columns[i].clone());
            let origin = Origin::new(source.clone(), i, rows, f.nullable, added, gone.clone());
            (origin.len() == self.rows).then(|| c.moved_to(origin))
        });
        Some(Table { schema: self.schema.clone(), columns: columns.collect::<Option<_>>()?, rows: self.rows, rules: self.rules.clone() })
    }
}

/// The columns that a query has to read in pieces, because there is no room for them.
#[derive(Default)]
pub struct Streamed {
    columns: Vec<usize>,
    sources: Vec<Arc<dyn Source>>,
    /// What the loaded columns leave free.
    room: usize,
}

impl Streamed {
    fn push(&mut self, c: &Column) {
        self.columns.push(std::ptr::from_ref(c) as usize);
        self.sources.extend(c.origin().map(|o| o.source.clone()));
    }
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }
    /// Whether this very column, and not a clone, is one of them.
    pub fn contains(&self, c: &Column) -> bool {
        self.columns.contains(&(std::ptr::from_ref(c) as usize))
    }
}

impl Drop for Streamed {
    fn drop(&mut self) {
        self.sources.iter().for_each(|s| s.rest(self.room));
    }
}

impl Database {
    /// Queries may load columns as long as those that `release` could give back take about `bytes`. Without this,
    /// they may load everything.
    pub fn set_room(&mut self, bytes: usize) {
        self.room = bytes;
    }
    pub fn room(&self) -> usize {
        self.room
    }

    /// Like `load_for`, but leave the largest columns alone if there is not enough room for all. The query must read
    /// those that are returned in pieces.
    pub fn load_within(&self, plan: &Node, cancel: &Cancel) -> Result<Streamed> {
        let mut wanted: Vec<&Column> = Vec::new();
        plan.each_scan(&mut |table, columns| {
            let t = self.table(table).into_iter();
            wanted.extend(t.flat_map(|t| columns.iter().filter_map(|c| t.columns.get(*c))));
        });
        self.load_smallest(wanted, cancel)
    }

    /// Load those of some columns of a table that there is room for, like `load_within`.
    pub fn load_some(&self, table: &str, columns: &[usize], cancel: &Cancel) -> Result<()> {
        let t = self.table(table).into_iter();
        let wanted = t.flat_map(|t| columns.iter().filter_map(|c| t.columns.get(*c))).collect();
        self.load_smallest(wanted, cancel).map(drop)
    }

    fn load_smallest(&self, mut wanted: Vec<&Column>, cancel: &Cancel) -> Result<Streamed> {
        wanted.sort_unstable_by_key(|c| std::ptr::from_ref(*c) as usize);
        wanted.dedup_by_key(|c| std::ptr::from_ref(*c) as usize);
        let mut missing: Vec<&Column> = wanted.iter().copied().filter(|c| c.is_elsewhere()).collect();
        let mut streamed = Streamed::default();
        if self.room < usize::MAX && !missing.is_empty() {
            missing.sort_by_key(|c| c.heap_bytes());
            // Others may be given back after this query, but not before.
            let held = self.releasable_bytes();
            let (mut room, mut loading) = (self.room.saturating_sub(held).max(self.room / 2), 0);
            for c in &missing {
                match room.checked_sub(c.heap_bytes()) {
                    Some(left) => {
                        room = left;
                        loading += c.heap_bytes();
                    }
                    None => {
                        room = 0;
                        streamed.push(c);
                    }
                }
            }
            streamed.room = self.room.saturating_sub(held).saturating_sub(loading);
            missing.iter().for_each(|c| c.keep(streamed.room));
        }
        load(wanted.into_iter().filter(|c| !streamed.contains(c)), cancel)?;
        Ok(streamed)
    }

    /// Load all columns that a plan reads. If `cancel` fires, those that are being loaded are finished.
    pub fn load_for(&self, plan: &Node, cancel: &Cancel) -> Result<()> {
        let mut wanted = Vec::new();
        plan.each_scan(&mut |table, columns| {
            let t = self.table(table).into_iter();
            wanted.extend(t.flat_map(|t| columns.iter().filter_map(|c| t.columns.get(*c))));
        });
        load(wanted.into_iter(), cancel)
    }

    /// Bytes of all loaded columns that `release` could give back.
    pub fn releasable_bytes(&self) -> usize {
        self.releasable().map(|(.., bytes)| bytes).sum()
    }

    /// Loaded columns that could be loaded again: table, position, last use and size.
    fn releasable(&self) -> impl Iterator<Item = (&str, usize, u64, usize)> {
        let of = |c: &Column| match &c.held {
            Held::Stored(s) if s.loaded.get().is_some() => Some((s.used.load(Ordering::Relaxed), c.values_bytes() + c.coded.heap_bytes())),
            _ => None,
        };
        let columns = self.tables().flat_map(|(n, t)| t.columns.iter().enumerate().map(move |(i, c)| (n, i, c)));
        columns.filter_map(move |(n, i, c)| of(c).map(|(used, bytes)| (n, i, used, bytes)))
    }

    /// If the loaded columns that are the same in a file take more than `limit` bytes, forget the values of
    /// those that were not used for the longest time, until they take less. Says whether it did that. Clones of
    /// the database keep the values, so the memory is free once these are gone.
    pub fn release(&mut self, limit: usize) -> bool {
        // Asked only once, because queries on clones load further columns meanwhile.
        let mut all: Vec<_> = self.releasable().map(|(n, i, used, bytes)| (used, n.to_string(), i, bytes)).collect();
        let mut held: usize = all.iter().map(|(.., bytes)| bytes).sum();
        if held <= limit {
            return false;
        }
        all.sort_unstable();
        for (_, table, i, bytes) in all {
            if held <= limit {
                break;
            }
            held -= bytes;
            let c = &mut self.table_mut(&table).expect("listed").columns[i];
            if let Held::Stored(s) = &c.held {
                let new = Stored { origin: s.origin.clone(), loaded: OnceLock::new(), used: AtomicU64::new(0) };
                c.held = Held::Stored(Arc::new(new));
            }
        }
        true
    }
}

/// Add a range behind all others.
#[doc(hidden)]
pub fn push(out: &mut Rows, r: Range<u64>) {
    match out.last_mut() {
        _ if r.is_empty() => {}
        Some(l) if l.end == r.start => l.end = r.end,
        _ => out.push(r),
    }
}

/// The places `gone` and those of the rows that are then at the positions `removed`.
pub fn remove_more(gone: &[Range<u64>], removed: &[Range<u64>]) -> Rows {
    let mut out = Rows::new();
    let mut before = 0;
    let mut gone = gone.iter().peekable();
    for r in removed {
        let mut at = r.start;
        // Every gap that lies before the end of the range, which may be split by it.
        while let Some(g) = gone.next_if(|g| g.start - before < r.end) {
            let position = g.start - before;
            if position > at {
                push(&mut out, at + before..g.start);
                at = position;
            }
            push(&mut out, g.clone());
            before += g.end - g.start;
        }
        push(&mut out, at + before..r.end + before);
    }
    gone.for_each(|g| push(&mut out, g.clone()));
    out
}
