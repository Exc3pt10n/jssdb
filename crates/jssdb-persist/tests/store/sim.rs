//! A file system in memory that distinguishes what a program sees from what has
//! reached the disk, and fails on request.

use crate::data::Rng;
use jssdb_persist::{Check, Dir, DirFile, Error, ReadAt, Result, Store};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor, Read};
use std::sync::{Arc, Mutex, MutexGuard};

const SECTOR: usize = 512;
const PAGE: usize = 4096;

#[derive(Clone)]
enum Change {
    Write(usize, Vec<u8>),
    SetLen(usize),
}

#[derive(Clone, Default)]
struct Inode {
    seen: Vec<u8>,
    durable: Vec<u8>,
    unsynced: Vec<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    /// The step may take partial effect; it and all later ones fail.
    Crash,
    /// The step may take partial effect and fails; later ones work.
    Once,
    /// So do this step and so many after it.
    For(usize),
}

#[derive(Clone)]
pub struct State {
    inodes: Vec<Inode>,
    names: BTreeMap<String, usize>,
    durable_names: BTreeMap<String, usize>,
    /// Every value each name had since the directory was last synced.
    unsynced_names: Vec<(String, Option<usize>)>,
    pub steps: usize,
    fault: Option<(usize, Fault)>,
    crashed: bool,
    /// A file that cannot be read for now.
    pub denied: Option<String>,
    /// Files that are open cannot be read for now.
    pub unreadable: bool,
    pub rng: Rng,
    /// See `Dir::read_at_once`. The tables of the tests are small, so 0 is what large ones get.
    pub at_once: u64,
}

#[derive(Clone)]
pub struct Sim(Arc<Mutex<State>>);

fn change(bytes: &mut Vec<u8>, c: &Change) {
    match c {
        Change::Write(at, data) => {
            bytes.resize(bytes.len().max(at + data.len()), 0);
            bytes[*at..at + data.len()].copy_from_slice(data);
        }
        Change::SetLen(n) => bytes.resize(*n, 0),
    }
}

fn failure() -> io::Error {
    io::Error::other("injected")
}

impl State {
    /// Count a step. `Ok(true)` means: take partial effect, then fail.
    fn step(&mut self) -> io::Result<bool> {
        if self.crashed {
            return Err(failure());
        }
        self.steps += 1;
        let Some((at, fault)) = self.fault else { return Ok(false) };
        let more = if let Fault::For(n) = fault { n } else { 0 };
        if self.steps < at || self.steps > at + more {
            return Ok(false);
        }
        self.crashed = fault == Fault::Crash;
        Ok(true)
    }

    fn name(&mut self, name: &str, inode: Option<usize>) {
        match inode {
            Some(i) => self.names.insert(name.into(), i),
            None => self.names.remove(name),
        };
        self.unsynced_names.push((name.into(), inode));
    }
}

impl Sim {
    pub fn new(seed: u64) -> Sim {
        Sim(Arc::new(Mutex::new(State {
            inodes: vec![],
            names: BTreeMap::new(),
            durable_names: BTreeMap::new(),
            unsynced_names: vec![],
            steps: 0,
            fault: None,
            crashed: false,
            denied: None,
            unreadable: false,
            rng: Rng(seed),
            // Both ways are used about equally often.
            at_once: if seed % 2 == 0 { 0 } else { 1 << 20 },
        })))
    }
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
    /// An independent copy.
    pub fn fork(&self) -> Sim {
        Sim(Arc::new(Mutex::new(self.state().clone())))
    }
    pub fn open(&self) -> Result<Store> {
        Store::open_in(Box::new(self.clone()))
    }
    /// Open and read everything, so that damage is found in any case.
    pub fn open_all(&self) -> Result<Store> {
        let s = self.open()?;
        for (_, t) in s.database().tables() {
            t.columns().iter().try_for_each(|c| c.load().map_err(Error::from))?;
        }
        Ok(s)
    }
    pub fn open_salvage(&self) -> Result<Store> {
        Store::open_salvage_in(Box::new(self.clone()))
    }
    /// Check the files, and that this changes nothing.
    pub fn check(&self) -> Result<Check> {
        let before = self.state().steps;
        let check = Store::check_in(self);
        assert_eq!(self.state().steps, before, "a check wrote something");
        check
    }
    /// Fail at the `n`th step from now, counted from 1.
    pub fn fail_in(&self, n: usize, fault: Fault) {
        let mut s = self.state();
        s.fault = Some((s.steps + n, fault));
    }
    /// The process is gone, the operating system is not: unsynced data stays visible.
    pub fn restart_process(&self) {
        let mut s = self.state();
        (s.crashed, s.fault) = (false, None);
    }
    /// Of what was not synced, any sectors and any name changes may be lost.
    pub fn lose_power(&self) {
        let s = &mut *self.state();
        (s.crashed, s.fault) = (false, None);
        let odds = [0, 1, 2, 3, 4][s.rng.below(5)];
        let fill = [0, 0xaa][s.rng.below(2)];
        for f in &mut s.inodes {
            for c in std::mem::take(&mut f.unsynced) {
                match c {
                    Change::Write(at, data) => {
                        let mut from = 0;
                        while from < data.len() {
                            let to = data.len().min(((at + from) / SECTOR + 1) * SECTOR - at);
                            if s.rng.below(4) < odds {
                                f.durable.resize(f.durable.len().max(at + to), fill);
                                f.durable[at + from..at + to].copy_from_slice(&data[from..to]);
                            }
                            from = to;
                        }
                    }
                    Change::SetLen(n) if s.rng.below(4) < odds => f.durable.resize(n, fill),
                    Change::SetLen(_) => {}
                }
            }
            f.seen = f.durable.clone();
        }
        // Each name independently ends up with any value it had.
        let changes = std::mem::take(&mut s.unsynced_names);
        for name in changes.iter().map(|(n, _)| n).collect::<BTreeSet<_>>() {
            let values: Vec<_> = changes.iter().filter(|(n, _)| n == name).map(|(_, v)| *v).collect();
            match s.rng.below(values.len() + 1).checked_sub(1).map(|i| values[i]) {
                None => {}
                Some(Some(i)) => drop(s.durable_names.insert(name.clone(), i)),
                Some(None) => drop(s.durable_names.remove(name)),
            }
        }
        s.names = s.durable_names.clone();
    }

    pub fn files(&self) -> Vec<String> {
        self.state().names.keys().cloned().collect()
    }
    pub fn content(&self, name: &str) -> Vec<u8> {
        let s = self.state();
        s.inodes[s.names[name]].seen.clone()
    }
    /// Overwrite, create or remove a file behind the store's back.
    pub fn put(&self, name: &str, content: Option<Vec<u8>>) {
        let mut s = self.state();
        match content {
            Some(c) => {
                s.inodes.push(Inode { seen: c.clone(), durable: c, unsynced: vec![] });
                let i = s.inodes.len() - 1;
                s.names.insert(name.into(), i);
            }
            None => drop(s.names.remove(name)),
        }
        s.durable_names = s.names.clone();
        s.unsynced_names.clear();
    }
}

impl Dir for Sim {
    fn list(&self) -> io::Result<Vec<String>> {
        if self.state().crashed { Err(failure()) } else { Ok(self.files()) }
    }
    fn read(&self, name: &str) -> io::Result<(Box<dyn Read>, u64)> {
        let s = self.state();
        if s.denied.as_deref() == Some(name) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if s.crashed {
            return Err(failure());
        }
        let i = *s.names.get(name).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let bytes = s.inodes[i].seen.clone();
        let len = bytes.len() as u64;
        Ok((Box::new(Cursor::new(bytes)), len))
    }
    fn open_to_read(&self, name: &str) -> io::Result<(Box<dyn ReadAt>, u64)> {
        self.read(name)?;
        let i = self.state().names[name];
        let len = self.state().inodes[i].seen.len() as u64;
        Ok((Box::new(SimFile(self.clone(), i)), len))
    }
    fn read_at_once(&self) -> u64 {
        self.state().at_once
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        let mut s = self.state();
        let fails = s.step()?;
        if !fails || s.rng.below(2) == 0 {
            match s.names.get(name).copied() {
                Some(i) => {
                    s.inodes[i].seen.clear();
                    s.inodes[i].unsynced.push(Change::SetLen(0));
                }
                None => {
                    s.inodes.push(Inode::default());
                    let i = s.inodes.len() - 1;
                    s.name(name, Some(i));
                }
            }
        }
        if fails { Err(failure()) } else { Ok(Box::new(SimFile(self.clone(), s.names[name]))) }
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        let mut s = self.state();
        if s.step()? {
            return Err(failure());
        }
        Ok(Box::new(SimFile(self.clone(), s.names[name])))
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let mut s = self.state();
        let fails = s.step()?;
        if !fails || s.rng.below(2) == 0 {
            let i = s.names[from];
            s.name(from, None);
            s.name(to, Some(i));
        }
        if fails { Err(failure()) } else { Ok(()) }
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        let mut s = self.state();
        let fails = s.step()?;
        if !fails || s.rng.below(2) == 0 {
            s.name(name, None);
        }
        if fails { Err(failure()) } else { Ok(()) }
    }
    fn sync(&self) -> io::Result<()> {
        let mut s = self.state();
        if s.step()? {
            return Err(failure());
        }
        s.durable_names = s.names.clone();
        s.unsynced_names.clear();
        Ok(())
    }
}

struct SimFile(Sim, usize);

impl SimFile {
    fn change(&mut self, c: Change) -> io::Result<()> {
        let mut s = self.0.state();
        let fails = s.step()?;
        let c = match c {
            Change::Write(at, mut data) if fails => {
                data.truncate(s.rng.below(data.len() + 1));
                Change::Write(at, data)
            }
            Change::SetLen(_) if fails => return Err(failure()),
            c => c,
        };
        let f = &mut s.inodes[self.1];
        change(&mut f.seen, &c);
        // Systems write whole pages.
        let c = match c {
            Change::Write(at, data) if !data.is_empty() => {
                let (from, to) = (at / PAGE * PAGE, (at + data.len()).next_multiple_of(PAGE).min(f.seen.len()));
                Change::Write(from, f.seen[from..to].to_vec())
            }
            c => c,
        };
        f.unsynced.push(c);
        if fails { Err(failure()) } else { Ok(()) }
    }
}

/// Also after the file was removed.
impl ReadAt for SimFile {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let s = self.0.state();
        if s.unreadable {
            return Err(failure());
        }
        let rest = &s.inodes[self.1].seen[offset as usize..];
        // Any part of what was asked for is allowed.
        let n = rest.len().min(out.len()).min(1000);
        out[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
}

impl DirFile for SimFile {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.change(Change::Write(offset as usize, bytes.to_vec()))
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.change(Change::SetLen(len as usize))
    }
    /// A failed sync writes nothing or spoils the pages, and forgets that anything was unwritten, so
    /// the data stays visible until power is lost, even if a later sync succeeds.
    /// Some real systems do this.
    fn sync(&mut self) -> io::Result<()> {
        let mut s = self.0.state();
        let fails = s.step()?;
        let spoils = fails && !s.crashed && s.rng.below(2) == 0;
        let f = &mut s.inodes[self.1];
        let unsynced = std::mem::take(&mut f.unsynced);
        if fails {
            for c in unsynced.iter().filter(|_| spoils) {
                if let Change::Write(at, data) = c {
                    let n = f.durable.len();
                    f.durable[(*at).min(n)..(at + data.len()).min(n)].fill(0x55);
                }
            }
            return Err(failure());
        }
        unsynced.iter().for_each(|c| change(&mut f.durable, c));
        Ok(())
    }
}
