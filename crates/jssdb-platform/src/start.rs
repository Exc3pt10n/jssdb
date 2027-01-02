//! What starts runs by itself: the clock, new files, the end of another run, and one more try after a failure.
//!
//! Everything follows from the log of runs, the model, the files and the clock, so that a restart forgets nothing.

use crate::area::SHARED;
use crate::build::Load;
use crate::model::{Again, Arrival, Kind, LAST_DAY, Problem, Project, SCHEDULE, AREAS, Schedule, WEEKDAYS, hint};
use crate::runs::{FAILED, Past, QUICK, area, next_due, show_time, whole};
use jiff::tz::TimeZone;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::UNIX_EPOCH;

const SECOND: i64 = 1_000_000;
const MINUTE: i64 = 60 * SECOND;
const DAY: i64 = 24 * 60 * MINUTE;
/// Files have to stay as they are for so long before they start a run. Otherwise half of one could be loaded, and
/// its rows once more with the whole one. A transfer that hangs for a moment is not done yet.
const SETTLED: i64 = 30 * SECOND;
/// The same for a file that only says that the others are done.
const MARKED: i64 = 3 * SECOND;
/// So long the clock and further tries wait for files that are being written, if it is the same one all the time.
const GROWS: i64 = 60 * MINUTE;
/// And so long if there are always others, as where something arrives every few seconds.
const ARRIVE: i64 = 5 * MINUTE;
/// Nobody is told about a failure for so long if it is tried again meanwhile.
const QUIET: i64 = 60 * MINUTE;

const CLOCK: &str = "Zeitplan";
const FILE: &str = "Neue Datei";
const AFTER: &str = "Nach ";
const AGAIN: &str = "Wiederholung ";

/// Whether a run for this reason started by itself. Only those are tried again: whoever starts one sees how it ends.
fn by_itself(reason: &str) -> bool {
    [CLOCK, FILE, AFTER, AGAIN].iter().any(|r| reason.starts_with(r))
}

impl Project {
    /// Everything with a schedule that starts runs: the whole project (`None`), what is shared, and areas.
    pub fn schedules(&self) -> impl Iterator<Item = (Option<&str>, &Schedule)> {
        let whole = self.schedule.iter().map(|s| (None, s));
        let shared = self.shared_schedule.iter().map(|s| (Some(SHARED), s));
        let areas = self.areas.iter().filter_map(|(n, a)| Some((Some(n.as_str()), a.schedule.as_ref()?)));
        whole.chain(shared).chain(areas).filter(|(_, s)| s.starts_runs())
    }

    fn schedule_of(&self, name: &str) -> Option<&Schedule> {
        self.schedules().find(|(n, _)| *n == Some(name)).map(|s| s.1)
    }

    /// What people call an area.
    pub fn label<'a>(&'a self, name: &'a str) -> &'a str {
        self.areas.get(name).map_or(name, |a| &a.label)
    }

    /// The files whose arrival starts a run of this.
    fn awaited(&self, of: Option<&str>, s: &Schedule) -> Result<Vec<PathBuf>, String> {
        match &s.file {
            None => Ok(Vec::new()),
            Some((Arrival::Mark(file), _)) => Ok(vec![self.root.join(file)]),
            Some((Arrival::Any, _)) => {
                let mut all = Vec::new();
                for (_, file) in files_of(self, of) {
                    all.extend(self.deliveries(file)?.iter().map(|f| self.place_of(f)));
                }
                Ok(all)
            }
        }
    }
}

/// Tables that are loaded from files in the project, with these files.
fn files_of<'a>(p: &'a Project, of: Option<&'a str>) -> impl Iterator<Item = (&'a String, &'a str)> {
    let own = move |name: &str| of.is_none_or(|a| p.area("tabellen", name).unwrap_or(SHARED) == a);
    p.tables.iter().filter(move |(n, t)| t.kind == Kind::Raw && t.origin.is_none() && own(n)).map(|(n, t)| (n, t.file.as_str()))
}

/// Mistakes that would keep a run from ever starting.
pub fn check(p: &Project) -> Vec<Problem> {
    let mut out = Vec::new();
    for (of, s) in p.schedules() {
        let file = of.filter(|a| *a != SHARED).map_or(SCHEDULE.to_string(), |a| format!("{}/{a}.yaml", AREAS.0));
        let mut problem = |line: usize, message: String| out.push(Problem { file: file.clone(), line, message });
        if let Some((Arrival::Any, line)) = s.file && files_of(p, of).next().is_none() {
            problem(line, "'bei_datei: ja' wartet auf neue Dateien im Projekt, aber hier lädt keine Tabelle aus einer. Für Datenbanken und Quellen in der \
                           Cloud nimm 'alle_minuten', oder nenne eine Datei, etwa daten/fertig.txt".into());
        }
        for (name, line) in &s.after {
            if *name != SHARED && !p.areas.contains_key(name) {
                problem(*line, format!("den Bereich '{name}' gibt es nicht{}", hint(name, p.areas.keys().map(String::as_str).chain([SHARED]))));
            } else if Some(name.as_str()) != of && p.schedule_of(name).is_none() {
                let place = if name == SHARED { format!("in {SCHEDULE} unter '{SHARED}'") } else { format!("in {}/{name}.yaml", AREAS.0) };
                problem(*line, format!("'{name}' startet nie von selbst, also gäbe es nichts, worauf zu warten ist. Gib ihm Ladezeiten {place}. \
                                        Ein Lauf für das ganze Projekt lädt ohnehin beide"));
            } else if of.is_some_and(|of| waits_for(p, name, of, &mut Vec::new())) {
                problem(*line, format!("die Bereiche warten im Kreis aufeinander: '{name}' startet selbst erst nach '{}'", of.unwrap_or("")));
            }
        }
    }
    out
}

/// Whether `name` is `of` or starts only after it.
fn waits_for<'a>(p: &'a Project, name: &'a str, of: &str, seen: &mut Vec<&'a str>) -> bool {
    if name == of {
        return true;
    }
    if seen.contains(&name) {
        return false;
    }
    seen.push(name);
    p.schedule_of(name).is_some_and(|s| s.after.iter().any(|(n, _)| waits_for(p, n, of, seen)))
}

/// What changes when a file does: its size, when it was written and when it came here.
type Stamp = (u64, i64, i64);

#[derive(Default)]
struct Seen {
    files: BTreeMap<PathBuf, Stamp>,
    /// The ones that came last.
    new: Vec<PathBuf>,
    /// When a file was last found that is new or has changed.
    since: i64,
    /// When that was noticed.
    noticed: i64,
}

/// The files that schedules wait for, as they were last found.
#[derive(Default)]
pub struct Arrivals(Mutex<HashMap<Option<String>, Seen>>);

fn micros(t: std::io::Result<std::time::SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_micros() as i64)
}

fn stamp(path: &Path) -> std::io::Result<Stamp> {
    let m = std::fs::metadata(path)?;
    #[cfg(unix)]
    let came = {
        use std::os::unix::fs::MetadataExt;
        m.ctime() * SECOND + m.ctime_nsec() / 1000
    };
    #[cfg(not(unix))]
    let came = micros(m.created());
    Ok((m.len(), micros(m.modified()), came))
}

/// Windows does not open a file that somebody is still copying.
fn is_locked(f: &Path) -> bool {
    cfg!(windows) && std::fs::File::open(f).is_err_and(|e| matches!(e.raw_os_error(), Some(32 | 33)))
}

impl Arrivals {
    fn all(&self) -> MutexGuard<'_, HashMap<Option<String>, Seen>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Look at the files now. A run calls this at its beginning, before it reads them, so that they do not start another one.
    /// `at` is asked only after that: a folder may take long to answer, and what is found was not there for a run that began meanwhile.
    pub fn look(&self, p: &Project, at: impl Fn() -> i64) {
        for (of, s) in p.schedules().filter(|(_, s)| s.file.is_some()) {
            // A network drive that is away for a while says nothing about the files.
            let Ok(paths) = p.awaited(of, s) else { continue };
            let mut files = BTreeMap::new();
            let mut is_sure = true;
            for path in paths {
                match stamp(&path) {
                    Ok(s) => drop(files.insert(path, s)),
                    Err(e) => is_sure &= e.kind() == std::io::ErrorKind::NotFound,
                }
            }
            if is_sure {
                self.found(of, matches!(s.file, Some((Arrival::Mark(_), _))), files, at());
            }
        }
        self.all().retain(|of, _| p.schedules().any(|(n, s)| n == of.as_deref() && s.file.is_some()));
    }

    fn found(&self, of: Option<&str>, is_mark: bool, files: BTreeMap<PathBuf, Stamp>, now: i64) {
        let mut all = self.all();
        let Some(seen) = all.get_mut(&of.map(String::from)) else {
            // After a start: they may have come while the platform was not running. A file that was moved here keeps its times,
            // but then the folder has changed. For a mark that says nothing: the others are still on their way.
            let folders = files.keys().filter(|_| !is_mark).filter_map(|f| f.parent()).collect::<std::collections::BTreeSet<_>>();
            let changed = folders.iter().filter_map(|f| stamp(f).ok()).map(|s| s.1);
            let since = files.values().map(|s| s.1.max(s.2)).chain(changed).max().unwrap_or(0).min(now);
            all.insert(of.map(String::from), Seen { new: files.keys().cloned().collect(), files, since, noticed: now });
            return;
        };
        let new: Vec<PathBuf> = files.iter().filter(|(f, s)| seen.files.get(*f) != Some(s)).map(|(f, _)| f.clone()).collect();
        seen.files = files;
        if !new.is_empty() {
            (seen.new, seen.since, seen.noticed) = (new, now, now);
        }
    }

    /// Since when there are files that nobody is writing any more.
    fn settled(&self, of: Option<&str>, what: &Arrival, now: i64) -> Option<i64> {
        let calm = if matches!(what, Arrival::Any) { SETTLED } else { MARKED };
        let all = self.all();
        let s = all.get(&of.map(String::from)).filter(|s| !s.files.is_empty() && s.noticed + calm <= now)?;
        (!s.new.iter().any(|f| is_locked(f))).then_some(s.since)
    }

    /// Files that this would load and that somebody seems to be writing.
    fn growing(&self, p: &Project, of: Option<&str>, now: i64) -> Vec<PathBuf> {
        let all = files_of(p, of).filter_map(|(_, file)| Some(p.deliveries(file).ok()?.iter().map(|f| p.place_of(f)).collect::<Vec<_>>())).flatten();
        let mut out: Vec<PathBuf> = all.filter(|f| stamp(f).is_ok_and(|(_, written, came)| {
            // One from the future comes from a computer whose clock is wrong.
            (now - written).abs() < SETTLED || now - written.max(came) < DAY && is_locked(f)
        })).collect();
        // The clock of a network drive may be behind, but whoever watches it has noticed.
        let seen = self.all();
        out.extend(seen.get(&of.map(String::from)).filter(|s| s.noticed + SETTLED > now && s.since == s.noticed).into_iter().flat_map(|s| s.new.clone()));
        out
    }
}

/// Why a run starts.
#[derive(Clone, Debug, PartialEq)]
enum Cause {
    Clock,
    File,
    After(Vec<String>),
    Again(u32, u32),
}

impl Cause {
    fn reason(&self) -> String {
        match self {
            Cause::Clock => CLOCK.into(),
            Cause::File => FILE.into(),
            Cause::After(names) => format!("{AFTER}{}", names.join(" und ")),
            Cause::Again(n, most) => format!("{AGAIN}{n} von {most}"),
        }
    }
}

/// A run that should start now.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    /// The area, or `None` for everything.
    pub of: Option<String>,
    pub reason: String,
    since: i64,
    /// The files are known to be complete.
    is_complete: bool,
}

impl Due {
    pub fn load(&self) -> Load<'_> {
        self.of.as_deref().map_or(Load::All, Load::Area)
    }
}

/// How it is with one schedule.
#[derive(Clone, Debug, PartialEq)]
enum Standing {
    /// Nothing to do until then, or until something happens.
    Calm(Option<i64>),
    /// It failed and is tried again then.
    Again { at: i64, n: u32, most: u32 },
    /// It should have started, but these areas come first.
    Waits { since: i64, cause: Cause, names: Vec<String> },
    Due { since: i64, cause: Cause },
}

/// What is known when somebody asks what should start.
pub struct Moment<'a> {
    pub p: &'a Project,
    /// All runs, the last one first, also those that could not be written down, see `with_unwritten`.
    pub log: &'a [Past],
    pub now: i64,
    /// Without any run in the log, nothing before this was missed.
    pub start: i64,
    pub files: &'a Arrivals,
    pub zone: &'a TimeZone,
}

impl Moment<'_> {
    /// Runs that looked at this, the last one first. If one of everything fails, that says nothing about a single area.
    fn runs<'b>(&'b self, of: Option<&'b str>) -> impl Iterator<Item = &'b Past> {
        self.log.iter().filter(move |l| match of {
            None => whole(l),
            Some(a) => area(&l.reason) == Some(a) || whole(l) && l.result != FAILED,
        })
    }

    /// When this was last loaded or tried.
    fn last(&self, of: Option<&str>) -> i64 {
        self.runs(of).next().map_or(self.start, |l| l.begin)
    }

    /// When a run that failed is tried again, the number of that try, and when it failed first.
    fn again(&self, of: Option<&str>, a: Again) -> Option<(i64, u32, i64)> {
        let failed = || self.runs(of).take_while(|l| l.result == FAILED).filter(|l| by_itself(&l.reason));
        let last = failed().next()?;
        let done = |l: &Past| l.reason.strip_prefix(AGAIN).and_then(|r| r.split(' ').next()?.parse::<u32>().ok()).unwrap_or(0);
        let n = done(last) + 1;
        let first = failed().find(|l| done(l) == 0).unwrap_or(last).begin;
        (n <= a.most).then(|| (last.end + i64::from(a.minutes) * MINUTE, n, first))
    }

    fn standing(&self, of: Option<&str>, s: &Schedule) -> Standing {
        self.standing_within(of, s, 0)
    }

    fn standing_within(&self, of: Option<&str>, s: &Schedule, depth: usize) -> Standing {
        let last = self.last(of);
        let next = next_due(s, last, self.zone);
        // Without any run nobody has read the files yet, however old they are.
        let read = self.runs(of).next().map_or(-1, |l| l.begin);
        let clock = next.filter(|t| *t <= self.now).map(|t| (t, Cause::Clock));
        let file = s.file.as_ref().and_then(|(what, _)| self.files.settled(of, what, self.now)).filter(|t| *t > read).map(|t| (t, Cause::File));
        // `check` lets no circle pass.
        let open = |name: &str| depth < 50 && self.p.schedule_of(name).is_some_and(|s| !matches!(self.standing_within(Some(name), s, depth + 1), Standing::Calm(_)));
        let finished = |name: &str| self.runs(Some(name)).next().filter(|l| l.result != FAILED && l.begin > last).map(|l| l.end);
        let missing = || s.after.iter().map(|a| a.0.clone()).filter(|n| finished(n).is_none() || open(n)).collect::<Vec<_>>();
        let event = match clock.into_iter().chain(file).min_by_key(|e| e.0) {
            None if !s.has_trigger() && !s.after.is_empty() => {
                let names: Vec<String> = s.after.iter().map(|a| a.0.clone()).collect();
                let since = names.iter().filter_map(|n| finished(n)).max().unwrap_or(self.now);
                missing().is_empty().then_some((since, Cause::After(names)))
            }
            e => e,
        };
        if let Some((since, cause)) = event {
            return match missing() {
                names if names.is_empty() => Standing::Due { since, cause },
                names => Standing::Waits { since, cause, names },
            };
        }
        match s.again.and_then(|a| Some((self.again(of, a)?, a.most))) {
            Some(((at, n, _), most)) if at <= self.now => Standing::Due { since: at, cause: Cause::Again(n, most) },
            Some(((at, n, _), most)) => Standing::Again { at, n, most },
            None => Standing::Calm(next),
        }
    }

    /// The runs that should start now. One of everything goes first, because it stands for all others, then the one that waits longest.
    fn due(&self) -> Vec<Due> {
        let all = self.p.schedules().filter_map(|(of, s)| match self.standing(of, s) {
            Standing::Due { since, cause } => Some(Due { of: of.map(String::from), reason: cause.reason(), since, is_complete: cause == Cause::File }),
            _ => None,
        });
        let mut all: Vec<Due> = all.collect();
        all.sort_by_key(|d| (d.of.is_some(), d.since));
        all
    }

    /// Whether a failure of this is no news yet, because it is tried again soon.
    pub fn is_quiet(&self, of: Option<&str>) -> bool {
        let s = self.p.schedules().find(|(n, _)| *n == of).and_then(|(_, s)| s.again);
        s.and_then(|a| self.again(of, a)).is_some_and(|(_, _, first)| self.now < first + QUIET)
    }

    /// Areas whose time came longer ago than `by`, or `behind` if they wait for others, with that time and those others.
    pub fn late(&self, by: i64, behind: i64) -> Vec<(&str, i64, Vec<String>)> {
        let areas = self.p.schedules().filter_map(|(of, s)| Some((of?, s)));
        areas.filter_map(|(name, s)| {
            let (since, by, names) = match self.standing(Some(name), s) {
                Standing::Due { since, cause: Cause::Clock } => (since, by, Vec::new()),
                // Without times of its own, or with one every few minutes, it is meant to wait for as long as it takes.
                Standing::Waits { since, cause: Cause::Clock, names } if !s.daily.is_empty() => (since, behind, names),
                _ => return None,
            };
            // What was missed while the platform was not running starts with it.
            (since.max(self.start) + by < self.now).then_some((name, since, names))
        }).collect()
    }

    /// One line for each schedule, as people read it.
    pub fn lines(&self) -> Vec<Line> {
        self.p.schedules().map(|(of, s)| {
            let called = |names: &[String]| names.iter().map(|n| self.p.label(n)).collect::<Vec<_>>().join(", ");
            let next = match self.standing(of, s) {
                Standing::Due { .. } => "startet gleich".into(),
                Standing::Waits { names, since, .. } => format!("wartet seit {} auf {}", show_time(since), called(&names)),
                Standing::Again { at, n, most } => format!("fehlgeschlagen, Versuch {n} von {most} am {}", show_time(at)),
                Standing::Calm(Some(t)) if s.file.is_some() => format!("{} oder bei neuer Datei", show_time(t)),
                Standing::Calm(Some(t)) => show_time(t),
                Standing::Calm(None) if s.file.is_some() => "wartet auf eine neue Datei".into(),
                Standing::Calm(None) => format!("wartet auf {}", called(&s.after.iter().map(|a| a.0.clone()).collect::<Vec<_>>())),
            };
            Line {
                of: of.map(String::from),
                title: of.map_or("Ganzes Projekt", |n| if n == SHARED { "Gemeinsames" } else { self.p.label(n) }).into(),
                rule: rule(s, &called),
                last: self.runs(of).next().map(|l| (show_time(l.begin), l.result.clone())),
                next,
            }
        }).collect()
    }
}

/// The log with runs that could not be written down, as on a full disk.
pub fn with_unwritten(log: impl Iterator<Item = Past>, unwritten: impl Iterator<Item = Past>) -> Vec<Past> {
    let mut all: Vec<Past> = unwritten.filter(|l| l.reason != QUICK).chain(log).collect();
    all.sort_by_key(|l| std::cmp::Reverse(l.begin));
    all
}

/// Runs that have to wait because files of theirs are still being written. Half a file now and the whole one later would
/// count its rows twice.
#[derive(Default)]
pub struct Held(HashMap<Option<String>, (i64, BTreeMap<PathBuf, i64>)>);

impl Held {
    /// The run that should start now.
    pub fn next(&mut self, m: &Moment) -> Option<Due> {
        let all = m.due();
        self.0.retain(|of, _| all.iter().any(|d| d.of == *of));
        let found = all.into_iter().find(|d| d.is_complete || {
            let growing = m.files.growing(m.p, d.of.as_deref(), m.now);
            let (since, files) = self.0.entry(d.of.clone()).or_insert((m.now, BTreeMap::new()));
            *files = growing.into_iter().map(|f| (f.clone(), files.get(&f).copied().unwrap_or(m.now))).collect();
            let is_one_file = files.values().any(|first| first + 2 * SETTLED < m.now);
            files.is_empty() || *since + if is_one_file { GROWS } else { ARRIVE } <= m.now
        })?;
        self.0.remove(&found.of);
        Some(found)
    }
}

/// What people read about a schedule.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub of: Option<String>,
    pub title: String,
    pub rule: String,
    pub last: Option<(String, String)>,
    pub next: String,
}

fn rule(s: &Schedule, called: &dyn Fn(&[String]) -> String) -> String {
    let mut parts = Vec::new();
    if !s.daily.is_empty() {
        let mut times: Vec<String> = s.daily.iter().map(|(h, m)| format!("{h:02}:{m:02}")).collect();
        times.sort();
        let days = if !s.weekdays.is_empty() {
            let mut days = s.weekdays.clone();
            days.sort_unstable();
            days.dedup();
            days.iter().map(|d| { let n = WEEKDAYS[*d as usize - 1]; n[..1].to_uppercase() + &n[1..] }).collect::<Vec<_>>().join(", ")
        } else if !s.month_days.is_empty() {
            let mut days: Vec<i8> = s.month_days.iter().map(|d| if *d == LAST_DAY { i8::MAX } else { *d }).collect();
            days.sort_unstable();
            days.dedup();
            let days = days.iter().map(|d| if *d == i8::MAX { "letzten".into() } else { format!("{d}.") }).collect::<Vec<_>>();
            format!("am {} des Monats", days.join(", "))
        } else {
            "täglich".into()
        };
        parts.push(format!("{days} um {}", times.join(", ")));
    }
    match s.every {
        Some(1) => parts.push("jede Minute".into()),
        Some(n) => parts.push(format!("alle {n} Minuten")),
        None => {}
    }
    match &s.file {
        Some((Arrival::Any, _)) => parts.push("bei neuer Datei".into()),
        Some((Arrival::Mark(f), _)) => parts.push(format!("bei neuer Datei {f}")),
        None => {}
    }
    let mut text = parts.join(" und ");
    if !s.after.is_empty() {
        let names = called(&s.after.iter().map(|a| a.0.clone()).collect::<Vec<_>>());
        text = if text.is_empty() { format!("nach {names}") } else { format!("{text}, aber erst nach {names}") };
    }
    if let Some(a) = s.again {
        text += &format!("; nach einem Fehler noch {} Mal, jeweils nach {}", a.most, if a.minutes == 1 { "einer Minute".into() } else { format!("{} Minuten", a.minutes) });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::{OK, reason};

    const HOUR: i64 = 60 * MINUTE;

    fn project(areas: &[(&str, Schedule)], whole: Option<Schedule>) -> Project {
        let area = |s: &Schedule| crate::model::Area { label: "Lager".into(), about: String::new(), released: Vec::new(), schedule: Some(s.clone()), line: 1 };
        Project { areas: areas.iter().map(|(n, s)| (n.to_string(), area(s))).collect(), schedule: whole, ..Project::default() }
    }

    fn at(hour: i8) -> Schedule {
        Schedule { daily: vec![(hour, 0)], ..Schedule::default() }
    }

    fn after(names: &[&str]) -> Schedule {
        Schedule { after: names.iter().map(|n| (n.to_string(), 1)).collect(), ..Schedule::default() }
    }

    /// The log from runs in the order of time: why, the area or nothing, when it began, and whether it worked. Each takes a minute.
    fn log(runs: &[(&str, &str, i64, bool)]) -> Vec<Past> {
        let one = |(why, of, begin, good): &(&str, &str, i64, bool)| Past {
            begin: *begin, end: begin + MINUTE, reason: reason(why, if of.is_empty() { Load::All } else { Load::Area(of) }),
            user: String::new(), result: if *good { OK } else { FAILED }.into(), message: String::new(),
        };
        runs.iter().rev().map(one).collect()
    }

    fn moment<R>(p: &Project, log: &[Past], files: &Arrivals, now: i64, f: impl FnOnce(&Moment) -> R) -> R {
        f(&Moment { p, log, now, start: 0, files, zone: &TimeZone::UTC })
    }

    /// The reason of the run that is due, as the log would have it.
    fn due(p: &Project, runs: &[(&str, &str, i64, bool)], now: i64) -> Option<String> {
        moment(p, &log(runs), &Arrivals::default(), now, |m| m.due().first().map(|d| reason(&d.reason, d.load())))
    }

    #[test]
    fn an_area_waits_for_others() {
        let chain = project(&[("a", at(5)), ("b", after(&["a"])), ("c", after(&["a", "b"]))], None);
        assert_eq!(due(&chain, &[], 4 * HOUR), None);
        assert_eq!(due(&chain, &[], 5 * HOUR).unwrap(), "Zeitplan, nur Bereich a");
        let a = (CLOCK, "a", 5 * HOUR, true);
        assert_eq!(due(&chain, &[a], 6 * HOUR).unwrap(), "Nach a, nur Bereich b");
        let b = ("Nach a", "b", 6 * HOUR, true);
        assert_eq!(due(&chain, &[a, b], 7 * HOUR).unwrap(), "Nach a und b, nur Bereich c");
        let c = ("Nach a und b", "c", 7 * HOUR, true);
        assert_eq!(due(&chain, &[a, b, c], 8 * HOUR), None);
        // One that fails holds up what comes after it, until it works, whoever starts it.
        assert_eq!(due(&chain, &[(CLOCK, "a", 5 * HOUR, false)], 6 * HOUR), None);
        assert_eq!(due(&chain, &[a, b, c, (CLOCK, "a", 29 * HOUR, true), ("Nach a", "b", 30 * HOUR, false)], 31 * HOUR), None);
        assert_eq!(due(&chain, &[(CLOCK, "a", 5 * HOUR, false), ("Seite", "a", 6 * HOUR, true)], 7 * HOUR).unwrap(), "Nach a, nur Bereich b");
        // A run of everything was one of each of them, unless it failed.
        assert_eq!(due(&chain, &[("Seite", "", 6 * HOUR, true)], 7 * HOUR), None);
        assert_eq!(due(&chain, &[a, ("Seite", "", 6 * HOUR, false)], 7 * HOUR).unwrap(), "Nach a, nur Bereich b");
    }

    #[test]
    fn times_hold_back_what_has_to_wait() {
        let p = project(&[("a", at(4)), ("b", Schedule { after: after(&["a"]).after, ..at(5) })], None);
        let day = [(CLOCK, "a", 4 * HOUR, true), (CLOCK, "b", 5 * HOUR, true)];
        assert_eq!(due(&p, &day[..1], 4 * HOUR + 30 * MINUTE), None);
        assert_eq!(due(&p, &day[..1], 5 * HOUR).unwrap(), "Zeitplan, nur Bereich b");
        // One more run of a during the day does not stand for that of the next morning.
        let more = [day[0], day[1], ("Seite", "a", 9 * HOUR, true)];
        assert_eq!(due(&p, &more, 29 * HOUR).unwrap(), "Zeitplan, nur Bereich a");
        let failed = [more[0], more[1], more[2], (CLOCK, "a", 28 * HOUR, false)];
        assert_eq!(due(&p, &failed, 29 * HOUR), None);
        let files = Arrivals::default();
        let late = |now| moment(&p, &log(&failed), &files, now, |m| m.late(15 * MINUTE, 2 * HOUR).into_iter().map(|(n, t, w)| (n.to_string(), t, w)).collect::<Vec<_>>());
        assert!(late(30 * HOUR).is_empty());
        assert_eq!(late(32 * HOUR), [("b".to_string(), 29 * HOUR, vec!["a".to_string()])]);
        let lines = moment(&p, &log(&failed), &files, 30 * HOUR, |m| m.lines());
        assert!(lines[1].next.starts_with("wartet seit ") && lines[1].rule == "täglich um 05:00, aber erst nach Lager", "{lines:?}");
        // One of everything goes first, and then none of an area is left.
        let all = project(&[("a", at(4))], Some(at(5)));
        assert_eq!(due(&all, &[], 5 * HOUR).unwrap(), "Zeitplan");
        assert_eq!(due(&all, &[(CLOCK, "", 5 * HOUR, true)], 6 * HOUR), None);
    }

    #[test]
    fn what_fails_is_tried_again_some_times() {
        let again = Schedule { again: Some(Again { most: 2, minutes: 5 }), ..at(5) };
        let p = project(&[("a", again)], None);
        let t = |minutes: i64| 5 * HOUR + minutes * MINUTE;
        let mut runs = vec![(CLOCK, "a", t(0), false)];
        assert_eq!(due(&p, &runs, t(5)), None);
        assert_eq!(due(&p, &runs, t(6)).unwrap(), "Wiederholung 1 von 2, nur Bereich a");
        let quiet = |runs: &[_], now| moment(&p, &log(runs), &Arrivals::default(), now, |m| m.is_quiet(Some("a")));
        assert!(quiet(&runs, t(3)) && !quiet(&runs, t(60)));
        // Whoever tries it meanwhile changes nothing, unless it works.
        runs.push(("Seite", "a", t(2), false));
        assert_eq!(due(&p, &runs, t(6)).unwrap(), "Wiederholung 1 von 2, nur Bereich a");
        runs.push(("Wiederholung 1 von 2", "a", t(6), false));
        assert_eq!((due(&p, &runs, t(11)), due(&p, &runs, t(12)).unwrap().as_str()), (None, "Wiederholung 2 von 2, nur Bereich a"));
        runs.push(("Wiederholung 2 von 2", "a", t(12), false));
        assert_eq!((due(&p, &runs, t(600)), quiet(&runs, t(13))), (None, false));
        // The next day begins anew.
        assert_eq!(due(&p, &runs, 29 * HOUR).unwrap(), "Zeitplan, nur Bereich a");
        runs.push((CLOCK, "a", 29 * HOUR, false));
        assert_eq!(due(&p, &runs, 30 * HOUR).unwrap(), "Wiederholung 1 von 2, nur Bereich a");
        // What people start is theirs to start again.
        assert_eq!(due(&p, &[(CLOCK, "a", t(0), true), ("Seite", "a", t(60), false)], t(120)), None);
    }

    #[test]
    fn files_count_once_they_are_complete() {
        let p = project(&[("a", Schedule { file: Some((Arrival::Any, 1)), ..Schedule::default() })], None);
        let files = Arrivals::default();
        let found = |list: &[(&str, u64)], now: i64| files.found(Some("a"), false, list.iter().map(|(n, size)| (PathBuf::from(n), (*size, 0, 0))).collect(), now * SECOND);
        let due = |runs: &[i64], now: i64| {
            let runs: Vec<_> = runs.iter().map(|t| ("x", "a", t * SECOND, true)).collect();
            moment(&p, &log(&runs), &files, now * SECOND, |m| m.due().first().map(|d| d.reason.clone()))
        };
        found(&[("/nowhere/1", 5)], 100);
        // Nobody has ever loaded it, for example because the platform was killed before.
        assert!(due(&[], 200).is_some());
        assert_eq!(due(&[50], 200), None);
        found(&[("/nowhere/1", 5), ("/nowhere/2", 1)], 300);
        found(&[("/nowhere/1", 5), ("/nowhere/2", 9)], 305);
        assert_eq!((due(&[50], 334), due(&[50], 335).unwrap().as_str()), (None, "Neue Datei"));
        // The run looks at the files when it begins.
        found(&[("/nowhere/1", 5), ("/nowhere/2", 9), ("/nowhere/3", 1)], 340);
        assert_eq!(due(&[50, 340], 400), None);
        // Taking files away starts nothing, a changed one does, also with an older date.
        found(&[("/nowhere/3", 1)], 410);
        assert_eq!(due(&[50, 340], 500), None);
        found(&[("/nowhere/3", 2)], 510);
        assert!(due(&[50, 340], 540).is_some());
    }

    /// A folder with a file `daten/a_1.csv` that the area `a` loads.
    fn folder(name: &str, file: Option<Arrival>, s: Schedule) -> (PathBuf, Project) {
        let dir = std::env::temp_dir().join(format!("jssdb-start-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (f, text) in [("tabellen/roh.yaml", "tabelle: roh\nbereich: a\nart: rohdaten\ndatei: daten/a_*.csv\nfelder: {x: ganzzahl}\n"), ("bereiche/a.yaml", "bereich: a\n"), ("daten/a_1.csv", "x\n1\n")] {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), text).unwrap();
        }
        let mut p = Project::read(&dir).unwrap().0;
        p.areas.get_mut("a").unwrap().schedule = Some(Schedule { file: file.map(|f| (f, 1)), ..s });
        (dir, p)
    }

    fn written(path: &Path, at: i64) {
        std::fs::File::options().append(true).open(path).unwrap().set_modified(UNIX_EPOCH + std::time::Duration::from_micros(at as u64)).unwrap();
    }

    #[test]
    fn a_mark_is_not_new_because_others_arrive() {
        let (dir, p) = folder("mark", Some(Arrival::Mark("daten/fertig.txt".into())), Schedule::default());
        std::fs::write(dir.join("daten/fertig.txt"), "1").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let run = crate::runs::now();
        std::thread::sleep(std::time::Duration::from_millis(50));
        // The platform starts again while the next delivery is on its way.
        std::fs::write(dir.join("daten/a_2.csv"), "x\n").unwrap();
        let files = Arrivals::default();
        let due = |now| moment(&p, &log(&[("x", "a", run, true)]), &files, now, |m| m.due().len());
        files.look(&p, crate::runs::now);
        assert_eq!(due(crate::runs::now() + MINUTE), 0);
        std::fs::write(dir.join("daten/fertig.txt"), "zwei").unwrap();
        files.look(&p, crate::runs::now);
        assert_eq!(due(crate::runs::now() + MINUTE), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_comes_while_somebody_looks_is_found_the_next_time() {
        let (dir, p) = folder("slow", Some(Arrival::Any), Schedule::default());
        let files = Arrivals::default();
        files.look(&p, || 100 * MINUTE);
        std::fs::write(dir.join("daten/a_2.csv"), "x\n2\n").unwrap();
        // The folder takes long, and a run began at minute 105. The time counts when the answer is there.
        let clock = std::cell::Cell::new(104 * MINUTE);
        files.look(&p, || { clock.set(106 * MINUTE); clock.get() });
        let due = moment(&p, &log(&[("x", "a", 105 * MINUTE, true)]), &files, 110 * MINUTE, |m| m.due().len());
        assert_eq!(due, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_clock_and_further_tries_wait_for_files_that_grow() {
        let every = Schedule { every: Some(1), again: Some(Again { most: 3, minutes: 1 }), ..Schedule::default() };
        for (name, s, good) in [("clock", every.clone(), true), ("again", Schedule { every: None, ..every }, false)] {
            let (dir, p) = folder(name, Some(Arrival::Any), s);
            let (one, two) = (dir.join("daten/a_1.csv"), dir.join("daten/a_2.csv"));
            let begin = 1_000_000 * MINUTE;
            let runs = log(&[(CLOCK, "a", begin, good)]);
            let (files, mut held) = (Arrivals::default(), Held::default());
            let mut next = |seconds: i64| moment(&p, &runs, &files, begin + 3 * MINUTE + seconds * SECOND, |m| held.next(m).is_some());
            written(&one, begin - MINUTE);
            written(&two_of(&two), begin + 3 * MINUTE);
            assert!(!next(0) && !next(29), "{name}");
            written(&two, begin + 4 * MINUTE);
            assert!(!next(61) && next(91), "{name}");
            // One that grows all the time holds them for an hour, many small ones for some minutes.
            let mut until = |path: &dyn Fn(i64) -> PathBuf| (0..).map(|n| n * 20).find(|n| {
                let f = path(*n);
                written(&two_of(&f), begin + 3 * MINUTE + n * SECOND);
                next(*n)
            }).unwrap();
            assert_eq!(until(&|_| two.clone()), 3600, "{name}");
            assert_eq!(until(&|n| dir.join(format!("daten/a_{n}.csv"))), 300, "{name}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Create the file if it is not there.
    fn two_of(path: &Path) -> PathBuf {
        std::fs::File::options().append(true).create(true).open(path).unwrap();
        path.into()
    }

    #[test]
    fn a_failure_that_nobody_could_write_down_is_tried_again() {
        let p = project(&[("a", Schedule { file: Some((Arrival::Any, 1)), again: Some(Again { most: 3, minutes: 5 }), ..Schedule::default() })], None);
        let unwritten = log(&[("Wiederholung 1 von 3", "a", HOUR, false)]);
        let all = with_unwritten(log(&[("x", "a", MINUTE, true)]).into_iter(), unwritten.into_iter());
        let due = |now| moment(&p, &all, &Arrivals::default(), now, |m| m.due().first().map(|d| d.reason.clone()));
        assert_eq!((due(HOUR + 5 * MINUTE), due(HOUR + 6 * MINUTE).unwrap().as_str()), (None, "Wiederholung 2 von 3"));
    }
}
