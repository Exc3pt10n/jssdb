//! Copies of a whole project: model, deliveries, users and the database at one moment. A copy
//! is a project itself, so getting it back is copying once more.

use crate::disk::Reason;
use crate::runs::now;
use crate::users::patiently;
use jiff::{Timestamp, tz::TimeZone};
use jssdb_persist::Store;
use jssdb_storage::{Database, Object};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

/// Backups that the running platform keeps of a project.
const KEPT: usize = 14;
pub const DATABASE: &str = "datenbank";
/// The end of the name while a copy is not complete.
const UNFINISHED: &str = ".unfertig";
/// In every backup, so that nothing else is ever deleted as an old one.
pub const MARK: &str = "sicherung.txt";

pub fn failed(path: &Path, e: &dyn Reason) -> String {
    format!("{}: {}", path.display(), e.reason())
}

/// Why the database could not be copied.
pub fn failed_store(e: jssdb_persist::Error) -> String {
    match e {
        jssdb_persist::Error::Corrupt(what) => format!("die Datenbank ist beschädigt: {what}"),
        e => e.reason(),
    }
}

/// A backup must not be a part of what it saves.
pub fn outside(project: &Path, into: &Path) -> Result<(), String> {
    let inner = into.canonicalize().map_err(|e| failed(into, &e))?;
    if inner.starts_with(project.canonicalize().map_err(|e| failed(project, &e))?) {
        return Err(failed(into, &"liegt im Projekt selbst. Nimm einen Ordner außerhalb, am besten auf einem anderen Datenträger"));
    }
    Ok(())
}

/// What is in no backup: the database, which is copied otherwise, what belongs to Git, the lock, which Windows lets nobody
/// read while somebody has it, and
/// the passwords of sources and of the directory and the key for releases, which would lie in the backup for everybody to read.
pub fn left_out(project: &Path) -> Vec<PathBuf> {
    let access = Path::new("zugang");
    // Two copies must not answer to the same name at a broker, so what it sent stays here too.
    // Each also as it is before it takes the place of the old one.
    let secrets = [crate::connect::FILE, crate::company::SECRET, crate::transport::KEY, crate::notify::FILE, crate::notify::TOLD, crate::mqtt::FOLDER, crate::log::FILE, crate::tries::KEY, crate::forward::FILE, crate::forward::STATE, crate::person::PLAN].map(|f| [access.join(f), access.join(f).with_extension("neu")]);
    let lock = access.join(crate::users::LOCK);
    [DATABASE, ".git", MARK, crate::upload::FOLDER].iter().map(Path::new).chain([lock.as_path()]).chain(secrets.iter().flatten().map(PathBuf::as_path)).map(|p| project.join(p)).collect()
}

/// Copy the project with the tables of `db` to the new folder `to`.
pub fn copy(project: &Path, db: &Database, mark: Option<&str>, to: &Path) -> Result<(), String> {
    let outer = project.canonicalize().map_err(|e| failed(project, &e))?;
    fresh(to, |new| {
        outside(&outer, new)?;
        write_copy(&outer, db, mark, new)
    })
}

/// Let `write` fill the new folder `to`. It has this name only once everything is there.
pub fn fresh(to: &Path, write: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    if to.exists() {
        return Err(failed(to, &"gibt es schon"));
    }
    let name = to.file_name().ok_or_else(|| failed(to, &"ist kein Name für einen Ordner"))?;
    let parent = match to.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(|e| failed(parent, &e))?;
    let new = parent.canonicalize().map_err(|e| failed(parent, &e))?.join(format!("{}{UNFINISHED}", name.to_string_lossy()));
    // Left over from a copy that was cut off.
    if new.exists() {
        fs::remove_dir_all(&new).map_err(|e| failed(&new, &e))?;
    }
    let done = create_private_dir(&new).map_err(|e| failed(&new, &e)).and_then(|()| write(&new)).and_then(|()| patiently(|| fs::rename(&new, to)).map_err(|e| failed(to, &e)));
    if done.is_err() {
        // Tried again every hour, incomplete copies would fill the disk.
        let _ = fs::remove_dir_all(&new);
    }
    done
}

fn write_copy(outer: &Path, db: &Database, mark: Option<&str>, new: &Path) -> Result<(), String> {
    // First, so that it is known whose copy was cut off.
    if let Some(text) = mark {
        fs::write(new.join(MARK), text).map_err(|e| failed(new, &e))?;
    }
    if !copy_files(outer, new, &left_out(outer))? {
        return Err(failed(outer, &"ist nicht mehr da"));
    }
    let dir = new.join(DATABASE);
    let store = |e: jssdb_persist::Error| failed(&dir, &e);
    let mut copy = Store::open(&dir).map_err(store)?;
    let tables = db.tables().map(|(n, t)| (n.to_string(), Some(t.clone().into())));
    let views = db.views().map(|(n, v)| (n.to_string(), Some(Object::View(v.clone()))));
    copy.commit_with(&[], tables.chain(views).collect()).map_err(|e| match e {
        // Found while reading what is to be copied.
        e @ jssdb_persist::Error::Corrupt(_) => failed(outer, &&*failed_store(e)),
        e => store(e),
    })?;
    drop(copy);
    let check = Store::check(&dir).map_err(store)?;
    let rows = |name: &str| db.table(name).map(|t| t.rows() as u64);
    let same = check.tables.len() == db.tables().count() && check.tables.iter().all(|t| Some(t.rows + t.logged_rows) == rows(&t.table));
    if !check.is_intact() || !same {
        return Err(failed(new, &"die Kopie lässt sich nicht fehlerfrei lesen"));
    }
    Ok(())
}

/// Everything but some paths. Files come and go while the project is in use, and one that is renamed meanwhile
/// can be missing in the list under both names. So look again until there is nothing new.
/// Returns whether the folder was still there.
fn copy_files(from: &Path, to: &Path, left_out: &[PathBuf]) -> Result<bool, String> {
    let mut copied = HashSet::new();
    for _ in 0..100 {
        let mut again = false;
        let entries = match patiently(|| fs::read_dir(from)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            all => all.map_err(|e| failed(from, &e))?,
        };
        for entry in entries {
            let entry = entry.map_err(|e| failed(from, &e))?;
            let (path, target) = (entry.path(), to.join(entry.file_name()));
            if left_out.contains(&path) || copied.contains(&path) {
                continue;
            }
            match copy_entry(&entry, &target, left_out) {
                Ok(true) => {
                    copied.insert(path);
                }
                Err(e) if !is_gone(&path) => return Err(e),
                _ => {
                    // What was copied of it.
                    if target.is_dir() {
                        fs::remove_dir_all(&target).map_err(|e| failed(&target, &e))?;
                    } else if target.exists() {
                        fs::remove_file(&target).map_err(|e| failed(&target, &e))?;
                    }
                }
            }
            again = true;
        }
        if !again {
            return Ok(true);
        }
    }
    Err(failed(from, &"ändert sich ständig, deshalb ist keine Sicherung möglich"))
}

fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Returns whether it was still there.
fn copy_entry(entry: &fs::DirEntry, target: &Path, left_out: &[PathBuf]) -> Result<bool, String> {
    let path = entry.path();
    // A link to nothing is an error.
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound && !path.is_symlink();
    // Follows links, whose content would be missing otherwise.
    let kind = match patiently(|| fs::metadata(&path)) {
        Err(e) if gone(&e) => return Ok(false),
        kind => kind.map_err(|e| failed(&path, &e))?,
    };
    if kind.is_dir() {
        if entry.file_type().is_ok_and(|t| t.is_symlink()) {
            return Err(failed(&path, &"Verknüpfungen auf Ordner werden nicht gesichert. Lege den Ordner selbst in das Projekt"));
        }
        create_private_dir(target).map_err(|e| failed(target, &e))?;
        return copy_files(&path, target, left_out);
    }
    match patiently(|| copy_file(&path, target)) {
        Err(e) if gone(&e) => return Ok(false),
        Err(e) => {
            use io::ErrorKind::{FileTooLarge, QuotaExceeded, StorageFull};
            // Who reads that must look for room on the right disk.
            return Err(failed(if matches!(e.kind(), StorageFull | QuotaExceeded | FileTooLarge) { target } else { &path }, &e));
        }
        Ok(_) => {}
    }
    // Reading is not enough for this on Windows.
    let written = File::options().append(true).open(target);
    match written.and_then(|f| f.sync_all()) {
        Err(e) if e.kind() != io::ErrorKind::PermissionDenied => Err(failed(target, &e)),
        _ => Ok(true),
    }
}

#[cfg(unix)]
fn copy_file(from: &Path, to: &Path) -> io::Result<u64> {
    fs::copy(from, to)
}
/// Windows lets nobody write to a file while it copies it, and the log must go on while a backup is made.
#[cfg(not(unix))]
fn copy_file(from: &Path, to: &Path) -> io::Result<u64> {
    io::copy(&mut File::open(from)?, &mut File::create(to)?)
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}
#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// The line of `MARK` that says whose backup it is. The name of a folder is not enough: there may
/// be a `test/sales` and a `live/sales`.
pub fn origin(project: &Path) -> Result<String, String> {
    let path = project.canonicalize().map_err(|e| failed(project, &e))?;
    Ok(format!("Projekt: {}", path.display()))
}

/// The project's name, as the beginning of the names of its backups.
pub fn name(project: &Path) -> Result<String, String> {
    let path = project.canonicalize().map_err(|e| failed(project, &e))?;
    Ok(path.file_name().map_or("projekt".into(), |n| n.to_string_lossy().into_owned()))
}

/// Make a backup in the folder `into` and say how it is called.
pub fn back_up(project: &Path, db: &Database, into: &Path) -> Result<PathBuf, String> {
    let name = name(project)?;
    // Left over from backups during which the platform was stopped.
    for cut_off in folders(project, into, UNFINISHED)? {
        fs::remove_dir_all(&cut_off).map_err(|e| failed(&cut_off, &e))?;
    }
    let (time, to) = loop {
        let time = Timestamp::from_microsecond(now()).map_err(|e| e.to_string())?.to_zoned_datetime(TimeZone::UTC);
        let to = into.join(format!("{name}-{}", time.strftime("%Y-%m-%d-%H%M%S")));
        if !to.exists() {
            break (time, to);
        }
        // Another one was made in this second, for example the daily one just before a shipment.
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let mark = format!("Sicherung von {name}\n{}\n{} UTC\nZurückholen: jssdb app wiederherstellen DIESER_ORDNER NEUER_ORDNER\n", origin(project)?, time.strftime("%Y-%m-%d %H:%M:%S"));
    copy(project, db, Some(&mark), &to)?;
    Ok(to)
}

/// Whether this is a time as in the name of a backup.
pub fn is_time(s: &str) -> bool {
    s.len() == 17 && s.bytes().enumerate().all(|(i, b)| if [4, 7, 10].contains(&i) { b == b'-' } else { b.is_ascii_digit() })
}

/// Finished backups of the project, the oldest first.
pub fn backups(project: &Path, into: &Path) -> Result<Vec<PathBuf>, String> {
    folders(project, into, "")
}

/// Folders with the names of backups of the project and `end`.
fn folders(project: &Path, into: &Path, end: &str) -> Result<Vec<PathBuf>, String> {
    let (name, origin) = (name(project)?, origin(project)?);
    let entries = match fs::read_dir(into) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(|e| failed(into, &e))?,
    };
    let mut found: Vec<PathBuf> = entries.filter_map(|e| Some(e.ok()?.path())).filter(|p| {
        let own = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(&name)?.strip_prefix('-')?.strip_suffix(end));
        own.is_some_and(is_time) && fs::read_to_string(p.join(MARK)).is_ok_and(|t| t.lines().any(|l| l == origin))
    }).collect();
    found.sort();
    Ok(found)
}

/// Delete all but the latest backups.
pub fn forget_old(project: &Path, into: &Path) -> Result<(), String> {
    let all = backups(project, into)?;
    let mut over = all.len().saturating_sub(KEPT);
    if let Some(time) = crate::person::over(project) {
        // Somebody was deleted so long ago that no backup may have them any more, however few there are. One stays in any case.
        over = over.max(all.iter().take(all.len().saturating_sub(1)).filter(|b| made(b).is_some_and(|m| m <= time)).count());
    }
    for old in &all[..over] {
        fs::remove_dir_all(old).map_err(|e| failed(old, &e))?;
    }
    for left in &all[over..] {
        let access = left.join("zugang");
        if access.is_dir() {
            crate::person::copy_list(project, &access)?;
        }
    }
    Ok(())
}

/// When a backup was made, in microseconds since 1970, from its name.
pub fn made(backup: &Path) -> Option<i64> {
    let name = backup.file_name()?.to_str()?;
    let time = jiff::civil::DateTime::strptime("%Y-%m-%d-%H%M%S", name.get(name.len().checked_sub(17)?..)?).ok()?;
    Some(time.to_zoned_datetime(TimeZone::UTC).ok()?.timestamp().as_microsecond())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn others_can_write_while_a_file_is_copied() {
        let dir = std::env::temp_dir().join(format!("jssdb-copied-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a"), dir.join("b"));
        fs::write(&from, vec![7; 64 << 20]).unwrap();
        std::thread::scope(|s| {
            let copy = s.spawn(|| copy_file(&from, &to).unwrap());
            while !copy.is_finished() {
                File::options().append(true).open(&from).unwrap();
            }
            assert_eq!(copy.join().unwrap(), 64 << 20);
        });
        assert!(fs::read(&from).unwrap() == fs::read(&to).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn users_can_change_while_a_backup_is_made() {
        let dir = std::env::temp_dir().join(format!("jssdb-locked-{}", std::process::id()));
        let (from, to) = (dir.join("a"), dir.join("b"));
        for d in [&from, &to] {
            fs::create_dir_all(d).unwrap();
        }
        crate::users::guarded(&from.join("zugang"), || copy_files(&from, &to, &left_out(&from))).unwrap();
        assert!(to.join("zugang/.gitignore").exists() && !to.join("zugang/sperre").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_that_come_and_go_are_no_error() {
        let dir = std::env::temp_dir().join(format!("jssdb-come-and-go-{}", std::process::id()));
        let (from, to) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(from.join("zugang")).unwrap();
        fs::write(from.join("zugang/nutzer"), "0").unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let (new, file, plan) = (from.join("zugang/nutzer.neu"), from.join("zugang/nutzer"), from.join("plan"));
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    patiently(|| fs::write(&new, "1")).unwrap();
                    patiently(|| fs::rename(&new, &file)).unwrap();
                    patiently(|| fs::create_dir_all(&plan)).unwrap();
                    patiently(|| fs::write(plan.join("0"), "")).unwrap();
                    patiently(|| fs::remove_dir_all(&plan)).unwrap();
                    // As long as a change of users takes at least.
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
            let all: Result<Vec<_>, _> = (0..300).map(|i| {
                let to = to.join(i.to_string());
                fs::create_dir_all(&to).unwrap();
                copy_files(&from, &to, &[]).map(|there| there && to.join("zugang/nutzer").exists())
            }).collect();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(all.unwrap().iter().all(|there| *there));
        });
        fs::remove_dir_all(&dir).unwrap();
    }
}
