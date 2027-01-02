//! Groupings and joins that need more memory than they may use.
//!
//! Only a query that has failed for that reason once is run again in this way. Rows are then divided by the hash
//! of their key into partitions, which go to a temporary file. Rows with equal keys are in the same one,
//! so partitions are finished one by one, each as if it was all there is. That happens when the operators above
//! ask for rows, so the results need not fit into memory together either.

use super::group::{CELLS, Groups, Router, Shape, each_key, hash_cells};
use super::join::gather;
use super::*;
use jssdb_jqir::Windowed;
use std::io;
use jssdb_storage::Scratch;
use std::path::Path;
use std::sync::{Condvar, atomic::AtomicBool};

/// Partitions are written in turn, so with many each piece is small.
const MAX_PARTITIONS: usize = 1024;
const MIN_PARTITIONS: usize = 16;
const SMALLEST_BLOCK: usize = 4 << 10;
/// More memory for each worker makes it slower, because less of it is in the cache.
const MAX_SHARE: usize = 32 << 20;
/// Dividing more rows at once takes longer for each, because they are not in the cache then.
const MOST_AT_ONCE: usize = 8 << 20;
/// Rows that are read before they are used.
const TOGETHER: usize = 1 << 13;
/// Rows of a partition after which it is clear how many groups there will be.
const JUDGED: usize = 1 << 12;

fn failed(e: io::Error) -> Error {
    Error::Storage(format!("cannot use a temporary file: {e}"))
}

/// How the values of a column were written.
#[derive(Clone, Copy)]
enum Kind<'a> {
    Unused,
    I64(Packed),
    F64,
    /// With how the lengths were written.
    Str(Packed),
    Codes(Packed, &'a Dictionary),
}

/// Numbers as the distance from the smallest one, in as many bytes as the largest distance needs.
#[derive(Clone, Copy)]
struct Packed {
    from: i64,
    width: usize,
}

/// Call `$f` with a type of `$width` bytes, if it is not 0.
macro_rules! each_size {
    ($width:expr, $t:ident => $f:expr) => {
        match $width {
            0 => {}
            1 => { type $t = u8; $f }
            2 => { type $t = u16; $f }
            4 => { type $t = u32; $f }
            _ => { type $t = u64; $f }
        }
    };
}

impl Packed {
    fn of(values: impl Iterator<Item = i64>) -> Packed {
        let (from, to) = values.fold((i64::MAX, i64::MIN), |(a, b), x| (a.min(x), b.max(x)));
        let width = match to.wrapping_sub(from) as u64 {
            0 => 0,
            1..=0xff => 1,
            0x100..=0xffff => 2,
            0x1_0000..=0xffff_ffff => 4,
            _ => 8,
        };
        Packed { from, width }
    }

    /// Takes the bytes of `n` numbers off the front of `bytes`.
    fn read(self, bytes: &mut &[u8], n: usize, mut f: impl FnMut(i64)) {
        let mine = take(bytes, n * self.width);
        if self.width == 0 {
            (0..n).for_each(|_| f(self.from));
        }
        each_size!(self.width, T => {
            let all = mine.as_chunks::<{ size_of::<T>() }>().0;
            all.iter().for_each(|x| f(self.from.wrapping_add(T::from_ne_bytes(*x) as i64)))
        });
    }
}

fn take<'b>(bytes: &mut &'b [u8], n: usize) -> &'b [u8] {
    let (head, tail) = bytes.split_at(n);
    *bytes = tail;
    head
}

/// Some rows in the file.
struct Block<'a> {
    at: u64,
    bytes: usize,
    rows: usize,
    /// With whether there is a flag for each value that says that it is no NULL.
    cols: Arc<[(Kind<'a>, bool)]>,
}

/// Rows on their way to the file, each with its partition. They are read in order and written to one place for each
/// partition, which is faster than to collect the rows of each partition from everywhere.
struct Divided<'r> {
    rows: &'r [u32],
    parts: &'r [u16],
}

impl Divided<'_> {
    fn each(&self) -> impl Iterator<Item = (usize, usize)> {
        self.rows.iter().zip(self.parts).map(|(r, p)| (*r as usize, usize::from(*p)))
    }

    /// Write `N` bytes for each row to the place of its partition, which moves on. `value` gets the number of the row here and in its column.
    #[inline(always)]
    fn put<const N: usize>(&self, at: &mut [usize], out: &mut [u8], value: impl Fn(usize, usize) -> [u8; N]) {
        for (n, (row, part)) in self.each().enumerate() {
            let to = at[part];
            out[to..to + N].copy_from_slice(&value(n, row));
            at[part] = to + N;
        }
    }

    fn numbers(&self, p: Packed, at: &mut [usize], out: &mut [u8], value: impl Fn(usize, usize) -> i64) {
        each_size!(p.width, T => self.put(at, out, |n, i| (value(n, i).wrapping_sub(p.from) as T).to_ne_bytes()));
    }

    /// Where the blocks of the partitions begin and end, and what is in them.
    fn write<'a>(&self, cols: &[Vector<'a>], partitions: usize) -> (Vec<u8>, Vec<usize>, Vec<(Kind<'a>, bool)>) {
        let rows = || self.rows.iter().map(|r| *r as usize);
        let mut sizes = vec![0; partitions + 1];
        let mut width = 0;
        let (mut kinds, mut lengths) = (vec![], vec![]);
        for v in cols {
            let mut long = vec![];
            let kind = match &v.data {
                Data::I64(d) => Kind::I64(Packed::of(rows().map(|i| d[i]))),
                Data::Bool(_) => Kind::I64(Packed { from: 0, width: 1 }),
                Data::F64(_) => Kind::F64,
                Data::Dict(c, d) => Kind::Codes(Packed::of(rows().map(|i| i64::from(c[i]))), d),
                d @ (Data::Str(_) | Data::Flat(..)) => {
                    long.extend(rows().map(|i| d.text(i).len()));
                    self.parts.iter().zip(&long).for_each(|(p, n)| sizes[usize::from(*p) + 1] += n);
                    Kind::Str(Packed::of(long.iter().map(|n| *n as i64)))
                }
                _ => Kind::Unused,
            };
            width += usize::from(v.valid.is_some()) + match kind {
                Kind::Unused => 0,
                Kind::F64 => 8,
                Kind::I64(p) | Kind::Str(p) | Kind::Codes(p, _) => p.width,
            };
            kinds.push((kind, v.valid.is_some()));
            lengths.push(long);
        }
        self.parts.iter().for_each(|p| sizes[usize::from(*p) + 1] += width);
        (0..partitions).for_each(|p| sizes[p + 1] += sizes[p]);
        let (mut places, mut bytes) = (sizes.clone(), vec![0; sizes[partitions]]);
        let (at, out) = (&mut places[..], &mut bytes[..]);
        for ((v, (kind, _)), long) in cols.iter().zip(&kinds).zip(&lengths) {
            if let Some(bits) = &v.valid {
                self.put(at, out, |_, i| [u8::from(get_bit(bits, i))]);
            }
            match (&v.data, kind) {
                (Data::I64(d), Kind::I64(p)) => self.numbers(*p, at, out, |_, i| d[i]),
                (Data::Bool(b), Kind::I64(p)) => self.numbers(*p, at, out, |_, i| i64::from(get_bit(b, i))),
                (Data::F64(d), _) => self.put(at, out, |_, i| d[i].to_bits().to_ne_bytes()),
                (Data::Dict(c, _), Kind::Codes(p, _)) => self.numbers(*p, at, out, |_, i| i64::from(c[i])),
                (d, Kind::Str(p)) => {
                    self.numbers(*p, at, out, |n, _| long[n] as i64);
                    for (row, part) in self.each() {
                        let (text, to) = (d.text(row).as_bytes(), at[part]);
                        at[part] = to + text.len();
                        copy(text, &mut out[to..to + text.len()]);
                    }
                }
                _ => {}
            }
        }
        (bytes, sizes, kinds)
    }
}

/// Without a call for 8 to 16 bytes, such as most numbers of documents.
#[inline]
fn copy(from: &[u8], to: &mut [u8]) {
    if let (Some(a), Some(b), 8..=16) = (from.first_chunk::<8>(), from.last_chunk::<8>(), to.len()) {
        *to.first_chunk_mut().expect("as long") = *a;
        *to.last_chunk_mut().expect("as long") = *b;
    } else {
        to.copy_from_slice(from);
    }
}

impl<'a> Gathered<'a> {
    /// Append what `Divided::write` wrote.
    fn read(&mut self, (kind, flags): (Kind<'a>, bool), rows: usize, bytes: &mut &[u8]) -> Result<()> {
        if flags {
            self.valid.resize(self.len, true);
            self.valid.extend(take(bytes, rows).iter().map(|v| *v != 0));
        } else if !self.valid.is_empty() {
            self.valid.resize(self.len + rows, true);
        }
        match (kind, &mut self.data) {
            (Kind::I64(p), Data::I64(d)) => {
                let d = d.to_mut();
                d.reserve(rows);
                p.read(bytes, rows, |x| d.push(x));
            }
            (Kind::F64, Data::F64(d)) => {
                let words = take(bytes, 8 * rows).as_chunks::<8>().0;
                d.to_mut().extend(words.iter().map(|w| f64::from_bits(u64::from_ne_bytes(*w))));
            }
            (Kind::Codes(p, _), Data::Dict(c, _)) => p.read(bytes, rows, |x| c.to_mut().push(x as u32)),
            (Kind::Str(p), Data::Flat(f, _)) => {
                let f = own(f);
                let (first, mut end) = (f.offsets.len(), f.bytes.len());
                p.read(bytes, rows, |n| {
                    end += n as usize;
                    f.offsets.push(end);
                });
                let wrong = || failed(io::ErrorKind::InvalidData.into());
                f.bytes.push_str(std::str::from_utf8(take(bytes, end - f.bytes.len())).map_err(|_| wrong())?);
                if !f.offsets[first..].iter().all(|o| f.bytes.is_char_boundary(*o)) {
                    return Err(wrong());
                }
            }
            (Kind::Unused, Data::Unused) => {}
            _ => unreachable!("see `suits`"),
        }
        self.len += rows;
        Ok(())
    }

    /// Whether `read` can append this.
    fn suits(&self, kind: Kind<'a>) -> bool {
        match (kind, &self.data) {
            (Kind::Codes(_, d), Data::Dict(_, e)) => std::ptr::eq(d, *e),
            (Kind::Str(_), d) => matches!(d, Data::Flat(..)),
            (Kind::Codes(..), _) => false,
            _ => true,
        }
    }

    /// Nothing yet, but ready for `read`.
    fn ready(kind: Kind<'a>) -> Self {
        let data = match kind {
            Kind::Unused => Data::Unused,
            Kind::I64(_) => Data::I64(vec![].into()),
            Kind::F64 => Data::F64(vec![].into()),
            Kind::Str(_) => Flat::default().into(),
            Kind::Codes(_, d) => Data::Dict(vec![].into(), d),
        };
        Gathered { data, len: 0, valid: vec![], text: 0 }
    }
}

/// Rows in a temporary file, by partition.
pub(super) struct Spilled<'a> {
    file: Scratch,
    parts: Vec<Mutex<Vec<Block<'a>>>>,
}

impl<'a> Spilled<'a> {
    fn new(dir: Option<&Path>, parts: usize) -> Result<Self> {
        Ok(Spilled { file: Scratch::new(dir)?, parts: (0..parts).map(|_| Mutex::default()).collect() })
    }

    fn blocks(&self, part: usize) -> std::sync::MutexGuard<'_, Vec<Block<'a>>> {
        self.parts[part].lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Rows of a partition, and the bytes that they take in the file.
    fn size(&self, part: usize) -> (usize, usize) {
        self.blocks(part).iter().fold((0, 0), |(r, b), x| (r + x.rows, b + x.bytes))
    }

    fn rows(&self) -> usize {
        (0..self.parts.len()).map(|p| self.size(p).0).sum()
    }

    /// All rows of a partition.
    fn gather(&self, part: usize, rows: usize, types: &[Option<DataType>], memory: &'a Memory) -> Result<(Vec<Vector<'a>>, Held<'a>)> {
        let (mut cols, mut held): (Vec<_>, _) = (types.iter().map(|t| Gathered::new(*t)).collect(), memory.nothing());
        cols.iter_mut().try_for_each(|c| c.reserve(rows, &mut held))?;
        self.read(part, |block, n| {
            let all: Vec<u32> = (0..n as u32).collect();
            for ((to, from), t) in cols.iter_mut().zip(block).zip(types) {
                to.append(&from.finish(*t), &all);
            }
            held.set(cols.iter().map(Gathered::bytes).sum())
        })?;
        Ok((cols.into_iter().zip(types).map(|(g, t)| g.finish(*t)).collect(), held))
    }

    /// Pass on the rows of a partition, some blocks at a time.
    fn read(&self, part: usize, mut f: impl FnMut(Vec<Gathered<'a>>, usize) -> Result<()>) -> Result<()> {
        // It is read once, or again after an error.
        let blocks = self.blocks(part);
        let (mut cols, mut rows, mut bytes): (Vec<Gathered>, _, _) = (vec![], 0, vec![]);
        for b in &*blocks {
            if rows >= TOGETHER || !cols.iter().zip(&*b.cols).all(|(c, (kind, _))| c.suits(*kind)) {
                f(std::mem::take(&mut cols), std::mem::take(&mut rows))?;
            }
            if cols.is_empty() {
                cols = b.cols.iter().map(|(kind, _)| Gathered::ready(*kind)).collect();
            }
            self.file.read_into(b.at, b.bytes, &mut bytes)?;
            let mut rest = &bytes[..];
            cols.iter_mut().zip(&*b.cols).try_for_each(|(c, kind)| c.read(*kind, b.rows, &mut rest))?;
            rows += b.rows;
        }
        if rows > 0 { f(cols, rows) } else { Ok(()) }
    }
}

/// Takes rows that need not go to the file.
trait Home<'a>: Sync {
    /// The partition of each row is given. Returns of which partitions the rows were taken.
    fn take(&self, cols: &[Vector<'a>], parts: &[u16], partitions: usize) -> Result<Vec<bool>>;
}

/// Divides rows into partitions, some at a time.
struct Scatter<'a, 's> {
    to: &'s Spilled<'a>,
    home: Option<&'s dyn Home<'a>>,
    /// Keys are one integer column, which `Groups::route` treats in its own way.
    integers: bool,
    router: Router,
    types: &'s [Option<DataType>],
    /// Rows that are not divided yet, and the partition of each.
    cols: Vec<Gathered<'a>>,
    parts: Vec<u16>,
    hashes: Vec<u64>,
    held: Held<'a>,
    share: usize,
    /// Whether any rows are elsewhere.
    written: bool,
}

impl<'a, 's> Scatter<'a, 's> {
    fn new(to: &'s Spilled<'a>, integers: bool, types: &'s [Option<DataType>], held: Held<'a>, share: usize) -> Self {
        let cols = types.iter().map(|t| Gathered::new(*t)).collect();
        let router = Router::Hash { partitions: to.parts.len() };
        Scatter { to, home: None, integers, router, types, cols, parts: vec![], hashes: vec![], held, share, written: false }
    }

    fn add(&mut self, keys: &[Vector<'a>], cols: &[Option<&Vector<'a>>], len: usize, sel: &[u64]) -> Result<()> {
        let (router, parts) = (self.router, &mut self.parts);
        let mut rows = Vec::with_capacity(len);
        if self.integers {
            each_key(&keys[0], sel, |i, key| {
                rows.push(i as u32);
                parts.push(router.int(key) as u16);
            });
        } else {
            hash_cells(keys, len, sel, &CELLS, &mut self.hashes);
            let hashes = &self.hashes;
            k::for_each_set(sel, |i| {
                rows.push(i as u32);
                parts.push(router.hashed(hashes[i]) as u16);
            });
        }
        for (g, v) in self.cols.iter_mut().zip(cols) {
            match v {
                Some(v) => {
                    g.pack_text(v);
                    g.append(v, &rows);
                }
                None => g.len += rows.len(),
            }
        }
        let bytes = self.cols.iter().map(Gathered::bytes).sum::<usize>() + 2 * self.parts.capacity();
        // What goes to the file is put together in memory and takes less than this.
        if bytes > (self.share / 3 * 2).min(MOST_AT_ONCE) || self.held.set(2 * bytes).is_err() { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<()> {
        if self.parts.is_empty() {
            return Ok(());
        }
        self.written = true;
        let new = self.types.iter().map(|t| Gathered::new(*t)).collect();
        let cols: Vec<_> = std::mem::replace(&mut self.cols, new).into_iter().zip(self.types).map(|(g, t)| g.finish(*t)).collect();
        let (count, mut parts) = (self.to.parts.len(), std::mem::take(&mut self.parts));
        let mut rows: Vec<u32> = (0..parts.len() as u32).collect();
        if let Some(home) = self.home {
            let taken = home.take(&cols, &parts, count)?;
            if taken.iter().any(|t| *t) {
                let mut left = parts.iter().map(|p| !taken[usize::from(*p)]);
                rows.retain(|_| left.next() == Some(true));
                parts.retain(|p| !taken[usize::from(*p)]);
            }
        }
        if !rows.is_empty() {
            let (bytes, places, kinds) = Divided { rows: &rows, parts: &parts }.write(&cols, count);
            drop(cols);
            let mut counts = vec![0; count];
            parts.iter().for_each(|p| counts[usize::from(*p)] += 1);
            let (start, kinds) = (self.to.file.write(&bytes)?, Arc::from(kinds));
            for (p, rows) in counts.into_iter().enumerate().filter(|(_, n)| *n > 0) {
                let block = Block { at: start + places[p] as u64, bytes: places[p + 1] - places[p], rows, cols: Arc::clone(&kinds) };
                self.to.blocks(p).push(block);
            }
        }
        self.held.set(0)
    }
}

/// Lets partitions run side by side as long as their memory together is within bounds.
struct Turns {
    budget: usize,
    used: Mutex<usize>,
    freed: Condvar,
}

struct Turn<'t>(&'t Turns, usize);

impl Turns {
    fn wait(&self, bytes: usize) -> Turn<'_> {
        let bytes = bytes.min(self.budget);
        let used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        let full = |used: &mut usize| *used + bytes > self.budget;
        *self.freed.wait_while(used, full).unwrap_or_else(PoisonError::into_inner) += bytes;
        Turn(self, bytes)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.used.lock().unwrap_or_else(PoisonError::into_inner) -= self.1;
        self.0.freed.notify_all();
    }
}

/// Rows that are computed one partition at a time, when they are needed.
pub(super) trait Parts<'a>: Send + Sync {
    fn count(&self) -> usize;
    /// At most so many rows, as a guess.
    fn rows(&self) -> usize;
    fn run(&self, part: usize, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()>;
}

pub(super) fn each_batch<'a>(cols: &[Vector<'a>], len: usize, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
    for start in (0..len).step_by(o.batch) {
        let n = o.batch.min(len - start);
        sink(Batch { len: n, cols: cols.iter().map(|v| v.slice(start, n)).collect(), sel: ones(n).into() })?;
    }
    Ok(())
}

/// Groups in memory as long as they are few. Then all further rows are scattered.
struct Grouping<'a, 's> {
    groups: Groups<'a>,
    /// What the groups may take.
    room: usize,
    rows: Scatter<'a, 's>,
    spilling: bool,
}

impl<'a> Partial<'a> for Grouping<'a, '_> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let inputs = self.groups.inputs(b)?;
        self.spilling |= self.groups.held.bytes() > self.room;
        if !self.spilling {
            return self.groups.update(b.len, &b.sel, &inputs);
        }
        let (keys, args) = &inputs;
        let cols: Vec<_> = keys.iter().map(Some).chain(args.iter().map(Option::as_ref)).collect();
        self.rows.add(keys, &cols, b.len, &b.sel)
    }
}

/// A table of groups for each partition, which all workers fill as long as there is room. Each of them having tables of its own
/// would take many times as much.
struct Tables<'a> {
    parts: Vec<Mutex<Table<'a>>>,
    shape: Arc<Shape<'a>>,
    /// What these and all others of the query may hold together, see `Memory::kept`.
    room: usize,
    /// Whether no table takes any more rows.
    all_full: AtomicBool,
}

struct Table<'a> {
    groups: Option<Groups<'a>>,
    /// Its bytes in `Memory::kept`.
    kept: usize,
    /// Further rows go to the file.
    full: bool,
}

impl<'a> Tables<'a> {
    fn part(&self, part: usize) -> std::sync::MutexGuard<'_, Table<'a>> {
        self.parts[part].lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether there was room.
    fn add(&self, table: &mut Table<'a>, cols: &[Vector<'a>], rows: &[u32]) -> Result<bool> {
        if table.full {
            return Ok(false);
        }
        let before = table.kept;
        // Arrays grow to twice their size. If every table was about to do that, there must be room for it.
        let more = before + 2 * rows.len() * self.shape.width();
        if self.shape.memory.kept().load(Ordering::Relaxed) + more > self.room {
            table.full = true;
            return Ok(false);
        }
        let groups = table.groups.get_or_insert_with(|| self.shape.groups(None));
        let (key_types, arg_types) = (&self.shape.key_types, &self.shape.arg_types);
        let (keys, args) = cols.split_at(key_types.len());
        for rows in rows.chunks(BATCH) {
            let keys = keys.iter().zip(key_types).map(|(v, t)| gather(v, *t, rows)).collect();
            let args = args.iter().zip(arg_types).map(|(v, t)| t.map(|t| gather(v, Some(t), rows))).collect();
            groups.update(rows.len(), &ones(rows.len()), &(keys, args))?;
        }
        table.kept = groups.held.bytes();
        self.shape.memory.kept().fetch_add(table.kept, Ordering::Relaxed);
        self.shape.memory.kept().fetch_sub(before, Ordering::Relaxed);
        Ok(true)
    }

    /// The groups of a partition, which nobody needs here any more.
    fn take(&self, part: usize) -> Option<Groups<'a>> {
        let mut table = self.part(part);
        self.shape.memory.kept().fetch_sub(std::mem::take(&mut table.kept), Ordering::Relaxed);
        table.groups.take()
    }
}

impl Drop for Tables<'_> {
    fn drop(&mut self) {
        (0..self.parts.len()).for_each(|p| drop(self.take(p)));
    }
}

impl<'a> Home<'a> for Tables<'a> {
    fn take(&self, cols: &[Vector<'a>], parts: &[u16], partitions: usize) -> Result<Vec<bool>> {
        if self.all_full.load(Ordering::Relaxed) {
            return Ok(vec![false; partitions]);
        }
        // Rows by partition.
        let mut ends = vec![0u32; partitions + 1];
        parts.iter().for_each(|p| ends[usize::from(*p) + 1] += 1);
        (0..partitions).for_each(|p| ends[p + 1] += ends[p]);
        let starts = ends.clone();
        let mut rows = vec![0u32; parts.len()];
        for (i, p) in parts.iter().enumerate() {
            let end = &mut ends[usize::from(*p)];
            rows[*end as usize] = i as u32;
            *end += 1;
        }
        let mine = |p: usize| &rows[starts[p] as usize..starts[p + 1] as usize];
        let (mut taken, mut later) = (vec![false; partitions], vec![]);
        for p in (0..partitions).filter(|p| !mine(*p).is_empty()) {
            match self.parts[p].try_lock() {
                Ok(mut table) => taken[p] = self.add(&mut table, cols, mine(p))?,
                // Another worker is there now.
                Err(_) => later.push(p),
            }
        }
        for p in later {
            taken[p] = self.add(&mut self.part(p), cols, mine(p))?;
        }
        if (0..partitions).all(|p| !taken[p] && !mine(p).is_empty()) {
            self.all_full.store(true, Ordering::Relaxed);
        }
        Ok(taken)
    }
}

/// The groups that the workers found first, those of all partitions, and the rows for which there was no room.
struct Regroup<'a> {
    tables: Tables<'a>,
    /// With their keys and what belongs to each partition.
    first: Vec<(Groups<'a>, Vec<Vector<'a>>, Vec<Vec<u32>>)>,
    rows: Spilled<'a>,
    turns: Turns,
    _routes: Held<'a>,
}

impl<'a> Parts<'a> for Regroup<'a> {
    fn count(&self) -> usize {
        self.rows.parts.len()
    }
    fn rows(&self) -> usize {
        let known: usize = (0..self.count()).map(|p| self.tables.part(p).groups.as_ref().map_or(0, Groups::len)).sum();
        self.rows.rows() + known + self.first.iter().map(|f| f.0.len()).sum::<usize>()
    }
    fn run(&self, part: usize, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
        let shape = &self.tables.shape;
        let (rows, bytes) = self.rows.size(part);
        let table = self.tables.take(part);
        let known = self.first.iter().map(|f| f.2[part].len()).sum::<usize>() + table.as_ref().map_or(0, Groups::len);
        if rows + known == 0 {
            return Ok(());
        }
        let _turn = self.turns.wait((rows + known) * shape.width() * 2 + bytes);
        let mut g = table.unwrap_or_else(|| shape.groups(None));
        for (groups, keys, routes) in &self.first {
            g.merge(groups, keys, &routes[part])?;
        }
        let (before, mut seen) = (g.len(), 0);
        self.rows.read(part, |cols, n| {
            let _held = shape.memory.hold(cols.iter().map(Gathered::bytes).sum())?;
            g.absorb(cols, &shape.key_types, &shape.arg_types, o.batch)?;
            if seen < JUDGED && seen + n >= JUDGED {
                g.expect_from(seen + n, g.len() - before, rows - seen - n);
            }
            seen += n;
            Ok(())
        })?;
        let chunk = g.finish(&shape.types)?;
        each_batch(&chunk.cols, chunk.len, o, sink)
    }
}

/// The build side of a join: `None` in place of what is not read.
struct Side<'a, 's> {
    keys: &'s [usize],
    rows: Scatter<'a, 's>,
    simd: SimdLevel,
}

impl<'a> Partial<'a> for Side<'a, '_> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let keys: Vec<_> = self.keys.iter().map(|c| b.cols[*c].settle(b.len, Some(&b.sel), self.simd)).collect();
        // Those that are not read count their rows all the same.
        let cols: Vec<_> = b.cols.iter().zip(self.rows.types).map(|(v, t)| t.map(|_| v)).collect();
        self.rows.add(&keys, &cols, b.len, &b.sel)
    }
}

/// A join of two sides that were divided alike.
struct Rejoin<'a> {
    /// With one thread, since partitions run side by side.
    exec: Exec<'a>,
    on: Vec<(usize, usize)>,
    kind: JoinKind,
    condition: Option<&'a Expr>,
    /// Of all columns of the right side.
    types: Vec<Option<DataType>>,
    probe_types: Vec<Option<DataType>>,
    build_types: Vec<Option<DataType>>,
    probe_all: Vec<Option<DataType>>,
    left: Spilled<'a>,
    right: Spilled<'a>,
    turns: Turns,
}

impl<'a> Parts<'a> for Rejoin<'a> {
    fn count(&self) -> usize {
        self.left.parts.len()
    }
    fn rows(&self) -> usize {
        self.left.rows()
    }
    fn run(&self, part: usize, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
        let ((probes, some), (rows, bytes)) = (self.left.size(part), self.right.size(part));
        if probes == 0 || rows == 0 && matches!(self.kind, JoinKind::Inner | JoinKind::Semi) {
            return Ok(());
        }
        let _turn = self.turns.wait(3 * bytes + rows * 24 + some / self.left.blocks(part).len());
        let memory = self.exec.memory;
        let (cols, held) = self.right.gather(part, rows, &self.types, memory)?;
        let (probe, build) = (self.probe_types.clone(), self.build_types.clone());
        let mut table = self.exec.index(&self.on, &self.types, (cols, held, rows), None, probes, probe, build, false)?;
        (table.kind, table.condition) = (self.kind, self.condition);
        self.left.read(part, |block, n| {
            let _held = memory.hold(block.iter().map(Gathered::bytes).sum())?;
            let cols: Vec<_> = block.into_iter().zip(&self.probe_all).map(|(g, t)| g.finish(*t)).collect();
            each_batch(&cols, n, o, &mut |b| table.probe(&b, o, sink))
        })
    }
}

/// The input of window functions, divided by what they are partitioned by.
struct Rewindow<'a> {
    /// With one thread, since partitions run side by side.
    exec: Exec<'a>,
    partition: &'a [usize],
    order: &'a [SortKey],
    funcs: &'a [Windowed],
    types: Vec<DataType>,
    rows: Spilled<'a>,
    turns: Turns,
}

impl<'a> Parts<'a> for Rewindow<'a> {
    fn count(&self) -> usize {
        self.rows.parts.len()
    }
    fn rows(&self) -> usize {
        self.rows.rows()
    }
    fn run(&self, part: usize, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
        let (rows, bytes) = self.rows.size(part);
        if rows == 0 {
            return Ok(());
        }
        let _turn = self.turns.wait(3 * bytes + rows * (48 + 16 * self.funcs.len()));
        let types: Vec<_> = self.types.iter().map(|t| Some(*t)).collect();
        let (cols, held) = self.rows.gather(part, rows, &types, self.exec.memory)?;
        let input = Chunk { len: rows, cols, _held: held };
        for c in self.exec.windows(vec![input], &self.types, self.partition, self.order, self.funcs)? {
            each_batch(&c.cols, c.len, o, sink)?;
        }
        Ok(())
    }
}

impl<'a> Exec<'a> {
    /// Window functions with partitions, some partitions at a time.
    pub(super) fn rewindow(
        &self,
        partition: &'a [usize],
        order: &'a [SortKey],
        funcs: &'a [Windowed],
        input: &'a Node,
    ) -> Result<Vec<Pipeline<'a>>> {
        let types = self.types(input)?;
        let input = self.pipelines(input, &vec![true; types.len()])?;
        let some: Vec<_> = types.iter().map(|t| Some(*t)).collect();
        let width: usize = some.iter().map(|t| Gathered::width(*t)).sum();
        let parts = self.partitions(self.input_rows(&input).saturating_mul(3 * width + 48 + 16 * funcs.len()));
        let rows = Spilled::new(self.db.scratch(), parts)?;
        let new = || Side { keys: partition, rows: Scatter::new(&rows, false, &some, self.memory.nothing(), self.share() / 2), simd: self.opts.simd };
        let mut workers = self.fold(&input, new)?;
        self.flush(&mut workers, |s| &mut s.rows)?;
        drop(workers);
        let exec = Exec { opts: self.opts.with_threads(1), ..*self };
        let source = Rewindow { exec, partition, order, funcs, types, rows, turns: self.turns() };
        Ok(vec![Pipeline { source: Source::Parts(Arc::new(source)), ops: vec![], stage: 0, top: None }])
    }

    /// What one worker may keep for a purpose, if there is another one at the same time.
    fn share(&self) -> usize {
        self.opts.spill.unwrap_or((self.memory.limit() / (4 * self.opts.threads)).min(MAX_SHARE))
    }

    fn turns(&self) -> Turns {
        let left = self.memory.limit().saturating_sub(self.memory.kept().load(Ordering::Relaxed));
        Turns { budget: left / 2, used: Mutex::new(0), freed: Condvar::new() }
    }

    /// Enough that each worker can have one in memory, if `bytes` are divided.
    fn partitions(&self, bytes: usize) -> usize {
        // A worker writes all partitions at once, and tiny pieces would cost more than they hold.
        let most = (self.share() / SMALLEST_BLOCK).clamp(MIN_PARTITIONS, MAX_PARTITIONS);
        (bytes / self.share().max(1)).clamp(MIN_PARTITIONS, most)
    }

    /// Write what the workers still have.
    fn flush<'t, T: Send>(&self, workers: &mut [T], rows: impl Fn(&mut T) -> &mut Scatter<'a, 't> + Sync) -> Result<()> where 'a: 't {
        let (next, all) = (AtomicUsize::new(0), workers.iter_mut().map(Mutex::new).collect::<Vec<_>>());
        parallel(all.len(), |_| {
            while let Some(w) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                rows(&mut w.lock().unwrap_or_else(PoisonError::into_inner)).flush()?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// The groups of an aggregate with keys, partition by partition.
    pub(super) fn regroup(&self, shape: Shape<'a>, input: &[Pipeline<'a>]) -> Result<Vec<Pipeline<'a>>> {
        let parts = self.partitions(self.input_rows(input).saturating_mul(3 * shape.width()));
        let rows = Spilled::new(self.db.scratch(), parts)?;
        let types: Vec<_> = shape.key_types.iter().chain(&shape.arg_types).copied().collect();
        let share = self.share();
        let tables = Tables {
            parts: (0..parts).map(|_| Mutex::new(Table { groups: None, kept: 0, full: false })).collect(),
            shape: Arc::new(shape),
            all_full: AtomicBool::new(false),
            room: if self.lean { 0 } else { self.opts.spill.unwrap_or(self.memory.limit() / 4) },
        };
        let new = || {
            let mut rows = Scatter::new(&rows, tables.shape.integers(), &types, self.memory.nothing(), share);
            rows.home = Some(&tables);
            // Arrays grow to twice their size, while the old ones are still there.
            Grouping { groups: tables.shape.groups(None), room: share / 3, rows, spilling: false }
        };
        let mut workers = self.fold(input, new)?;
        self.flush(&mut workers, |w| &mut w.rows)?;
        let first: Vec<_> = workers.into_iter().map(|w| w.groups).collect();
        let _routes = self.memory.hold(4 * first.iter().map(Groups::len).sum::<usize>())?;
        let one = |mut g: Groups<'a>| {
            let keys = g.take_cells(&tables.shape.key_types);
            g.settle()?;
            let routes = g.route(Router::Hash { partitions: parts })?;
            Ok((g, keys, routes))
        };
        let first = first.into_iter().map(one).collect::<Result<_>>()?;
        let source = Regroup { tables, first, rows, turns: self.turns(), _routes };
        Ok(vec![Pipeline { source: Source::Parts(Arc::new(source)), ops: vec![], stage: 0, top: None }])
    }

    /// Join two inputs, whose types are given for the columns that are used. In memory if the right one is small.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rejoin(
        &self,
        (kind, condition): (JoinKind, Option<&'a Expr>),
        on: &[(usize, usize)],
        (mut left, right): (Vec<Pipeline<'a>>, Vec<Pipeline<'a>>),
        (probe_all, types): (Vec<Option<DataType>>, Vec<Option<DataType>>),
        (probe_types, build_types): (Vec<Option<DataType>>, Vec<Option<DataType>>),
    ) -> Result<Vec<Pipeline<'a>>> {
        let width: usize = types.iter().map(|t| Gathered::width(*t)).sum();
        // Besides the rows themselves there is an index.
        let parts = self.partitions(self.input_rows(&right).saturating_mul(3 * width + 24));
        let (left_keys, right_keys): (Vec<_>, Vec<_>) = on.iter().copied().unzip();
        let divide = |input: &[Pipeline<'a>], keys: &[usize], types: &[Option<DataType>], keep: bool| {
            let to = Spilled::new(self.db.scratch(), parts)?;
            let share = self.share() / 2;
            let new = || Side { keys, rows: Scatter::new(&to, false, types, self.memory.nothing(), share), simd: self.opts.simd };
            let mut done = self.fold(input, new)?;
            let mut kept = vec![];
            if keep && done.iter().all(|s| !s.rows.written) {
                kept.extend(done.into_iter().map(|s| (s.rows.cols, s.rows.held)));
            } else {
                self.flush(&mut done, |s| &mut s.rows)?;
                drop(done);
            }
            Ok::<_, Error>((to, kept))
        };
        let (right, kept) = divide(&right, &right_keys, &types, true)?;
        if !kept.is_empty() {
            let (mut cols, mut held): (Vec<_>, _) = (types.iter().map(|t| Gathered::new(*t)).collect(), self.memory.nothing());
            let mut count = 0;
            for (mine, _held) in kept {
                let n = mine[0].len;
                let all: Vec<u32> = (0..n as u32).collect();
                for ((to, from), t) in cols.iter_mut().zip(mine).zip(&types) {
                    to.reserve(n, &mut held)?;
                    to.append(&from.finish(*t), &all);
                }
                held.set(cols.iter().map(Gathered::bytes).sum())?;
                count += n;
            }
            let cols = cols.into_iter().zip(&types).map(|(g, t)| g.finish(*t)).collect();
            let probes = self.input_rows(&left);
            let mut table = self.index(on, &types, (cols, held, count), None, probes, probe_types, build_types, false)?;
            (table.kind, table.condition) = (kind, condition);
            let table = Arc::new(table);
            left.iter_mut().for_each(|p| p.ops.push(Op::Probe(table.clone())));
            return Ok(left);
        }
        let (left, _) = divide(&left, &left_keys, &probe_all, false)?;
        let exec = Exec { opts: self.opts.with_threads(1), ..*self };
        let (on, turns) = (on.to_vec(), self.turns());
        let source = Rejoin { exec, on, kind, condition, types, probe_types, build_types, probe_all, left, right, turns };
        Ok(vec![Pipeline { source: Source::Parts(Arc::new(source)), ops: vec![], stage: 0, top: None }])
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    type Maker = Box<dyn Fn(i64) -> Value>;

    #[test]
    fn rows_come_back_from_the_file_as_they_were() {
        const PARTS: usize = 20;
        let rows: Vec<_> = (0..300).map(|i| vec![Value::Utf8(format!("w{}", i % 9))]).collect();
        let mut words = jssdb_storage::Table::from_rows(vec![jssdb_types::Field::new("w", DataType::Utf8, false)], &rows).unwrap();
        words.encode_text("words");
        let ColumnData::Dictionary { codes, dictionary } = words.columns()[0].data() else { panic!("expected codes") };
        // Numbers of every width, also those whose distance does not fit into an i64, and texts of different length.
        let number = |width: u32| move |i: i64| match width {
            0 => Value::Int64(-7),
            64 => Value::Int64([i64::MIN, i64::MAX, 0][i as usize % 3]),
            w => Value::Int64(i * 7919 % (1 << w) - 50),
        };
        let text = |i: i64| Value::Utf8("é".repeat((i * 31 % [3, 200, 9][i as usize / 400 % 3]) as usize));
        let sometimes = |f: Maker| move |i: i64| if i % 11 == 3 { Value::Null } else { f(i) };
        let makers: Vec<(DataType, Maker)> = vec![
            (DataType::Int64, Box::new(number(0))),
            (DataType::Int64, Box::new(number(7))),
            (DataType::Int64, Box::new(sometimes(Box::new(number(13))))),
            (DataType::Int64, Box::new(number(30))),
            (DataType::Int64, Box::new(number(64))),
            (DataType::Float64, Box::new(|i| Value::Float64([f64::NAN, -0.0, 0.1][i as usize % 3]))),
            (DataType::Bool, Box::new(sometimes(Box::new(|i| Value::Bool(i % 3 == 0))))),
            (DataType::Utf8, Box::new(text)),
            (DataType::Utf8, Box::new(sometimes(Box::new(text)))),
        ];
        let spilled = Spilled::new(None, PARTS).unwrap();
        let mut types: Vec<_> = makers.iter().map(|(t, _)| Some(*t)).collect();
        types.extend([Some(DataType::Utf8), None]);
        let memory = Memory::new(crate::Limits::default());
        let mut want = vec![vec![]; PARTS];
        let mut scatter = Scatter::new(&spilled, true, &types, memory.nothing(), 40_000);
        for from in (0..12_000).step_by(300) {
            let mut cols: Vec<_> = makers.iter().map(|(t, f)| from_values(*t, (from..from + 300).map(f)).unwrap()).collect();
            cols.push(Vector { data: Data::Dict(codes[..].into(), dictionary), valid: None });
            let key = from_values(DataType::Int64, (from..from + 300).map(Value::Int64)).unwrap();
            let sel: Vec<u64> = ones(300).iter().map(|w| w & 0xfff7_7fff_0fff_ffff).collect();
            k::for_each_set(&sel, |i| {
                let part = scatter.router.int(Some(from + i as i64));
                want[part].push(format!("{:?}", cols.iter().map(|c| c.value(i)).collect::<Vec<_>>()));
            });
            let all: Vec<_> = cols.iter().map(Some).chain([None]).collect();
            scatter.add(std::slice::from_ref(&key), &all, 300, &sel).unwrap();
        }
        scatter.flush().unwrap();
        assert!(spilled.blocks(0).len() > 10);
        assert_eq!(spilled.rows(), want.iter().map(Vec::len).sum());
        for (part, want) in want.iter().enumerate() {
            let (cols, _held) = spilled.gather(part, want.len(), &types, &memory).unwrap();
            let got: Vec<_> = (0..want.len()).map(|i| format!("{:?}", cols[..10].iter().map(|c| c.value(i)).collect::<Vec<_>>())).collect();
            assert_eq!(&got, want);
        }
    }
}
