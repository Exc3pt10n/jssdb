//! What the platform watches about itself: backups, the files of the database, room on the disks and
//! its certificate. Each part reports to one board here, and messages, `/health` and `/metrics` read it.

use crate::notify::Trouble;
use crate::runs::{now, show_time};
use crate::tls::Validity;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const MINUTE: i64 = 60_000_000;
const DAY: i64 = 24 * 60 * MINUTE;
/// For what only ends when the program does.
pub const ANY_TIME: i64 = i64::MAX;
/// The platform counts as hanging if nobody could work with its tables for so long.
const HANGS: i64 = 2 * MINUTE;
/// The same while a run is stored. Writing large tables anew keeps them from everybody else, and must not be cut off.
const STORES: i64 = 120 * MINUTE;
/// A disk that is asked every few seconds and gives no answer for so long.
const SILENT: i64 = 5 * MINUTE;
/// How long both files of a renewed certificate may take to arrive.
const ARRIVING: i64 = 10 * MINUTE;
/// On large disks a tenth would be more than anybody needs.
const ENOUGH_ROOM: u64 = 20 << 30;

/// Something that is fine or not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Check {
    /// In what people were told, and in the metrics.
    pub key: &'static str,
    /// What a message about it is called.
    pub title: &'static str,
    /// What to say if nothing was heard of it for too long.
    pub late: &'static str,
}

pub const BACKUP: Check = Check { key: "sicherung", title: "Sicherung fehlt", late: "Es gibt keine neue tägliche Sicherung" };
pub const POINTS: Check = Check { key: "sicherung_laufend", title: "Laufende Sicherung fehlt", late: "Seit über einer halben Stunde ist nicht gesichert, was sich geändert hat" };
pub const SECOND_BACKUP: Check = Check { key: "sicherung_zweite", title: "Zweite Sicherung fehlt", late: "Seit über einer halben Stunde kommt auf dem zweiten Ziel keine Sicherung an" };
pub const DISK_SECOND: Check = Check { key: "platte_zweite_sicherung", title: "Platte fast voll", late: "Wie viel Platz das zweite Ziel für Sicherungen noch hat, ist nicht festzustellen" };
pub const DATABASE: Check = Check { key: "datenbank", title: "Datenbank beschädigt", late: "Die Dateien der Datenbank werden nicht mehr geprüft" };
pub const WRITING: Check = Check { key: "speichern", title: "Speichern geht nicht", late: "Ob sich speichern lässt, ist nicht festzustellen" };
pub const CERTIFICATE: Check = Check { key: "zertifikat", title: "Zertifikat läuft ab", late: "Das Zertifikat lässt sich nicht mehr prüfen" };
pub const CERTIFICATE_URGENT: Check = Check { key: "zertifikat_dringend", title: "Zertifikat läuft ab", late: "Das Zertifikat lässt sich nicht mehr prüfen" };
pub const CERTIFICATE_NEW: Check = Check { key: "zertifikat_neu", title: "Neues Zertifikat geht nicht", late: "Das Zertifikat lässt sich nicht mehr prüfen" };
pub const DISK: Check = Check { key: "platte", title: "Platte fast voll", late: "Wie viel Platz das Projekt noch hat, ist nicht festzustellen" };
pub const DISK_BACKUPS: Check = Check { key: "platte_sicherungen", title: "Platte fast voll", late: "Der Ordner für Sicherungen antwortet nicht" };
pub const DISK_TEMPORARY: Check = Check { key: "platte_zwischenstaende", title: "Platte fast voll", late: "Der Ordner für Zwischenstände antwortet nicht" };

pub const PROTOCOL: Check = Check { key: "protokoll", title: "Protokoll kommt nicht an", late: "Seit über einer Viertelstunde nimmt das andere System keine Zeilen des Protokolls an" };
pub const DELETION: Check = Check { key: "loeschung", title: "Löschen nicht zu Ende", late: "Ob das Löschen einer Person zu Ende ist, ist nicht festzustellen" };

/// Everything that some part may report. Another check has to be added here.
pub const ALL: [Check; 14] = [BACKUP, POINTS, SECOND_BACKUP, DISK_SECOND, DATABASE, WRITING, CERTIFICATE, CERTIFICATE_URGENT, CERTIFICATE_NEW, DISK, DISK_BACKUPS, DISK_TEMPORARY, PROTOCOL, DELETION];

/// Whether trouble with this key is reported to the board, and not worked out from the data.
pub fn is_own(key: &str) -> bool {
    ALL.iter().any(|c| c.key == key)
}

/// What is at stake on the disk of the project.
pub const FULL: &str = "Ist sie voll, lässt sich nichts mehr speichern.";
/// The same for backups.
pub const FULL_BACKUPS: &str = "Ist sie voll, scheitern neue Sicherungen. Arbeiten und speichern geht weiter.";
/// The same for what large queries put aside.
pub const FULL_TEMPORARY: &str = "Ist sie voll, können große Berichte und Läufe scheitern.";

/// A folder whose disk should have room.
pub struct Folder {
    pub check: Check,
    /// Goes on after "Auf der Platte mit".
    pub with: &'static str,
    pub path: PathBuf,
    /// What happens if there is no room at all.
    pub full: &'static str,
    /// Bytes that should be free, instead of what is usual.
    pub least: Option<u64>,
}

struct State {
    check: Check,
    wrong: Option<String>,
    last: Option<i64>,
    /// When it was announced.
    since: i64,
    within: i64,
    /// Nobody knows yet how it is.
    heard: bool,
}

/// How the platform is, as a whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Health {
    Fine,
    /// It works, but somebody should look at it.
    Warning,
    Broken,
}

impl Health {
    pub fn name(self) -> &'static str {
        match self {
            Health::Fine => "ok",
            Health::Warning => "warnung",
            Health::Broken => "fehler",
        }
    }
}

/// Room on a disk, in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub free: u64,
    pub total: u64,
}

/// The board.
pub struct Watch {
    states: Mutex<Vec<State>>,
    /// When somebody could last work with the tables.
    beat: AtomicI64,
    /// How many runs are being stored now.
    storing: AtomicI64,
    /// What is wrong with the data, which follows from the log and is worked out elsewhere.
    data: Mutex<Vec<Trouble>>,
    rooms: Mutex<BTreeMap<&'static str, Room>>,
    /// Requests by the first digit of the answer's status.
    answered: [AtomicU64; 6],
    /// How many took no longer than each of `STEPS`, and how long all took in microseconds.
    quick: [AtomicU64; STEPS.len()],
    took: AtomicU64,
}

/// In seconds.
pub const STEPS: [f64; 7] = [0.05, 0.1, 0.5, 1.0, 5.0, 20.0, 60.0];

/// A lock that a crash of somebody else does not spoil.
fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watch {
    pub fn new() -> Watch {
        Watch {
            states: Mutex::default(),
            beat: AtomicI64::new(now()),
            storing: AtomicI64::new(0),
            data: Mutex::default(),
            rooms: Mutex::default(),
            answered: Default::default(),
            quick: Default::default(),
            took: AtomicU64::new(0),
        }
    }

    /// From now on `check` is reported. If nobody says that it is fine for `within` microseconds, that is a
    /// trouble, too: what hangs never fails. What is not expected counts as not in use.
    pub fn expect(&self, check: Check, within: i64) {
        let mut all = held(&self.states);
        all.retain(|s| s.check != check);
        all.push(State { check, wrong: None, last: None, since: now(), within, heard: false });
    }

    /// `check` is not in use any more.
    pub fn forget(&self, check: Check) {
        held(&self.states).retain(|s| s.check != check);
    }

    fn change(&self, check: Check, f: impl FnOnce(&mut State)) {
        if let Some(s) = held(&self.states).iter_mut().find(|s| s.check == check) {
            f(s);
        }
    }

    /// It went well at `at`.
    pub fn fine(&self, check: Check, at: i64) {
        self.change(check, |s| (s.wrong, s.last, s.heard) = (None, Some(at), true));
    }

    /// It went wrong. People read `text` if they do not know of it yet, so it must not quote data.
    pub fn wrong(&self, check: Check, text: impl Into<String>) {
        self.change(check, |s| (s.wrong, s.heard) = (Some(text.into()), true));
    }

    /// How it is now, for what is looked at all the time: nothing is wrong, or `wrong`. The log of the service
    /// gets a line when that changes, because nothing else there tells of it.
    pub fn report(&self, check: Check, wrong: Option<String>) {
        match (self.is_wrong(check), &wrong) {
            (false, Some(text)) => eprintln!("{}: {text}", check.title),
            (true, None) => eprintln!("Wieder in Ordnung: {}", check.title),
            _ => {}
        }
        match wrong {
            Some(text) => self.wrong(check, text),
            None => self.fine(check, now()),
        }
    }

    /// It went well before the program started. That says nothing about now.
    pub fn before(&self, check: Check, at: i64) {
        self.change(check, |s| s.last = Some(at));
    }

    pub fn is_wrong(&self, check: Check) -> bool {
        held(&self.states).iter().any(|s| s.check == check && s.wrong.is_some())
    }

    /// Everything that is wrong, without the data.
    pub fn troubles(&self, now: i64) -> Vec<Trouble> {
        held(&self.states).iter().filter_map(|s| {
            let text = s.wrong.clone().or_else(|| s.late(now))?;
            Some(Trouble { key: s.check.key.into(), title: s.check.title, text, past: false })
        }).collect()
    }

    /// Of what nobody knows yet how it is, so that a start does not tell anybody that it is well again.
    pub fn unknown(&self) -> Vec<&'static str> {
        held(&self.states).iter().filter(|s| !s.heard).map(|s| s.check.key).collect()
    }

    /// Key, whether it is fine, and when it last was, of everything that has been heard of.
    pub fn checks(&self, now: i64) -> Vec<(&'static str, bool, Option<i64>)> {
        let all = held(&self.states);
        all.iter().filter(|s| s.heard || s.late(now).is_some()).map(|s| (s.check.key, s.wrong.is_none() && s.late(now).is_none(), s.last)).collect()
    }

    /// Somebody could work with the tables just now.
    pub fn beat(&self) {
        self.beat.store(now(), Ordering::SeqCst);
    }

    pub fn hangs(&self, now: i64) -> bool {
        self.silent(now, if self.storing.load(Ordering::SeqCst) > 0 { STORES } else { HANGS })
    }

    fn silent(&self, now: i64, limit: i64) -> bool {
        self.beat.load(Ordering::SeqCst).saturating_add(limit) < now
    }

    /// Until what is returned goes away, a run that holds the tables is being stored.
    pub fn storing(&self) -> Storing<'_> {
        self.storing.fetch_add(1, Ordering::SeqCst);
        Storing(self)
    }

    pub fn set_data(&self, troubles: Vec<Trouble>) {
        *held(&self.data) = troubles;
    }

    /// Everything that is wrong now.
    pub fn all(&self, now: i64) -> Vec<Trouble> {
        let mut all = self.troubles(now);
        all.extend(held(&self.data).iter().filter(|t| !t.past).cloned());
        all
    }

    pub fn health(&self, now: i64) -> Health {
        if self.hangs(now) || self.is_wrong(DATABASE) {
            Health::Broken
        } else if self.all(now).is_empty() && !self.silent(now, HANGS) {
            Health::Fine
        } else {
            Health::Warning
        }
    }

    pub fn rooms(&self) -> BTreeMap<&'static str, Room> {
        held(&self.rooms).clone()
    }

    /// Look how much room there is for each of `folders`. One disk is told once.
    pub fn measure(&self, folders: &[Folder]) {
        let mut seen: Vec<Room> = Vec::new();
        for f in folders {
            let Some(room) = room(&f.path) else { continue };
            held(&self.rooms).insert(f.check.key, room);
            let known = seen.iter().any(|s| s.total == room.total && s.free.abs_diff(room.free) < room.total / 100);
            seen.push(room);
            self.report(f.check, scarce(f, room, self.is_wrong(f.check)).filter(|_| !known));
        }
    }

    /// How long the certificate is good for.
    pub fn certificate(&self, v: &Validity, now: i64) {
        // Those that are renewed by themselves every few weeks are renewed when a third of the time is left.
        let soon = (30 * DAY).min((v.until - v.from) / 4);
        let urgent = (3 * DAY).min(soon);
        self.report(CERTIFICATE, (v.until < now + soon).then(|| format!(
                "Das Zertifikat der Seite gilt nur bis {}. Danach warnen Browser vor der Seite, und Programme wie 'jssdb app ausliefern' verweigern sie. \
                 Ein neues wird ohne Neustart benutzt, sobald es an der Stelle des alten liegt.", show_time(v.until))));
        let how = if v.until < now { "ist abgelaufen" } else { "läuft in den nächsten Tagen ab" };
        self.report(CERTIFICATE_URGENT, (v.until < now + urgent).then(|| format!("Das Zertifikat der Seite {how}, am {}.", show_time(v.until))));
        match &v.refused {
            Some((e, since)) if since + ARRIVING < now => self.wrong(CERTIFICATE_NEW, format!("Das erneuerte Zertifikat geht nicht, das alte bleibt in Gebrauch: {e}.")),
            _ => self.fine(CERTIFICATE_NEW, now),
        }
    }

    /// A request was answered with this status.
    pub fn answered(&self, status: &str, took: Duration) {
        let class = status.bytes().next().map_or(0, |b| usize::from(b.wrapping_sub(b'0')));
        self.answered[if class < 6 { class } else { 0 }].fetch_add(1, Ordering::Relaxed);
        for (limit, n) in STEPS.iter().zip(&self.quick) {
            n.fetch_add(u64::from(took.as_secs_f64() <= *limit), Ordering::Relaxed);
        }
        self.took.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    }

    /// Answers by the first digit of their status, how many were as quick as each of `STEPS`, and the seconds all took.
    pub fn requests(&self) -> ([u64; 6], [u64; STEPS.len()], f64) {
        let read = |n: &AtomicU64| n.load(Ordering::Relaxed);
        (std::array::from_fn(|i| read(&self.answered[i])), std::array::from_fn(|i| read(&self.quick[i])), read(&self.took) as f64 / 1e6)
    }
}

/// See `Watch::storing`.
pub struct Storing<'a>(&'a Watch);

impl Drop for Storing<'_> {
    fn drop(&mut self) {
        // First, or it would look for a moment as if everything had been hanging.
        self.0.beat();
        self.0.storing.fetch_sub(1, Ordering::SeqCst);
    }
}

impl State {
    fn late(&self, now: i64) -> Option<String> {
        // The program may have been stopped for a while.
        let since = self.last.unwrap_or(0).max(self.since);
        (since.saturating_add(self.within) < now).then(|| match self.last {
            Some(at) => format!("{}. Zuletzt war alles gut am {}.", self.check.late, show_time(at)),
            None => format!("{}, seit dem Start am {}.", self.check.late, show_time(self.since)),
        })
    }
}

/// Expect an answer about each of these folders.
pub fn expect_rooms(watch: &Watch, folders: &[Folder]) {
    folders.iter().for_each(|f| watch.expect(f.check, SILENT));
}

/// Room for a folder, which may not exist yet.
fn room(path: &Path) -> Option<Room> {
    let there = path.ancestors().find(|p| p.exists()).unwrap_or(Path::new("."));
    let s = fs4::statvfs(there).ok()?;
    Some(Room { free: s.available_space(), total: s.total_space() })
}

/// What to say if there is too little room. `before`: there was already.
fn scarce(f: &Folder, room: Room, before: bool) -> Option<String> {
    let least = f.least.unwrap_or_else(|| (room.total / 10).min(ENOUGH_ROOM));
    // Not told as over while it goes up and down around the limit.
    let least = if before { least.saturating_add(least / 5) } else { least };
    (room.free < least).then(|| format!(
        "Auf der Platte mit {} sind nur noch {} von {} frei ({}). {}",
        f.with, gigabytes(room.free), gigabytes(room.total), f.path.display(), f.full))
}

fn gigabytes(bytes: u64) -> String {
    if bytes < 1 << 30 { format!("{} MB", bytes >> 20) } else { format!("{:.1} GB", bytes as f64 / f64::from(1 << 30)).replace('.', ",") }
}

/// A size such as `50GB`, in bytes.
pub fn size(text: &str) -> Result<u64, String> {
    let wrong = || format!("'{text}' ist keine Größe wie 50GB oder 500MB");
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit()).ok_or_else(wrong)?);
    let unit: u64 = match unit.trim() {
        "MB" => 1 << 20,
        "GB" => 1 << 30,
        "TB" => 1 << 40,
        _ => return Err(wrong()),
    };
    number.parse::<u64>().ok().and_then(|n| n.checked_mul(unit)).ok_or_else(wrong)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(w: &Watch, now: i64) -> Vec<String> {
        w.troubles(now).into_iter().map(|t| format!("{}: {}", t.key, t.text)).collect()
    }

    #[test]
    fn what_hangs_is_a_trouble_like_what_fails() {
        let (w, t) = (Watch::new(), now());
        // Not in use.
        w.wrong(BACKUP, "egal");
        assert!(w.troubles(t).is_empty() && w.unknown().is_empty());
        w.expect(BACKUP, 60 * MINUTE);
        assert_eq!((w.unknown(), w.health(t)), (vec!["sicherung"], Health::Fine));
        // A backup from last week is not late right after the start.
        w.before(BACKUP, t - 7 * DAY);
        assert!(w.troubles(t + 59 * MINUTE).is_empty() && !w.unknown().is_empty());
        assert!(texts(&w, t + 61 * MINUTE)[0].starts_with("sicherung: Es gibt keine neue tägliche Sicherung. Zuletzt war alles gut am "));
        w.fine(BACKUP, t + 61 * MINUTE);
        assert!(w.troubles(t + 62 * MINUTE).is_empty() && w.unknown().is_empty());
        w.wrong(BACKUP, "kein Platz");
        assert_eq!((texts(&w, t), w.health(t)), (vec!["sicherung: kein Platz".to_string()], Health::Warning));
        assert_eq!(w.checks(t), [("sicherung", false, Some(t + 61 * MINUTE))]);
        w.expect(DATABASE, ANY_TIME);
        assert!(!texts(&w, i64::MAX - 1).iter().any(|t| t.starts_with("datenbank")));
        w.wrong(DATABASE, "kaputt");
        assert_eq!(w.health(t), Health::Broken);
    }

    #[test]
    fn a_platform_that_hangs_is_broken() {
        let (w, t) = (Watch::new(), now());
        assert_eq!(w.health(t + MINUTE), Health::Fine);
        assert_eq!(w.health(t + 3 * MINUTE), Health::Broken);
        // Large tables may take longer to store, and nobody should stop that.
        let storing = w.storing();
        assert!(w.health(t + 3 * MINUTE) == Health::Warning && !w.hangs(t + 119 * MINUTE) && w.hangs(t + 121 * MINUTE));
        w.beat.store(t - 60 * MINUTE, Ordering::SeqCst);
        drop(storing);
        assert!(!w.hangs(now()) && w.hangs(now() + 3 * MINUTE));
    }

    #[test]
    fn room_is_scarce_below_a_tenth_or_twenty_gigabytes() {
        let f = |least| Folder { check: DISK, with: "dem Projekt", path: "/p".into(), full: FULL, least };
        let gb = |free: u64, total: u64| Room { free: free << 30, total: total << 30 };
        assert!(scarce(&f(None), gb(11, 100), false).is_none());
        assert_eq!(scarce(&f(None), gb(9, 100), false).unwrap(),
            "Auf der Platte mit dem Projekt sind nur noch 9,0 GB von 100,0 GB frei (/p). Ist sie voll, lässt sich nichts mehr speichern.");
        // Over only with some more room than that.
        assert!(scarce(&f(None), gb(11, 100), true).is_some() && scarce(&f(None), gb(12, 100), true).is_none());
        assert!(scarce(&f(None), gb(21, 4000), false).is_none() && scarce(&f(None), gb(19, 4000), false).is_some());
        assert!(scarce(&f(Some(50 << 30)), gb(49, 4000), false).is_some());
        assert_eq!((size("50GB"), size("7MB")), (Ok(50 << 30), Ok(7 << 20)));
        for wrong in ["50", "GB", "1,5GB", "-1GB", "99999999999999TB", ""] {
            assert!(size(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn certificates_are_told_in_time() {
        let t = now();
        let after = |days: i64, left: i64| {
            let w = Watch::new();
            [CERTIFICATE, CERTIFICATE_URGENT, CERTIFICATE_NEW].iter().for_each(|c| w.expect(*c, ANY_TIME));
            w.certificate(&Validity { from: t + (left - days) * DAY, until: t + left * DAY + MINUTE, refused: None }, t);
            w.troubles(t).into_iter().map(|t| t.key).collect::<Vec<_>>()
        };
        assert!(after(365, 31).is_empty());
        assert_eq!(after(365, 29), ["zertifikat"]);
        assert_eq!(after(365, 2), ["zertifikat", "zertifikat_dringend"]);
        assert_eq!(after(365, -1), ["zertifikat", "zertifikat_dringend"]);
        // Renewed by themselves when 30 of 90 or 15 of 45 days are left.
        assert!(after(90, 29).is_empty() && after(45, 14).is_empty());
        assert_eq!((after(90, 20), after(45, 10)), (vec!["zertifikat".to_string()], vec!["zertifikat".to_string()]));
        // Both files need not arrive in the same moment.
        let w = Watch::new();
        w.expect(CERTIFICATE_NEW, ANY_TIME);
        let refused = |since| Validity { from: t - DAY, until: t + 300 * DAY, refused: Some(("passt nicht".into(), since)) };
        w.certificate(&refused(t - MINUTE), t);
        assert!(w.troubles(t).is_empty());
        w.certificate(&refused(t - 11 * MINUTE), t);
        assert_eq!(w.troubles(t).len(), 1);
    }
}
