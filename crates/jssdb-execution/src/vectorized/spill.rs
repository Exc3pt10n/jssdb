//! Groupings and joins that need more memory than they may use.
//!
//! Only a query that has failed for that reason once is run again in this way. Rows are then divided by the hash
//! of their key into partitions, which go to a temporary file. Rows with equal keys are in the same one,
//! so partitions are finished one by one, each as if it was all there is. That happens when the operators above
//! ask for rows, so the results need not fit into memory together either.

use super::group::{Router, SHARED, each_key, hash_cells};
use super::*;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::Condvar;
use std::sync::atomic::AtomicU64;

/// Partitions are written in turn, so with many each piece is small.
const MAX_PARTITIONS: usize = 1024;
const MIN_PARTITIONS: usize = 16;
const SMALLEST_BLOCK: usize = 4 << 10;

fn failed(e: io::Error) -> Error {
    Error::Storage(format!("cannot use a temporary file: {e}"))
}

/// Gone as soon as it is closed, whatever ends the process.
struct Temporary {
    file: File,
    end: AtomicU64,
}

impl Temporary {
    fn new(dir: Option<&Path>) -> Result<Self> {
        // Somebody may only be allowed to read the database.
        let own = dir.map(Temporary::create);
        let file = match own {
            Some(Ok(f)) => f,
            _ => Temporary::create(&std::env::temp_dir()).map_err(failed)?,
        };
        Ok(Temporary { file, end: AtomicU64::new(0) })
    }

    fn create(dir: &Path) -> io::Result<File> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = dir.join(format!("spill-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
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
    fn write(&self, mut bytes: &[u8]) -> Result<u64> {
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

    fn read(&self, mut at: u64, len: usize) -> Result<Vec<u8>> {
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

/// How the values of a column were written.
#[derive(Clone, Copy)]
enum Kind<'a> {
    Unused,
    I64,
    F64,
    Str,
    Codes(&'a Dictionary),
}

/// Some rows in the file.
struct Block<'a> {
    at: u64,
    bytes: usize,
    rows: usize,
    /// With whether there is a flag for each value that says that it is no NULL.
    cols: Vec<(Kind<'a>, bool)>,
}

/// Rows in a temporary file, by partition.
pub(super) struct Spilled<'a> {
    file: Temporary,
    parts: Vec<Mutex<Vec<Block<'a>>>>,
}

impl<'a> Spilled<'a> {
    fn new(dir: Option<&Path>, parts: usize) -> Result<Self> {
        Ok(Spilled { file: Temporary::new(dir)?, parts: (0..parts).map(|_| Mutex::default()).collect() })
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

    fn write(&self, part: usize, cols: &[Gathered<'a>], rows: usize) -> Result<()> {
        let mut out = Vec::with_capacity(cols.iter().map(Gathered::bytes).sum());
        let mut kinds = vec![];
        for g in cols {
            let flags = !g.valid.is_empty();
            if flags {
                out.extend((0..rows).map(|i| u8::from(g.valid.get(i) != Some(&false))));
            }
            kinds.push((match &g.data {
                Data::I64(d) => {
                    d.iter().for_each(|x| out.extend(x.to_ne_bytes()));
                    Kind::I64
                }
                Data::F64(d) => {
                    d.iter().for_each(|x| out.extend(x.to_bits().to_ne_bytes()));
                    Kind::F64
                }
                Data::Str(s) => {
                    s.iter().for_each(|s| out.extend((s.len() as u64).to_ne_bytes()));
                    s.iter().for_each(|s| out.extend(s.as_bytes()));
                    Kind::Str
                }
                Data::Dict(c, d) => {
                    c.iter().for_each(|x| out.extend(x.to_ne_bytes()));
                    Kind::Codes(d)
                }
                _ => Kind::Unused,
            }, flags));
        }
        let at = self.file.write(&out)?;
        self.blocks(part).push(Block { at, bytes: out.len(), rows, cols: kinds });
        Ok(())
    }

    /// Pass on the rows of a partition, a block at a time.
    fn read(&self, part: usize, mut f: impl FnMut(Vec<Gathered<'a>>, usize) -> Result<()>) -> Result<()> {
        // It is read once, or again after an error.
        let blocks = self.blocks(part);
        for b in &*blocks {
            let bytes = self.file.read(b.at, b.bytes)?;
            let mut rest = &bytes[..];
            let mut take = |n: usize| {
                let (head, tail) = rest.split_at(n);
                rest = tail;
                head
            };
            let mut cols = vec![];
            for (kind, flags) in &b.cols {
                let valid = if *flags { take(b.rows).iter().map(|v| *v != 0).collect() } else { vec![] };
                let mut words = || take(8 * b.rows).as_chunks::<8>().0.iter().map(|w| u64::from_ne_bytes(*w));
                let mut text = 0;
                let data = match kind {
                    Kind::Unused => Data::Unused,
                    Kind::I64 => Data::I64(words().map(|w| w as i64).collect()),
                    Kind::F64 => Data::F64(words().map(f64::from_bits).collect()),
                    Kind::Codes(d) => {
                        let codes = take(4 * b.rows).as_chunks::<4>().0;
                        Data::Dict(codes.iter().map(|c| u32::from_ne_bytes(*c)).collect(), d)
                    }
                    Kind::Str => {
                        let lens: Vec<usize> = words().map(|w| w as usize).collect();
                        let one = |n: usize| match std::str::from_utf8(take(n)) {
                            Ok(s) => Ok(Cow::Owned(s.to_string())),
                            Err(_) => Err(failed(io::ErrorKind::InvalidData.into())),
                        };
                        text = lens.iter().sum();
                        Data::Str(lens.into_iter().map(one).collect::<Result<_>>()?)
                    }
                };
                cols.push(Gathered { data, len: b.rows, valid, text });
            }
            f(cols, b.rows)?;
        }
        Ok(())
    }
}

/// Divides rows into partitions. Up to its share of the memory it keeps them.
struct Scatter<'a, 's> {
    to: &'s Spilled<'a>,
    /// Keys are one integer column, which `Groups::route` treats in its own way.
    integers: bool,
    router: Router,
    types: &'s [Option<DataType>],
    parts: Vec<Vec<Gathered<'a>>>,
    lists: Vec<Vec<u32>>,
    hashes: Vec<u64>,
    held: Held<'a>,
    share: usize,
    /// Whether anything is in the file.
    written: bool,
}

impl<'a, 's> Scatter<'a, 's> {
    fn new(to: &'s Spilled<'a>, integers: bool, types: &'s [Option<DataType>], held: Held<'a>, share: usize) -> Self {
        let partitions = to.parts.len();
        let mut s = Scatter {
            to, integers, router: Router::Hash { partitions }, types, parts: vec![],
            lists: vec![vec![]; partitions], hashes: vec![], held, share, written: false,
        };
        s.reset();
        s
    }

    fn reset(&mut self) {
        let row = |_| self.types.iter().map(|t| Gathered::new(*t)).collect();
        self.parts = (0..self.lists.len()).map(row).collect();
    }

    fn add(&mut self, keys: &[Vector<'a>], cols: &[Option<&Vector<'a>>], len: usize, sel: &[u64]) -> Result<()> {
        let (router, lists) = (self.router, &mut self.lists);
        if self.integers {
            each_key(&keys[0], sel, |i, key| lists[router.int(key)].push(i as u32));
        } else {
            hash_cells(keys, len, sel, &SHARED, &mut self.hashes);
            let hashes = &self.hashes;
            k::for_each_set(sel, |i| lists[router.hashed(hashes[i])].push(i as u32));
        }
        for (rows, part) in lists.iter_mut().zip(&mut self.parts).filter(|(rows, _)| !rows.is_empty()) {
            for (g, v) in part.iter_mut().zip(cols) {
                match v {
                    Some(v) => g.append(v, rows),
                    None => g.len += rows.len(),
                }
            }
            rows.clear();
        }
        let bytes = self.parts.iter().flatten().map(Gathered::bytes).sum();
        if bytes > self.share || self.held.set(bytes).is_err() { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<()> {
        for (i, part) in self.parts.iter().enumerate().filter(|(_, p)| p[0].len > 0) {
            self.to.write(i, part, part[0].len)?;
            self.written = true;
        }
        self.reset();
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

use super::group::{Groups, Shape};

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

/// The groups that the workers found first, and all rows after that.
struct Regroup<'a> {
    shape: Shape<'a>,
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
        self.rows.rows() + self.first.iter().map(|f| f.0.len()).sum::<usize>()
    }
    fn run(&self, part: usize, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
        let (rows, bytes) = self.rows.size(part);
        let known: usize = self.first.iter().map(|f| f.2[part].len()).sum();
        if rows + known == 0 {
            return Ok(());
        }
        let _turn = self.turns.wait((rows + known) * self.shape.width() * 2 + bytes);
        let mut g = self.shape.groups(None);
        for (groups, keys, routes) in &self.first {
            g.merge(groups, keys, &routes[part])?;
        }
        self.rows.read(part, |cols, _| {
            let _held = self.shape.memory.hold(cols.iter().map(Gathered::bytes).sum())?;
            g.absorb(cols, &self.shape.key_types, &self.shape.arg_types, o.batch)
        })?;
        let chunk = g.finish(&self.shape.types)?;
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
        let (mut cols, mut held): (Vec<_>, _) = (self.types.iter().map(|t| Gathered::new(*t)).collect(), memory.nothing());
        self.right.read(part, |block, n| {
            let all: Vec<u32> = (0..n as u32).collect();
            for ((to, from), t) in cols.iter_mut().zip(block).zip(&self.types) {
                to.reserve(n, &mut held)?;
                to.append(&from.finish(*t), &all);
            }
            held.set(cols.iter().map(Gathered::bytes).sum())
        })?;
        let cols = cols.into_iter().zip(&self.types).map(|(g, t)| g.finish(*t)).collect();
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

impl<'a> Exec<'a> {
    /// What one worker may keep for a purpose, if there is another one at the same time.
    fn share(&self) -> usize {
        self.opts.spill.unwrap_or(self.memory.limit() / (4 * self.opts.threads))
    }

    fn turns(&self) -> Turns {
        Turns { budget: self.memory.limit() / 2, used: Mutex::new(0), freed: Condvar::new() }
    }

    /// Enough that each worker can have one in memory, if `bytes` are divided.
    fn partitions(&self, bytes: usize) -> usize {
        // A worker writes all partitions at once, and tiny pieces would cost more than they hold.
        let most = (self.share() / SMALLEST_BLOCK).clamp(MIN_PARTITIONS, MAX_PARTITIONS);
        (bytes / self.share().max(1)).clamp(MIN_PARTITIONS, most)
    }

    /// The groups of an aggregate with keys, partition by partition.
    pub(super) fn regroup(&self, shape: Shape<'a>, input: &[Pipeline<'a>]) -> Result<Vec<Pipeline<'a>>> {
        let parts = self.partitions(self.input_rows(input).saturating_mul(3 * shape.width()));
        let rows = Spilled::new(self.db.scratch(), parts)?;
        let types: Vec<_> = shape.key_types.iter().chain(&shape.arg_types).copied().collect();
        let share = self.share();
        let new = || {
            // Arrays grow to twice their size, while the old ones are still there.
            let rows = Scatter::new(&rows, shape.integers(), &types, self.memory.nothing(), share);
            Grouping { groups: shape.groups(None), room: share / 3, rows, spilling: false }
        };
        let mut first = vec![];
        for mut w in self.fold(input, new)? {
            w.rows.flush()?;
            first.push(w.groups);
        }
        let _routes = self.memory.hold(4 * first.iter().map(Groups::len).sum::<usize>())?;
        let one = |mut g: Groups<'a>| {
            let keys = g.take_cells(&shape.key_types);
            g.settle();
            let routes = g.route(&keys, Router::Hash { partitions: parts })?;
            Ok((g, keys, routes))
        };
        let first = first.into_iter().map(one).collect::<Result<_>>()?;
        let source = Regroup { shape, first, rows, turns: self.turns(), _routes };
        Ok(vec![Pipeline { source: Source::Parts(Arc::new(source)), ops: vec![], stage: 0 }])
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
                kept.extend(done.into_iter().map(|s| (s.rows.parts, s.rows.held)));
            } else {
                done.iter_mut().try_for_each(|s| s.rows.flush())?;
                drop(done);
            }
            Ok::<_, Error>((to, kept))
        };
        let (right, kept) = divide(&right, &right_keys, &types, true)?;
        if !kept.is_empty() {
            let (mut cols, mut held): (Vec<_>, _) = (types.iter().map(|t| Gathered::new(*t)).collect(), self.memory.nothing());
            let mut count = 0;
            for (parts, _held) in kept {
                for part in parts {
                    let n = part[0].len;
                    let all: Vec<u32> = (0..n as u32).collect();
                    for ((to, from), t) in cols.iter_mut().zip(part).zip(&types) {
                        to.reserve(n, &mut held)?;
                        to.append(&from.finish(*t), &all);
                    }
                    held.set(cols.iter().map(Gathered::bytes).sum())?;
                    count += n;
                }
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
        Ok(vec![Pipeline { source: Source::Parts(Arc::new(source)), ops: vec![], stage: 0 }])
    }
}

