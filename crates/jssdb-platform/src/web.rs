//! Reports and planning forms in a browser.

mod admin;
mod rights;
mod settings;

use crate::answers::Answers;
use crate::functions;
use crate::outlook::{self, Source as Foreseen, Wanted};
use crate::http::{self, Hurried, attachment, Request, Response, list, text};
use crate::lights::Colour;
use crate::locks::{LOCKS, Locks, lock};
use crate::documents::{self, Documents, MOST_IN_FILE, documents};
use crate::export::{self, filters_text, lights_text, measure_label, trait_label};
use crate::model::{COLOURS, Chart, Input, Journal, Limit, Overview, Project, Report, Show, Sort};
use crate::planning::{Actual, Cell, CellUnit, Done, Entry, Mask, Place, Refused, actual, base, copy_actual, discard, draft, enter, mask, mask_of, planning, publish, spread_by, take_back, trait_value as typed};
use crate::spread::Basis;
use crate::access::{EVERYTHING, Reach, Rights};
use crate::backup::{back_up, backups, failed_store, forget_old, made};
use crate::points::Target;
use crate::build::{Change, Load, MAX_LOG, checksum, compute, is_log_long, load_own, preview};
use crate::start::{Arrivals, Held, Moment, with_unwritten};
use crate::runs::{QUICK, RUNS, Past, Run, is_whole, last_quick, last_whole, next_due, now, past, reason, show_time, user, whole};
use crate::report::{Choice, Pivot, axes, chosen, run, values, show_measure, show_with, sortable, today};
use crate::review::{COMMENTS, Reviewer, STEPS, Said, Step, comment, comments_in, history, refusal, take};
use crate::metrics;
use crate::notify::{Sender, Situation, Ways, missed, troubles};
use crate::ship;
use crate::transport::{Entrance, Transport};
use crate::saved::{self, VIEWS};
use crate::steps::{Fresh, Progress, STEPS as LOADED, Step as Loaded, fresh, set_aside, show_millis, steps};
use crate::structure::Look;
use crate::mqtt::Listeners;
use crate::period::Period;
use crate::protocol::{self, KINDS, Line, Visits};
use crate::forward::{self, Goal};
use crate::person::{self, Asked};
use crate::testdata;
use crate::tls::Tls;
use crate::upload::{self, Sent, Uploads};
use crate::workbook;
use crate::newer::newer;
use crate::command::in_package;
use crate::company::{self, Company, Failed, Way};
use crate::openid::BACK;
use crate::users::{Sessions, Users, user_name};
use crate::tries::{Devices, From};
use crate::visitors::{Visitor, Visitors};
use crate::watch::{self, ANY_TIME, BACKUP, CERTIFICATE, CERTIFICATE_NEW, CERTIFICATE_URGENT, DATABASE, DELETION, DISK, DISK_BACKUPS, DISK_SECOND, DISK_TEMPORARY, Folder, Health, POINTS, PROTOCOL, SECOND_BACKUP, Watch, WRITING};
use jssdb_execution::{Gate, Pass};
use jssdb_persist::Store;
use jssdb_types::Cancel;
use rustls::{ServerConnection, StreamOwned};
use std::io::{Read, Write};
use jiff::tz::TimeZone;
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};
use std::collections::{BTreeSet, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

/// How many connections the system keeps until they are let in.
const WAITING: i32 = 4096;
/// Where a model is sent to.
pub const SHIP: &str = "/api/ausliefern";
/// Where a filled form is sent to.
pub const LOAD: &str = "/api/einlesen";
/// The answer to addresses that there are not.
pub const UNKNOWN: &str = "das gibt es hier nicht";
/// Where test data are fetched.
pub const TESTS: &str = "/api/testdaten";
/// Where everything about a person is found and deleted: `wer` as often as needed, `tun` is `zeigen`, `auskunft`, `loeschen` or
/// `liste`, then `summen`, `leeren` and `zustimmung`.
pub const PERSON: &str = "/api/person";
/// Where files with data are sent to, in pieces.
/// Show what of the running model can be released for the next server, and release it.
pub const RELEASE: &str = "/api/stand";
pub const UPLOAD: &str = "/api/hochladen";
/// Where it is asked what such a file would change, and where it is taken in.
pub const TAKE: &str = "/api/lieferung";
/// Where the way to the provider of the company begins.
const GO: &str = "/anmeldung/firma";
/// Says whether the platform is healthy, without signing in.
const HEALTH: &str = "/health";
/// Only whether it answers, for programs that start it again otherwise. That would not help a damaged database.
const ALIVE: &str = "/health/live";
/// Numbers for programs that watch it.
const METRICS: &str = "/metrics";
/// How often the schedule is looked at.
const TICK: Duration = Duration::from_secs(5);

/// How often the length of the log is looked at.
const LOOK_AT_LOG: Duration = Duration::from_millis(500);

/// How the platform runs on this computer. Nothing of it belongs to the model.
#[derive(Default)]
pub struct Options {
    /// The folder of the database, if it is not in the project.
    pub data: Option<PathBuf>,
    /// Encrypt connections.
    pub tls: Option<Tls>,
    /// Make a backup every day in this folder, and save there every few minutes what has changed.
    pub backups: Option<PathBuf>,
    /// The latter also in this folder of another computer.
    pub second_backup: Option<PathBuf>,
    /// Bytes that should be free on the disks of the project and the backups, instead of what is usual.
    pub least_room: Option<u64>,
    /// Where to ask for a new version of the program, if that goes from the browser. See `updates`.
    pub updates: Option<PathBuf>,
}

/// From one check of all table files to the next, and if one of them is damaged.
const VERIFY_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const VERIFY_AGAIN: Duration = Duration::from_secs(60 * 60);

/// From one backup to the next, in microseconds.
const BACKUP_EVERY: i64 = 24 * 60 * 60 * 1_000_000;
/// After a failed backup, until the next try.
const BACKUP_AGAIN: i64 = 60 * 60 * 1_000_000;
/// From the beginning of one point to that of the next. If everything is lost, the last complete one is so old, plus the time
/// that the next one took. So at most 15 minutes are missing as long as a point is written within 5.
const POINT_EVERY: Duration = Duration::from_micros(crate::points::ROUND as u64);
/// After a failed one. The network may be back soon.
const POINT_AGAIN: Duration = Duration::from_secs(60);
/// So many have to fail in a row before people are told.
const POINT_FAILURES: usize = 3;
/// People are told if there has been no good one for so long, in microseconds. What hangs does not fail.
const POINT_LATE: i64 = 30 * 60 * 1_000_000;
/// A backup may begin and take so much longer until somebody is told that there is none.
const BACKUP_LATE: i64 = 3 * 60 * 60 * 1_000_000;

/// People are told if another system has taken no lines of the protocol for so long, in microseconds.
const PROTOCOL_LATE: i64 = 15 * 60 * 1_000_000;

/// When something was done, and what went wrong.
type Tried = Option<(i64, Result<(), String>)>;

struct App {
    project: Project,
    /// Tells this model in this start of the program from every other.
    print: String,
    store: Store,
    /// By planning, until the next run. Entries do not change them.
    actuals: HashMap<String, Arc<Actual>>,
    /// How many runs have changed something.
    runs: u64,
    /// What each user can take back, the latest last, by planning, version and user. Only since
    /// the start of the program.
    undo: HashMap<[String; 3], Vec<Done>>,
    /// The last run, if it failed and not even that could be written down.
    unwritten: Option<Past>,
}

/// How many entries somebody can take back.
const MAX_UNDO: usize = 50;

/// What tells one model in one start of the program from every other. The numbers that columns of
/// tables have begin anew with each start.
fn print(p: &Project, start: i64) -> String {
    checksum(format!("{start} {p:?}").as_bytes())
}

impl App {
    /// Keep what was done, so that it can be taken back. Returns the message.
    fn remember(&mut self, planning: &str, version: &str, person: &Person, done: Done) -> String {
        if !done.entries.is_empty() {
            let list = self.undo.entry([planning, version, &person.name].map(String::from)).or_default();
            if list.len() == MAX_UNDO {
                list.remove(0);
            }
            list.push(Done { message: String::new(), entries: done.entries });
        }
        done.message
    }

    fn failed(&mut self, run: &Run, message: &str) {
        let line = run.failed(message, &mut self.store);
        // A whole run matters more than one that only asks for new rows.
        if run.reason != QUICK || self.unwritten.as_ref().is_none_or(|l| l.reason == QUICK) {
            self.unwritten = line;
        }
    }

    fn worked(&mut self, run: &Run) {
        self.unwritten.take_if(|l| run.reason != QUICK || l.reason == QUICK);
    }

    /// Forget what a run has changed.
    fn renew(&mut self) {
        self.actuals.clear();
        self.runs += 1;
    }

    fn known_actual(&self, planning: &str) -> Option<&Arc<Actual>> {
        self.actuals.get(planning).filter(|a| a.day == today())
    }

    fn actual(&mut self, planning: &str) -> Result<Arc<Actual>, String> {
        if let Some(a) = self.known_actual(planning) {
            return Ok(a.clone());
        }
        let new = Arc::new(actual(&self.project, planning, self.store.database())?);
        self.actuals.insert(planning.into(), new.clone());
        Ok(new)
    }
}

struct Web {
    /// The folder of the database.
    data: PathBuf,
    /// Who comes and takes data along.
    visits: Visits,
    app: Mutex<App>,
    addr: SocketAddr,
    /// The folder of the project.
    root: PathBuf,
    /// When the program started.
    start: i64,
    /// The user of the operating system, for runs of the schedule and while nobody signs in.
    user: String,
    users: Users,
    sessions: Sessions,
    /// There have been users since the start. If their file disappears, nobody may do anything.
    closed: AtomicBool,
    tls: Option<Tls>,
    backups: Option<PathBuf>,
    second_backup: Option<PathBuf>,
    /// When the last backup was tried, and what went wrong.
    backup: Mutex<Tried>,
    /// The same for what is saved every few minutes: here, and on the other computer. The time is that of the last good one.
    points: Mutex<[Tried; 2]>,
    visitors: Visitors,
    /// What the platform knows about its own state.
    watch: Watch,
    /// Whose disks should have room.
    folders: Vec<Folder>,
    /// Reports as they were sent, for everybody else who asks for the same.
    answers: Answers,
    /// Lets only some reports be computed at once. More would take longer all together, and more memory.
    gate: Gate,
    /// Held while the sums of a planning are computed, so that others do not begin the same.
    summing: Mutex<()>,
    /// Held during a run, so that there is one at a time.
    running: Mutex<()>,
    /// The files that start runs.
    arrivals: Arrivals,
    /// Held while test data are put together.
    fetching: Mutex<()>,
    /// Files that people have sent and not yet agreed to.
    uploads: Uploads,
    /// Held while it is computed what one of them changes.
    previewing: Mutex<()>,
    /// Held while the log is folded into the table files. Who waits for it must not have `app`.
    folding: Mutex<()>,
    /// The run that is under way, for others to look at. Not those that only ask for new rows.
    current: Mutex<Option<Current>>,
    /// Whom to tell about failed runs, by name and kind, and why somebody could not be reached.
    told: Mutex<Vec<(String, String, String)>>,
    /// See `Options`.
    updates: Option<PathBuf>,
    /// How many bytes of the table files stay in memory between requests.
    cache: usize,
}

/// Why the platform does not serve other computers.
pub const FOR_OTHERS: &str = "für andere Rechner braucht es ein Zertifikat (--zertifikat und --schluessel) und Nutzer (jssdb app nutzer)";

/// Say on the board whether a deletion waits to be finished. Messages go elsewhere, so this does not name files, which can
/// be called like the person.
fn tell_deletion(watch: &Watch, done: bool) {
    if done {
        watch.fine(DELETION, now());
    } else {
        watch.wrong(DELETION, "Das Löschen einer Person ist nicht zu Ende gekommen. Bis dahin lädt JSSDB keine Dateien, und die Person kann noch in Dateien stehen. Woran es liegt, steht beim nächsten Laden unter Ladeläufe.");
    }
}

/// Answer until the program ends. Other computers can be let in only with encryption, because
/// passwords cross the network, and with users, because otherwise everybody may read and plan.
pub fn serve(listener: &TcpListener, project: Project, store: Store, options: Options) -> std::io::Result<()> {
    jssdb_hardware::return_large_memory();
    let addr = listener.local_addr()?;
    let Options { data, tls, backups, second_backup, least_room, updates } = options;
    let start = now();
    let mut store = store;
    let verify = store.verifier();
    let app = Mutex::new(App { print: print(&project, start), project, store, actuals: HashMap::new(), runs: 0, undo: HashMap::new(), unwritten: None });
    let invalid = |e: String| std::io::Error::other(e);
    let root = app.lock().unwrap_or_else(PoisonError::into_inner).project.root.clone();
    protocol::model(&root, &protocol::model_files(&root), &user(), "Start").map_err(invalid)?;
    let data = data.unwrap_or_else(|| root.join(crate::backup::DATABASE));
    let deleted = {
        // A deletion that was interrupted.
        let mut app = app.lock().unwrap_or_else(PoisonError::into_inner);
        let (p, db) = (app.project.clone(), app.store.database().clone());
        // People can still work. Only loading has to wait, see `finish_deletion`.
        let done = person::finish(&p, &data, db, &user(), &mut || app.store.checkpoint().map(drop).map_err(|e| e.to_string()));
        done.inspect_err(|e| eprintln!("Löschen einer Person: {e}")).is_ok()
    };
    let users = Users::of(&root);
    let closed = users.read().map_err(invalid)?.is_some();
    company::prepare(&root, &user()).map_err(invalid)?;
    if !addr.ip().is_loopback() && (tls.is_none() || !closed) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, FOR_OTHERS));
    }
    let cache = jssdb_hardware::memory().map_or(usize::MAX, |b| usize::try_from(b / 2).unwrap_or(usize::MAX));
    let sessions = Sessions::new(Devices::of(&root).map_err(invalid)?).map_err(invalid)?;
    let gate = Gate::new(std::thread::available_parallelism().map_or(2, usize::from));
    let uploads = Uploads::of(&root);
    let mut folders = vec![Folder { check: DISK, with: "dem Projekt", path: root.clone(), full: watch::FULL, least: least_room }];
    folders.extend(backups.iter().map(|b| Folder { check: DISK_BACKUPS, with: "den Sicherungen", path: b.clone(), full: watch::FULL_BACKUPS, least: least_room }));
    folders.push(Folder { check: DISK_TEMPORARY, with: "den Zwischenständen", path: std::env::temp_dir(), full: watch::FULL_TEMPORARY, least: None });
    let watch = Watch::new();
    watch.expect(DATABASE, ANY_TIME);
    watch.expect(WRITING, ANY_TIME);
    if backups.is_some() {
        watch.expect(BACKUP, BACKUP_EVERY + BACKUP_LATE);
    }
    for (check, _) in [(POINTS, &backups), (SECOND_BACKUP, &second_backup)].into_iter().filter(|(_, into)| into.is_some()) {
        watch.expect(check, POINT_LATE);
    }
    if second_backup.is_some() {
        watch.expect(DISK_SECOND, POINT_LATE);
    }
    if tls.is_some() {
        [CERTIFICATE, CERTIFICATE_URGENT, CERTIFICATE_NEW].iter().for_each(|c| watch.expect(*c, ANY_TIME));
    }
    watch::expect_rooms(&watch, &folders);
    watch.expect(DELETION, ANY_TIME);
    tell_deletion(&watch, deleted);
    let web = Arc::new(Web { data, visits: Visits::of(&root), uploads, previewing: Mutex::new(()), app, addr, root, start, user: user(), users, sessions, closed: AtomicBool::new(closed), tls, backups, second_backup: second_backup.clone(), backup: Mutex::default(), points: Mutex::default(), visitors: Visitors::default(), watch, folders, answers: Answers::default(), gate, summing: Mutex::new(()), running: Mutex::new(()), arrivals: Arrivals::default(), fetching: Mutex::new(()), folding: Mutex::new(()), current: Mutex::default(), told: Mutex::default(), updates, cache });
    // Before the run that makes up for it.
    let before = {
        let app = web.app();
        load_own(app.store.database()).ok().and_then(|()| missed(&app.project, app.store.database(), start, &TimeZone::system()))
    };
    let teller = web.clone();
    std::thread::Builder::new().spawn(move || teller.keep_telling(before))?;
    let clock = web.clone();
    std::thread::Builder::new().spawn(move || clock.keep_schedule())?;
    let watcher = web.clone();
    std::thread::Builder::new().spawn(move || watcher.keep_looking_for_files())?;
    let folder = web.clone();
    std::thread::Builder::new().spawn(move || folder.keep_folding())?;
    let keeper = web.clone();
    std::thread::Builder::new().spawn(move || keeper.keep_backups())?;
    // Each on a thread of its own: a network drive that hangs must not keep the other from being written.
    for (into, is_far) in [(web.backups.clone(), false), (second_backup, true)] {
        let Some(into) = into else { continue };
        let keeper = web.clone();
        std::thread::Builder::new().spawn(move || keeper.keep_points(&into, is_far, least_room))?;
    }
    let verifier = web.clone();
    std::thread::Builder::new().spawn(move || verifier.keep_verifying(verify))?;
    let forwarder = web.clone();
    std::thread::Builder::new().spawn(move || forwarder.keep_forwarding())?;
    let beater = web.clone();
    std::thread::Builder::new().spawn(move || beater.keep_beating())?;
    let measurer = web.clone();
    std::thread::Builder::new().spawn(move || measurer.keep_measuring())?;
    // By itself Rust lets 128 wait. With more at once, Linux 6.18 lost the first bytes of some requests.
    let _ = socket2::SockRef::from(listener).listen(WAITING);
    for number in 0..=usize::MAX {
        let Ok((stream, from)) = listener.accept() else { continue };
        // The system keeps others waiting meanwhile, which is better than sending them away.
        while !web.visitors.make_room() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Otherwise the end of an answer waits up to 40 ms for the other side.
        let _ = stream.set_nodelay(true);
        let (shared, visitor) = (web.clone(), web.visitors.enter(number, stream, from));
        let work = move || {
            let _here = shared.visitors.visit(number);
            if shared.visitors.wait(&visitor) {
                shared.converse(&visitor);
            }
        };
        if std::thread::Builder::new().spawn(work).is_err() {
            drop(web.visitors.visit(number));
        }
    }
    Ok(())
}

/// A run that is under way.
#[derive(Clone)]
struct Current {
    begin: i64,
    reason: String,
    user: String,
    progress: Arc<Progress>,
}

/// Takes it away at the end, also after a panic.
struct Shown<'a>(&'a Web);
impl Drop for Shown<'_> {
    fn drop(&mut self) {
        *self.0.current() = None;
    }
}

/// How many runs the page shows at most.
const MAX_RUNS: usize = 1000;
/// How many set-aside rows the page shows. The file has all that Excel can hold.
const ASIDE_SHOWN: usize = 200;

/// How many single rows the page shows. A file has more.
const DOCUMENTS_SHOWN: usize = 500;

const SPREADSHEET: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Model and data of a report, its state, and which rows somebody may see.
type Now = (Project, Database, String, Reach);
type Failure = (&'static str, String);

fn wrong(message: String) -> Failure {
    ("400 Bad Request", message)
}

/// What people are told about a damaged database.
fn damaged(why: &str) -> String {
    let why = why.replace("damaged database: ", "");
    format!("Die Datenbank ist beschädigt: {why}. Berichte, die das brauchen, zeigen einen Fehler, und neue Sicherungen scheitern. Starte JSSDB nicht neu, bevor du weißt, was zu tun ist. Das Handbuch sagt es unter Betreiben, 'Wenn etwas nicht geht'.")
}

fn forbidden(message: &str) -> Failure {
    ("403 Forbidden", message.into())
}

/// The same whether it does not exist or may not be seen.
fn hidden(what: &str, name: &str) -> Failure {
    forbidden(&format!("{what} '{name}' gibt es nicht, oder du hast keine Rechte dafür"))
}

/// Who sent a request.
struct Person {
    name: String,
    roles: Vec<String>,
    /// Empty while nobody signs in.
    token: String,
    /// Signed in with the account of the company.
    company: bool,
}

impl Web {
    fn app(&self) -> MutexGuard<'_, App> {
        self.app.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For who is going to change much. If very much was written since the folding of the log began, this waits for its
    /// end, because all of that stays in memory until then.
    fn app_with_room(&self) -> MutexGuard<'_, App> {
        loop {
            let app = self.app();
            if app.store.bytes_since_checkpoint() <= MAX_LOG {
                return app;
            }
            drop(app);
            drop(self.folding.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }

    /// Fold the log into the table files whenever it is long, until the program ends.
    fn keep_folding(&self) {
        // After a failure, the length from which on it is worth another try.
        let mut again = 0;
        loop {
            std::thread::sleep(LOOK_AT_LOG);
            // Whatever happens, the next time comes. A store that was interrupted while it changed over refuses to go on.
            let done = catch_unwind(AssertUnwindSafe(|| self.fold(again)));
            match done.unwrap_or_else(|_| Err("Absturz".into())) {
                Ok(false) => continue,
                Ok(true) => again = 0,
                Err(e) => {
                    again = self.app().store.log_bytes().saturating_mul(2);
                    eprintln!("Das Log ließ sich nicht in die Tabellen übernehmen: {e}. Gespeichert ist trotzdem alles");
                }
            }
            jssdb_hardware::give_back_memory();
        }
    }

    /// Fold the log if it is long, and has at least `from` bytes. Everybody goes on working while the files are written.
    fn fold(&self, from: u64) -> Result<bool, String> {
        self.fold_if(|store| store.log_bytes() >= from && is_log_long(store))
    }

    fn fold_if(&self, wanted: impl Fn(&Store) -> bool) -> Result<bool, String> {
        let _folding = self.folding.lock().unwrap_or_else(PoisonError::into_inner);
        let begun = {
            let mut app = self.app();
            let store = &mut app.store;
            if store.has_failed() || !wanted(store) {
                return Ok(false);
            }
            store.begin_checkpoint()
        };
        let Some(mut c) = begun.map_err(|e| e.to_string())? else { return Ok(false) };
        c.write().and_then(|()| self.app().store.finish_checkpoint(c)).map(|()| true).map_err(|e| e.to_string())
    }

    /// The same with the sums of a planning at hand. Nobody has to wait while they are computed.
    fn app_with(&self, planning: &str) -> MutexGuard<'_, App> {
        let missing = |app: &App| app.project.plannings.contains_key(planning) && app.known_actual(planning).is_none();
        // Runs that follow each other closely must not make this go on for ever.
        for _ in 0..3 {
            if !missing(&self.app()) {
                break;
            }
            let _alone = self.summing.lock().unwrap_or_else(PoisonError::into_inner);
            let (project, db, runs) = {
                let app = self.app();
                if !missing(&app) {
                    break;
                }
                (app.project.clone(), app.store.database().clone(), app.runs)
            };
            // Whoever needs it will compute it again and tell what is wrong.
            let Ok(new) = actual(&project, planning, &db) else { break };
            let mut app = self.app();
            if app.runs == runs {
                app.actuals.insert(planning.into(), Arc::new(new));
            }
        }
        self.app()
    }

    /// Give back columns that were read from files, if they take more than `cache` bytes.
    fn trim(&self) {
        // While somebody else works with the tables, the next request can do it.
        if let Ok(mut app) = self.app.try_lock() {
            app.store.release(self.cache);
        }
    }

    fn current(&self) -> MutexGuard<'_, Option<Current>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Let others see the run until what is returned goes away.
    fn show(&self, begin: i64, reason: &str, user: &str) -> (Arc<Progress>, Shown<'_>) {
        let progress = Arc::new(Progress::default());
        *self.current() = Some(Current { begin, reason: reason.into(), user: user.into(), progress: progress.clone() });
        (progress, Shown(self))
    }

    fn cookie(&self) -> String {
        // Cookies do not tell ports apart. With this beginning, browsers take none that another server of the same domain has set.
        format!("{}jssdb_{}", if self.tls.is_some() { "__Host-" } else { "" }, self.addr.port())
    }

    /// Where a request comes from, for counting wrong passwords.
    fn from<'a>(&self, r: &'a Request) -> From<'a> {
        let address = r.visitor.as_ref().map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |v| v.address);
        From { address, devices: r.cookie(&self.device_cookie()).unwrap_or("") }
    }

    fn device_cookie(&self) -> String {
        format!("{}_geraet", self.cookie())
    }

    /// How the company signs in now. A change of the file is written down before it counts.
    fn company(&self) -> Result<Option<Company>, String> {
        let company = Company::read(&self.root)?;
        protocol::settings(&self.root, company::FILE, &self.user)?;
        Ok(company)
    }

    fn person(&self, r: &Request) -> Result<Person, Failure> {
        let person = self.find_person(r)?;
        if let Some(v) = &r.visitor {
            v.is_known();
        }
        Ok(person)
    }

    fn find_person(&self, r: &Request) -> Result<Person, Failure> {
        let users = self.users.read().map_err(broken)?;
        let users = match users {
            None if !self.closed.load(Ordering::Relaxed) => {
                return Ok(Person { name: self.user.clone(), roles: vec![EVERYTHING.into()], token: String::new(), company: false });
            }
            None => return Err(("401 Unauthorized", "bitte melde dich an".into())),
            Some(users) => {
                self.closed.store(true, Ordering::Relaxed);
                users
            }
        };
        let token = r.cookie(&self.cookie()).unwrap_or("");
        let who = self.sessions.who(&users, || self.company(), token).map_err(broken)?;
        let (name, roles) = who.ok_or(("401 Unauthorized", "bitte melde dich an".to_string()))?;
        Ok(Person { name, roles, token: token.into(), company: self.sessions.is_company(token) })
    }

    fn mask(&self, name: &str, version: &str, person: &Person) -> Result<String, Failure> {
        let mut app = self.app_with(name);
        let reach = planning_reach(&app.project, name, person, app.store.database())?;
        let change = Rights::of(&app.project, &person.roles, &person.name, app.store.database()).change(&app.project, name);
        let actual = app.actual(name).map_err(wrong)?;
        let (p, db) = (app.project.clone(), app.store.database().clone());
        let state = planning_state(&app, name, person);
        let undo = app.undo.get(&[name, version, &person.name].map(String::from)).is_some_and(|l| !l.is_empty());
        drop(app);
        let m = mask_of(&p, name, version, &actual, (&reach, &change), &db).map_err(wrong)?;
        let plan = &p.plannings[name];
        let locks = Locks::read(name, plan, version, &db);
        let columns = list(m.across.iter().map(|v| (m.column.is_some() && locks.value(v)).to_string()));
        let said = |s: &Said, what: String| list([what, text(&s.text), text(&s.user), text(&show_time(s.time))]);
        let comments = list(comments_in(name, base(version), &m, &db).iter().map(|c| said(c, c.what.clone())));
        let approval = if plan.approval.is_some() {
            let history = history(name, plan, base(version), &db);
            let who = reviewer(&p, name, person, &db);
            let may = Step::ALL.iter().filter(|(_, s)| refusal(plan, &history, *s, &who).is_none()).map(|(n, _)| text(n));
            format!("{{\"moeglich\":{},\"verlauf\":{}}}", list(may), list(history.iter().map(|s| said(s, text(&s.what)))))
        } else {
            "null".into()
        };
        let fixed = list(m.across.iter().map(|v| (m.column.is_some() && locks.fixed(v)).to_string()));
        Ok(format!(
            "{{\"zustand\":\"{state}\",\"kommentare\":{comments},\"freigabe\":{approval},\"gesperrt\":{},\"vollstaendig\":{},\"spalten_fest\":{fixed},\"spalten_gesperrt\":{columns},\"sperren\":{},\"rueckgaengig\":{undo},{}",
            locks.whole, m.complete, Rights::of(&p, &person.roles, &person.name, &db).lock(&p, name), &mask_json(&p, &plan.view.0, &m)[1..]
        ))
    }

    /// The answer to something that changed a planning.
    fn changed(&self, message: &str, name: &str, version: &str, person: &Person) -> Result<String, Failure> {
        Ok(format!("{{\"meldung\":{},\"maske\":{}}}", text(message), self.mask(name, version, person)?))
    }

    /// A backup right after the start if the last one is a day old, then every day.
    fn keep_backups(&self) {
        let Some(into) = &self.backups else { return };
        let root = self.app().project.root.clone();
        loop {
            let last = self.backup().clone();
            let due = match last {
                Some((at, Err(_))) => at + BACKUP_AGAIN,
                Some((at, Ok(()))) => at + BACKUP_EVERY,
                None => {
                    let last = backups(&root, into).ok().and_then(|all| made(all.last()?));
                    if let Some(at) = last {
                        *self.backup() = Some((at, Ok(())));
                        self.watch.before(BACKUP, at);
                        // If the next one is due, only that will tell whether backups work.
                        if at + BACKUP_EVERY > now() {
                            self.watch.fine(BACKUP, at);
                        }
                    }
                    last.map_or(0, |at| at + BACKUP_EVERY)
                }
            };
            if due <= now() {
                // Not during a run, which may have read another model than the one in the files.
                let alone = self.running.lock().unwrap_or_else(PoisonError::into_inner);
                let at = now();
                let db = self.app().store.database().clone();
                let done = back_up(&root, &db, into).and_then(|_| forget_old(&root, into));
                drop(alone);
                match &done {
                    Ok(()) => self.watch.fine(BACKUP, at),
                    Err(e) => {
                        eprintln!("Sicherung fehlgeschlagen: {e}");
                        self.watch.wrong(BACKUP, format!("Die tägliche Sicherung ist fehlgeschlagen: {e}. Sie wird jede Stunde noch einmal versucht."));
                    }
                }
                *self.backup() = Some((at, done));
            }
            std::thread::sleep(TICK);
        }
    }

    /// Save every few minutes what has changed.
    fn keep_points(&self, into: &Path, is_far: bool, least: Option<u64>) {
        let root = self.app().project.root.clone();
        let begin_anew = || if is_far { Target::far(&root, into, self.backups.as_deref()) } else { Target::new(&root, into) };
        let mut target = begin_anew();
        let (check, what) = if is_far { (SECOND_BACKUP, "Die zweite Sicherung") } else { (POINTS, "Die laufende Sicherung") };
        // Not measured with the other disks, because asking a network drive can hang for ever.
        let room = [Folder { check: DISK_SECOND, with: "der zweiten Sicherung", path: into.into(), full: watch::FULL_BACKUPS, least }];
        let mut failures = 0;
        loop {
            let (begin, at) = (Instant::now(), now());
            let done = catch_unwind(AssertUnwindSafe(|| {
                // Also during a run: that may take long, and people go on planning.
                target.save(&mut |has| self.app().store.snapshot(has).map_err(failed_store))
            }));
            let done = done.unwrap_or_else(|_| {
                target = begin_anew();
                Err("Absturz".into())
            });
            let (is_saved, problem) = match done {
                Ok(s) => (true, s.problem),
                Err(e) => (false, Some(e)),
            };
            failures = if is_saved { 0 } else { failures + 1 };
            match &problem {
                None => self.watch.fine(check, at),
                Some(e) => {
                    eprintln!("{what}: {e}");
                    if is_saved {
                        self.watch.wrong(check, format!("{what} hat Schäden gefunden: {e}."));
                    } else if failures >= POINT_FAILURES {
                        self.watch.wrong(check, format!("{what} ist {failures} Mal nacheinander fehlgeschlagen: {e}. Sie wird jede Minute noch einmal versucht."));
                    }
                }
            }
            if is_far && is_saved {
                self.watch.measure(&room);
            }
            let mut points = self.points.lock().unwrap_or_else(PoisonError::into_inner);
            let last = points[usize::from(is_far)].as_ref().map_or(0, |p| p.0);
            points[usize::from(is_far)] = Some((if is_saved { at } else { last }, problem.map_or(Ok(()), Err)));
            drop(points);
            let wait = if is_saved { POINT_EVERY } else { POINT_AGAIN };
            std::thread::sleep(wait.saturating_sub(begin.elapsed()).max(Duration::from_secs(1)));
        }
    }

    fn backup(&self) -> MutexGuard<'_, Tried> {
        self.backup.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For the page: until when everything is saved, or what went wrong. Only for those who may load.
    fn backup_json(&self) -> String {
        let daily = self.backup().clone();
        let [near, far] = self.points.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let latest = [&daily, &near].into_iter().flatten().filter(|(_, done)| done.is_ok()).map(|(at, _)| *at).max();
        let all = [("", daily), ("", near), ("zweites Ziel: ", far.clone())];
        let wrong: Vec<String> = all.into_iter().filter_map(|(what, b)| Some(format!("{what}{}", b?.1.err()?))).collect();
        // What only one of two computers has is not as safe as somebody thinks who set up two.
        let at = match far {
            Some((at, _)) if latest.is_some() => latest.min(Some(at)),
            Some((at, _)) => Some(at),
            None => latest,
        };
        if at.is_none() && wrong.is_empty() {
            return "null".into();
        }
        list([text(&show_time(at.unwrap_or(0))), text(&wrong.join(" · "))])
    }

    /// Read all table files and compare their checksums, right after the start and then every day. `first` does so with
    /// those that were not read completely when the database was opened.
    fn keep_verifying(&self, first: impl FnOnce(&dyn Fn() -> bool) -> Vec<jssdb_persist::Error>) {
        // Between the pieces, so that reports get most of what the disk can do.
        let pause = || {
            std::thread::sleep(Duration::from_millis(5));
            false
        };
        let mut found: Vec<String> = first(&pause).iter().map(ToString::to_string).collect();
        loop {
            if found.is_empty() {
                self.watch.fine(DATABASE, now());
            } else {
                found.iter().for_each(|e| eprintln!("Die Datenbank ist beschädigt: {e}. Siehe 'jssdb check'"));
                self.watch.wrong(DATABASE, damaged(&found.join("; ")));
            }
            let done = Instant::now();
            // Reports can come upon damage meanwhile.
            while done.elapsed() < if self.watch.is_wrong(DATABASE) { VERIFY_AGAIN } else { VERIFY_EVERY } {
                std::thread::sleep(TICK);
            }
            found.clear();
            let mut last = String::new();
            loop {
                // Only one file is open at a time, and nobody waits while it is read.
                let next = self.app().store.verifier_after(&last);
                let Some((name, verify)) = next else { break };
                found.extend(verify(&pause).err().map(|e| e.to_string()));
                last = name;
            }
        }
    }

    /// Pass the protocol on to another system, if there is one.
    fn keep_forwarding(&self) {
        let mut sender = forward::Sender::new(&self.root);
        // Where to, and since when nothing arrives there.
        let (mut to, mut failing): (Option<Goal>, Option<i64>) = (None, None);
        loop {
            let goal = Goal::read(&self.root);
            let now_to = goal.as_ref().ok().cloned().flatten();
            if now_to != to || goal.is_err() && failing.is_none() {
                self.watch.forget(PROTOCOL);
                if now_to.is_some() || goal.is_err() {
                    self.watch.expect(PROTOCOL, PROTOCOL_LATE);
                }
                (to, failing) = (now_to, None);
            }
            let done = goal.and_then(|goal| {
                let Some(goal) = goal else { return Ok(()) };
                let db = self.app().store.database().clone();
                let sent = catch_unwind(AssertUnwindSafe(|| load_own(&db).and_then(|()| sender.send(&goal, &db))));
                sent.unwrap_or_else(|_| Err("Absturz".into())).map(drop)
            });
            match done {
                Ok(()) => {
                    failing = None;
                    self.watch.fine(PROTOCOL, now());
                }
                Err(e) => {
                    if failing.is_none() {
                        eprintln!("Weitergabe des Protokolls: {e}");
                    }
                    let since = *failing.get_or_insert(now());
                    if since + PROTOCOL_LATE < now() {
                        self.watch.wrong(PROTOCOL, format!("Seit {} nimmt das andere System keine Zeilen des Protokolls an: {e}. Sie bleiben hier und gehen hinaus, sobald es wieder geht.", show_time(since)));
                    }
                }
            }
            std::thread::sleep(if failing.is_some() { 6 * TICK } else { TICK });
        }
    }

    /// Show that somebody can work with the tables. While a thread keeps them for itself this waits, and `/health` says so.
    fn keep_beating(&self) {
        let mut before = false;
        loop {
            let failed = self.app().store.has_failed();
            self.watch.beat();
            // The next write often takes it back.
            if failed && before {
                self.watch.report(WRITING, Some("Zuletzt ließ sich nichts speichern, vermutlich ist die Festplatte voll. Was vorher bestätigt wurde, ist gespeichert.".into()));
            } else if !failed {
                self.watch.report(WRITING, None);
            }
            before = failed;
            std::thread::sleep(TICK);
        }
    }

    /// Look at the disks and the certificate.
    fn keep_measuring(&self) {
        loop {
            if let Some(v) = self.tls.as_ref().and_then(Tls::validity) {
                self.watch.certificate(&v, now());
            }
            // Last, because the disk of another machine can keep this waiting for ever.
            self.watch.measure(&self.folders);
            std::thread::sleep(TICK);
        }
    }

    /// Only whether all is well. What is wrong is for those who may see the numbers.
    fn health(&self, r: &Request) -> Response {
        let now = now();
        let hangs = self.watch.hangs(now);
        let state = if r.path == ALIVE && !hangs { Health::Fine } else { self.watch.health(now) };
        let mut body = format!("{{\"status\":{}", text(state.name()));
        // Who somebody is can only be told with the tables at hand.
        if r.path != ALIVE && !hangs && self.may_measure(r).is_ok() {
            body += &format!(",\"probleme\":{}", list(self.watch.all(now).iter().map(|t| text(&t.text))));
        }
        let status = if state == Health::Broken { "503 Service Unavailable" } else { "200 OK" };
        Response { status, kind: "application/json", body: (body + "}\n").into_bytes(), cookie: None, headers: String::new() }
    }

    /// Programs bring a secret, people need the right to load. Without users everybody here may.
    fn may_measure(&self, r: &Request) -> Result<(), Failure> {
        if metrics::Secret::of(&self.root).opens(r.header("authorization")) {
            // Whoever watches the platform must get through most of all when strangers take all places.
            r.visitor.iter().for_each(|v| v.is_known());
            return Ok(());
        }
        let person = self.person(r)?;
        if self.may(&person, |r| r.load()) { Ok(()) } else { Err(forbidden("die Messwerte sieht nur, wer Daten laden darf")) }
    }

    fn metrics(&self) -> Result<String, Failure> {
        let (project, db, log_bytes) = {
            let app = self.app();
            load_own(app.store.database()).map_err(|e| ("500 Internal Server Error", e))?;
            (app.project.clone(), app.store.database().clone(), app.store.log_bytes())
        };
        let until = self.tls.as_ref().and_then(Tls::validity).map(|v| v.until);
        let unreached = self.told().iter().filter(|t| !t.2.is_empty()).count();
        let m = metrics::Measured { watch: &self.watch, project: &project, db: &db, log_bytes, start: self.start, connections: self.visitors.count(), until, unreached };
        metrics::page(&m).map_err(|e| ("500 Internal Server Error", e))
    }

    /// Everything that is wrong with the data, as the log tells. `None` if it cannot be read.
    fn data_troubles(&self, missed: Option<i64>) -> Option<Vec<crate::notify::Trouble>> {
        let busy = self.current().as_ref().map(|c| c.begin);
        let current = self.current().as_ref().filter(|c| is_whole(&c.reason)).map(|c| c.begin);
        let (p, db, unwritten) = {
            let app = self.app();
            if let Err(e) = load_own(app.store.database()) {
                self.watch.wrong(DATABASE, damaged(&e));
                return None;
            }
            (app.project.clone(), app.store.database().clone(), app.unwritten.clone())
        };
        Some(troubles(&p, &db, &Situation { now: now(), start: self.start, running: current, busy, missed, unwritten }, &TimeZone::system()))
    }

    /// Tell people when something is wrong.
    fn keep_telling(&self, missed: Option<i64>) {
        let root = self.app().project.root.clone();
        let mut sender = Sender::default();
        let mut said = String::new();
        loop {
            // Whatever crashes here, people have to be told about everything else.
            let data = catch_unwind(AssertUnwindSafe(|| self.data_troubles(missed))).ok().flatten();
            let known = data.is_some();
            self.watch.set_data(data.iter().flatten().cloned().collect());
            let done = Ways::of(&root).read().and_then(|all| {
                let unknown = self.watch.unknown();
                let mut found = self.watch.troubles(now());
                found.extend(data.into_iter().flatten());
                let unsure = |key: &str| if watch::is_own(key) { unknown.contains(&key) } else { !known };
                let done = sender.tell(&root, &all, &found, &unsure, now());
                *self.told() = all.iter().map(|(n, w)| (n.clone(), w.show(), sender.failed.get(n).cloned().unwrap_or_default())).collect();
                done
            });
            let problem = done.err().unwrap_or_default();
            if problem != said && !problem.is_empty() {
                eprintln!("Nachrichten: {problem}");
            }
            said = problem;
            self.uploads.forget_old();
            std::thread::sleep(TICK);
        }
    }

    fn told(&self) -> MutexGuard<'_, Vec<(String, String, String)>> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// On a thread of its own, because a network drive that hangs must not keep other runs from starting.
    fn keep_looking_for_files(&self) {
        loop {
            let p = self.app().project.clone();
            if p.schedules().any(|(_, s)| s.file.is_some()) {
                self.arrivals.look(&p, now);
            }
            std::thread::sleep(TICK);
        }
    }

    /// Runs that were due while the platform was not running start right away.
    fn keep_schedule(&self) {
        // Runs that could not be written down. The log does not know that they were tried, and after the next one nobody else does.
        let mut lost: HashMap<String, Past> = HashMap::new();
        let mut held = Held::default();
        // Read again only after runs.
        let mut log: (Vec<u64>, Vec<Past>) = Default::default();
        // When the last look for new rows ended.
        let mut looked = 0;
        let mut listeners = Listeners::default();
        loop {
            let (p, db, unwritten) = {
                let app = self.app();
                (app.project.clone(), app.store.database().clone(), app.unwritten.clone())
            };
            // One of each area and of everything is enough, because the last one counts.
            lost.extend(unwritten.filter(|l| is_whole(&l.reason) || crate::runs::area(&l.reason).is_some()).map(|l| (crate::runs::area(&l.reason).unwrap_or("").to_string(), l)));
            // Without the log nobody knows what was missed.
            let state = db.table(RUNS).filter(|_| load_own(&db).is_ok()).map_or(Vec::new(), |t| t.columns().iter().map(|c| **c.identity()).collect());
            if state.is_empty() || state != log.0 {
                log = (state.clone(), if state.is_empty() { Vec::new() } else { past(&db).collect() });
            }
            drop(db);
            let every = p.schedule.as_ref().and_then(|s| s.quick);
            listeners.follow(&p.root, &p.streams());
            let all;
            let runs = if lost.is_empty() {
                &log.1
            } else {
                all = with_unwritten(log.1.iter().cloned(), lost.values().cloned());
                &all
            };
            let due = held.next(&Moment { p: &p, log: runs, now: now(), start: self.start, files: &self.arrivals, zone: &TimeZone::system() });
            // Errors are in the log and on the page.
            if let Some(due) = due {
                let _ = self.run(&due.reason, &self.user, due.load());
            } else if every.is_some_and(|(s, _)| looked + i64::from(s) * 1_000_000 <= now()) {
                let _ = self.look_for_rows();
                looked = now();
            }
            std::thread::sleep(if every.is_some() { TICK / 5 } else { TICK });
        }
    }

    /// Read the model again and load. People go on working meanwhile, except while it is stored.
    fn run(&self, why: &str, user: &str, load: Load) -> Result<Vec<String>, String> {
        let reason = &reason(why, load);
        let _alone = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let root = self.app().project.root.clone();
        let begin = now();
        let (progress, _shown) = self.show(begin, reason, user);
        self.run_model(&Run { begin, reason, user, progress: &progress }, load, || {
            // In here, so that a run that fails because of it is in the list. Nobody looks at what a schedule answers.
            self.finish_deletion(user)?;
            let files = protocol::model_files(&root);
            Ok((crate::command::read(&root)?, files))
        })
    }

    /// Load only new rows from databases, with the model that is in force.
    fn look_for_rows(&self) -> Result<(), String> {
        let _alone = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let run = Run { begin: now(), reason: QUICK, user: &self.user, progress: &Progress::default() };
        let done = (|| {
            loop {
                let (project, db) = {
                    let app = self.app();
                    (app.project.clone(), app.store.database().clone())
                };
                let changes = compute(&project, &db, Load::Quick, run.progress)?;
                drop(db);
                let nothing = changes.iter().all(Change::is_nothing);
                let mut app = self.app_with_room();
                let storing = self.watch.storing();
                if run.finish(changes, &mut app.store)?.is_some() {
                    drop(storing);
                    app.worked(&run);
                    if !nothing {
                        app.renew();
                    }
                    return Ok(nothing);
                }
            }
        })();
        if !matches!(done, Ok(true)) {
            jssdb_hardware::give_back_memory();
        }
        done.map(drop).inspect_err(|e: &String| self.app().failed(&run, e))
    }

    /// The caller holds `running`.
    fn run_model(&self, run: &Run, load: Load, model: impl FnOnce() -> Result<(Project, ship::Files), String>) -> Result<Vec<String>, String> {
        let done = (|| {
            let (project, files) = model()?;
            self.arrivals.look(&project, || run.begin);
            loop {
                let db = self.app().store.database().clone();
                let changes = compute(&project, &db, load, run.progress)?;
                drop(db);
                let mut warnings: Vec<String> = changes.iter().flat_map(|c| c.warnings.clone()).collect();
                let mut app = self.app_with_room();
                let storing = self.watch.storing();
                if run.finish(changes, &mut app.store)?.is_some() {
                    drop(storing);
                    app.worked(run);
                    app.renew();
                    app.print = print(&project, self.start);
                    // What somebody can take back is listed by `Merkmale`.
                    let traits = |p: &Project, n: &str| p.plannings.get(n).map(|p| p.traits.iter().map(|t| t.0.clone()).collect::<Vec<_>>());
                    let old = std::mem::take(&mut app.undo);
                    app.undo = old.into_iter().filter(|(k, _)| traits(&app.project, &k[0]) == traits(&project, &k[0])).collect();
                    app.project = project;
                    let root = app.project.root.clone();
                    drop(app);
                    if let Err(e) = protocol::model(&root, &files, run.user, run.reason) {
                        warnings.push(format!("das Protokoll ließ sich nicht schreiben: {e}"));
                    }
                    return Ok(warnings);
                }
            }
        })();
        jssdb_hardware::give_back_memory();
        done.inspect_err(|e: &String| self.app().failed(run, e))
    }

    /// Check a sent model and say what it would change. With the fingerprint from that answer it
    /// takes the place of the present one, after a backup.
    fn ship(&self, r: &Request, user: &str) -> Result<String, String> {
        let ids: Vec<&str> = r.values.iter().filter(|(n, _)| n == "lieferung").map(|(_, v)| v.as_str()).collect();
        let done = ids.iter().map(|id| self.uploads.get(user, id)).collect::<Result<Vec<_>, _>>().and_then(|files| self.ship_with(r, user, &files));
        ids.iter().for_each(|id| self.uploads.discard(user, id));
        done
    }

    /// The same with files for tables of that model.
    fn ship_with(&self, r: &Request, user: &str, brought: &[Sent]) -> Result<String, String> {
        let mut sent = Vec::new();
        for (n, v) in &r.values {
            match (n.as_str(), sent.last_mut()) {
                ("datei", _) => sent.push((v.clone(), String::new())),
                ("inhalt", Some((_, text))) => text.clone_from(v),
                _ => {}
            }
        }
        let mut new = ship::received(sent)?;
        let _alone = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        self.finish_deletion(&self.user)?;
        let root = self.app().project.root.clone();
        let old = ship::files(&root)?;
        let stage = ship::stage(&root);
        let area = r.value("bereich");
        let transport = Transport::of(&root);
        // Judged by what was sent, because the rest of it is here already.
        let admit = |sent: &Project, files: &ship::Files| transport.admit(area, (sent, files), (&self.app().project, &old), r.value("freigabe"));
        let mut entry = None;
        if let Some(area) = area {
            let sent = ship::write_new(&stage, &new).and_then(|()| Project::read(&stage).map_err(|e| e.to_string()));
            let _ = std::fs::remove_dir_all(&stage);
            let sent = sent?.0;
            entry = Some(admit(&sent, &new)?);
            new = crate::area::replaced(area, (&self.app().project, &old), (&sent, &new))?;
        }
        let staged = ship::write_new(&stage, &new).and_then(|()| crate::command::read(&stage));
        let _ = std::fs::remove_dir_all(&stage);
        let staged = staged.map_err(|e| area.map_or(e.clone(), |a| format!(
            "der Bereich '{a}' passt nicht zu dem, was auf dem Server ist. Geändert ist nichts. Fehlt etwas Gemeinsames, dann liefere es zuerst aus, mit \
             --bereich {}\n{e}", crate::area::SHARED)));
        // Deliveries are where they always are.
        let mut project = Project { root: root.clone(), ..staged? };
        if project.tables.is_empty() {
            return Err("das Modell enthält keine Tabellen".into());
        }
        let entry = entry.map_or_else(|| admit(&project, &new), Ok)?;
        let db = self.app().store.database().clone();
        load_own(&db)?;
        let mut more = String::new();
        for sent in brought {
            let replaced = upload::bring(&mut project, &db, sent)?.map_or(String::new(), |n| format!(", ersetzt die Datei dort mit {}", upload::show_size(n)));
            more.push_str(&format!("  {}: {}{replaced}\n", sent.target, upload::show_size(sent.size)));
        }
        if !more.is_empty() {
            more.insert_str(0, "Lieferungen:\n");
        }
        let missing: Vec<&str> = project.tables.iter().filter(|(n, t)| {
            upload::takes(t) && db.table(n).is_none() && project.deliveries(&t.file).is_ok_and(|f| f.is_empty())
        }).map(|(_, t)| t.file.as_str()).collect();
        // Somebody else, such as root, may have put them there.
        let folders: BTreeSet<&str> = project.tables.values().filter(|t| upload::takes(t)).filter_map(|t| t.file.rsplit_once('/')).map(|f| f.0).collect();
        let closed = |f: &&str| std::fs::read_dir(root.join(f)).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        if let Some(folder) = folders.into_iter().find(closed) {
            return Err(format!("auf dem Server darf JSSDB den Ordner {} nicht lesen. Er muss dem Konto gehören, unter dem JSSDB dort läuft", root.join(folder).display()));
        }
        if !missing.is_empty() {
            return Err(format!("auf dem Server fehlen noch Lieferungen, denn sie werden nicht von selbst mitgeschickt: {}. Schick die Dateien mit, jede mit --lieferung DATEI, oder lege sie dort in den Ordner {}",
                missing.join(", "), root.display()));
        }
        let changes = preview(&project, &db, Load::All)?;
        let mut text = format!("Dateien:\n{}{more}Daten:\n", ship::differences(&old, &new)).into_bytes();
        crate::command::show(&changes, &mut text)?;
        text.extend(crate::impact::report((&self.app().project, &old), (&project, &new)).into_bytes());
        drop(changes);
        let text = String::from_utf8_lossy(&text).into_owned();
        let mut print = ship::fingerprint(&old, &new);
        if !brought.is_empty() {
            let sums = brought.iter().map(|s| file_sum(&s.path).map(|sum| format!("{} {sum}", s.target))).collect::<Result<Vec<_>, _>>()?;
            print = checksum(format!("{print} {sums:?}").as_bytes())[..16].into();
        }
        let Some(agreed) = r.value("zustimmung") else {
            let last = crate::runs::last_shipped(&self.app().store.database().clone());
            let last = last.map_or(String::new(), |l| format!("Auf dem Server läuft Stand {}, ausgeliefert von {} am {}.\n", l.0, l.1.user, show_time(l.1.begin)));
            let present = if r.value("vorhanden").is_some() { ship::present(&old, &new) } else { String::new() };
            let end = match &entry {
                Entrance::Free => format!("Zum Ausliefern denselben Befehl mit: --ja {print}"),
                Entrance::Admitted(a) => format!("{}\nZum Ausliefern denselben Befehl mit: --ja {print}", a.text),
                Entrance::Refused(why) => format!("{why}\nOhne Freigabe ist das nur eine Vorschau."),
            };
            return Ok(format!("Noch ist nichts geändert.\n{last}{text}{end}{present}"));
        };
        let admitted = match entry {
            Entrance::Free => None,
            Entrance::Admitted(a) => Some(a),
            Entrance::Refused(why) => return Err(why),
        };
        if agreed != print {
            return Err("seit der Vorschau hat sich das Modell hier oder auf dem Server geändert, oder eine der Dateien. Sieh dir die Vorschau noch einmal an".into());
        }
        let into = self.backups.as_ref().ok_or("der Server muss mit --sicherungen laufen, damit es einen Weg zurück gibt")?;
        let backup = back_up(&root, &db, into)?;
        drop(db);
        let version: String = r.value("version").unwrap_or("").chars().filter(char::is_ascii_alphanumeric).take(40).collect();
        let before = self.app().project.clone();
        admitted.as_ref().map_or(Ok(()), |a| transport.enter(user, &version, a))?;
        let (begin, reason) = (now(), format!("{}{version}", crate::runs::SHIPPED));
        let (progress, _shown) = self.show(begin, &reason, user);
        let run = Run { begin, reason: &reason, user, progress: &progress };
        let done = ship::replace(&root, &new).and_then(|()| {
            project.brought.clear();
            self.with_files(&root, brought, user, || self.run_model(&run, Load::All, || Ok((project, new.clone()))))
        });
        if let Err(e) = done {
            ship::undo(&root).map_err(|u| format!("{e}\nDas alte Modell ließ sich nicht zurückholen: {u}\nDie Sicherung davor: {}", backup.display()))?;
            return Err(format!("{e}\nEs gilt weiter das alte Modell."));
        }
        // The new model is in force by now, whatever happens to the old files.
        let mut warning = ship::keep(&root).err().map_or(String::new(), |e| {
            format!("Achtung: Das alte Modell ließ sich nicht wegräumen ({e}). Lösche im Projekt auf dem Server den Ordner .alt, \
                     sonst kommt es beim nächsten Start zurück.\n")
        });
        let now = self.app().project.clone();
        let db = self.app().store.database().clone();
        // Without the one that has just ended.
        let shipped: Vec<(i64, String)> = crate::runs::past(&db).filter(|l| l.begin != begin && l.result != crate::runs::FAILED && l.reason.starts_with(crate::runs::SHIPPED)).map(|l| (l.end, l.user)).collect();
        drop(db);
        if let Err(e) = transport.entered((user, &version, area), (&before, &old), (&now, &new), admitted.as_ref(), &shipped) {
            warning.push_str(&format!("Achtung: Für den Transportweg ließ sich die Auslieferung nicht festhalten ({e}). Liefere den Stand noch einmal aus, bevor ihn jemand freigibt.\n"));
        }
        Ok(format!("Ausgeliefert.\n{text}{warning}Die Sicherung davor: {}", backup.display()))
    }

    /// Show the running model to those who may release it, and release it with their agreement.
    fn release(&self, r: &Request, person: &Person) -> Result<String, Failure> {
        let (p, _) = self.now();
        let transport = Transport::of(&p.root);
        if person.token.is_empty() || !transport.may_release(&person.name) && !self.may(person, |r| matches!(r, Rights::Everything)) {
            return Err(forbidden("Freigaben sieht nur, wer freigeben darf oder die Rolle 'alles' hat"));
        }
        let agreed = r.value("zustimmung");
        // Nobody ships in between. Looking at it does not wait for a run.
        let _alone = agreed.map(|_| self.running.lock().unwrap_or_else(PoisonError::into_inner));
        ship::whole(&p.root).map_err(|_| wrong("gerade wird ein Stand ausgeliefert. Versuch es gleich noch einmal".into()))?;
        let (p, _) = self.now();
        let files = ship::files(&p.root).map_err(wrong)?;
        let found = transport.release(&person.name, r.value("bereich").filter(|b| !b.is_empty()), (&p, &files), agreed).map_err(wrong)?;
        Ok(found.to_string())
    }

    /// Tables that somebody may send files for. Without users this would let every program here do it.
    fn uploadable(&self, person: &Person, p: &Project, db: &Database) -> Vec<String> {
        if person.token.is_empty() {
            return Vec::new();
        }
        let rights = Rights::of(p, &person.roles, &person.name, db);
        p.tables.iter().filter(|(n, t)| upload::takes(t) && rights.upload(n)).map(|(n, _)| n.clone()).collect()
    }

    /// Which files somebody can send, and what is there.
    fn deliveries(&self, person: &Person) -> Result<String, Failure> {
        let state = text(&uploads_state(&self.app(), person));
        let (p, db) = self.now();
        let fresh = fresh(&p, &db).map_err(wrong)?;
        let one = |n: &String| {
            let (t, f) = (&p.tables[n], fresh.iter().find(|f| f.table == *n));
            let changed = f.and_then(|f| f.changed.as_ref()).map_or("null".into(), |s| text(&show_time(s.end())));
            format!("{{\"tabelle\":{},\"ueber\":{},\"datei\":{},\"zeilen\":{},\"geaendert\":{changed}}}",
                text(n), text(&t.about), text(t.file.rsplit('/').next().unwrap_or("")), f.map_or(0, |f| f.rows))
        };
        Ok(format!("{{\"zustand\":{state},\"tabellen\":{}}}", list(self.uploadable(person, &p, &db).iter().map(one))))
    }

    /// The model that is in force, and the data.
    fn now(&self) -> (Project, Database) {
        let app = self.app();
        (app.project.clone(), app.store.database().clone())
    }

    /// Begin to take in a file, or take its next piece.
    fn receive(&self, r: &Request, person: &Person) -> Result<String, Failure> {
        if let Some(id) = r.value("lieferung") {
            let at = needed(r, "ab")?.parse().map_err(|_| wrong("'ab' ist keine Zahl".into()))?;
            return self.uploads.add(&person.name, id, at, &r.file).map(|n| format!("{{\"da\":{n}}}")).map_err(wrong);
        }
        let (p, db) = self.now();
        let size = needed(r, "groesse")?.parse().map_err(|_| wrong("'groesse' ist keine Zahl".into()))?;
        let may = self.uploadable(person, &p, &db);
        let target = match r.value("ziel") {
            // For a model that is not in force yet. It is known only later which table this is for.
            Some(target) => {
                if person.token.is_empty() || !self.may(person, |r| matches!(r, Rights::Everything)) {
                    return Err(forbidden("Dateien für ein neues Modell schickt nur, wer es ausliefern darf"));
                }
                upload::checked(target).map(|()| target.to_string())
            }
            None => {
                let table = needed(r, "tabelle")?;
                if !may.iter().any(|n| n == table) {
                    return Err(forbidden(&format!("die Tabelle '{table}' gibt es nicht, sie lädt keine Dateien, oder du hast keine Rechte, für sie etwas hochzuladen")));
                }
                upload::target(table, &p.tables[table].file, needed(r, "name")?)
            }
        };
        let id = self.uploads.begin(&person.name, &target.map_err(wrong)?, size).map_err(wrong)?;
        Ok(format!("{{\"lieferung\":{}}}", text(&id)))
    }

    /// Say what a file would change, or take it in if whoever sent it agrees to that.
    fn take(&self, r: &Request, person: &Person) -> Result<String, Failure> {
        let id = needed(r, "lieferung")?;
        if r.value("verwerfen").is_some() {
            self.uploads.discard(&person.name, id);
            return Ok("{}".into());
        }
        let sent = self.uploads.get(&person.name, id).map_err(wrong)?;
        let done = self.take_sent(&sent, r.value("zustimmung"), person);
        if done.is_err() || r.value("zustimmung").is_some() {
            self.uploads.discard(&person.name, id);
        }
        done
    }

    fn take_sent(&self, sent: &Sent, agreed: Option<&str>, person: &Person) -> Result<String, Failure> {
        let held = if agreed.is_some() { &self.running } else { &self.previewing };
        let _alone = held.lock().unwrap_or_else(PoisonError::into_inner);
        let (p, db) = self.now();
        load_own(&db).map_err(wrong)?;
        let (may, readers) = (self.uploadable(person, &p, &db), upload::readers(&p, &sent.target));
        if let Some(n) = readers.iter().find(|n| !may.contains(n)) {
            return Err(forbidden(&format!("diese Datei liest auch '{n}', und dafür hast du keine Rechte")));
        }
        let mut with = p.clone();
        let replaced = upload::bring(&mut with, &db, sent).map_err(wrong)?;
        let sum = file_sum(&sent.path).map_err(wrong)?;
        // The same file for the same model in the same place.
        let print = checksum(format!("{} {sum} {replaced:?} {p:?}", sent.target).as_bytes())[..16].to_string();
        let Some(agreed) = agreed else {
            let changes = preview(&with, &db, Load::Only(&readers)).map_err(wrong)?;
            let own: Vec<&Change> = changes.iter().filter(|c| readers.contains(&c.table)).collect();
            if own.iter().all(|c| c.is_nothing()) {
                let notes: Vec<_> = own.iter().flat_map(|c| std::iter::once(&c.note).chain(&c.warnings)).map(String::as_str).collect();
                return Err(wrong(format!("die Datei würde nichts ändern: {}", notes.join(". "))));
            }
            // What the platform remembers for itself says nothing to people.
            let seen = changes.iter().filter(|c| p.tables.contains_key(&c.table) && (!c.is_nothing() || !c.warnings.is_empty()));
            let one = |c: &Change| list([text(&c.table), c.before.map_or("null".into(), |n| n.to_string()), c.after.to_string(), text(&c.note), list(c.warnings.iter().map(|w| text(w)))]);
            return Ok(format!("{{\"stand\":{},\"datei\":{},\"groesse\":{},\"ersetzt\":{},\"tabellen\":{}}}", text(&print), text(&sent.target),
                text(&upload::show_size(sent.size)), replaced.map_or("null".into(), |n| text(&upload::show_size(n))), list(seen.map(one))));
        };
        if agreed != print {
            return Err(("409 Conflict", "seit der Vorschau hat sich die Datei oder das Modell geändert. Sieh dir die Vorschau noch einmal an".into()));
        }
        drop((with, db));
        let reason = reason("Hochgeladen", Load::Only(&readers));
        let (begin, root) = (now(), p.root.clone());
        let (progress, _shown) = self.show(begin, &reason, &person.name);
        let run = Run { begin, reason: &reason, user: &person.name, progress: &progress };
        let files = protocol::last_model(&root).unwrap_or_else(|| protocol::model_files(&root));
        let warnings = self.with_files(&root, std::slice::from_ref(sent), &person.name, || {
            self.run_model(&run, Load::Only(&readers), || Ok((p, files)))
        }).map_err(wrong)?;
        Ok(format!("{{\"datei\":{},\"hinweise\":{}}}", text(&sent.target), list(warnings.iter().map(|w| text(w)))))
    }

    /// Put files in their places for a run. If it fails, they do not stay.
    fn with_files<T>(&self, root: &std::path::Path, sent: &[Sent], user: &str, run: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let access = root.join("zugang");
        let say = |what: &str| {
            let names: Vec<_> = sent.iter().map(|s| format!("  {}, {}", s.target, upload::show_size(s.size))).collect();
            crate::users::guarded(&access, || protocol::note(&access, user, "daten", &format!("{what}\n{}", names.join("\n"))))
        };
        if sent.is_empty() {
            return run();
        }
        // What cannot be written down does not happen.
        say("Dateien hochgeladen")?;
        let done = upload::place(root, sent).and_then(|placed| {
            // Also after a crash of the run.
            let done = catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| Err("der Lauf ist abgestürzt".into()));
            match done {
                Ok(done) => {
                    placed.keep();
                    Ok(done)
                }
                Err(e) => Err(placed.undo().err().map_or(e.clone(), |u| format!("{e}\n{u}"))),
            }
        });
        done.map_err(|e| {
            let noted = say("Hochgeladene Dateien nicht übernommen, der Lauf ist gescheitert");
            format!("{e}{}", noted.err().map_or(String::new(), |n| format!("\ndas Protokoll ließ sich nicht schreiben: {n}")))
        })
    }

    /// Say what test data would contain, or send them if whoever asks agrees to that.
    fn test_data(&self, r: &Request, user: &str) -> Result<String, String> {
        // They take much memory.
        let _alone = match self.fetching.try_lock() {
            Err(TryLockError::WouldBlock) => return Err("gerade holt schon jemand Testdaten. Versuch es gleich noch einmal".into()),
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Ok(alone) => alone,
        };
        let (p, db) = {
            let app = self.app();
            (app.project.clone(), app.store.database().clone())
        };
        let secret = testdata::secret(&p.root)?;
        let taken = testdata::take(&p, &db, &secret)?;
        let print = taken.print(&p);
        let Some(agreed) = r.value("zustimmung") else {
            return Ok(format!(
                "Das würde der Server schicken, höchstens {} Zeilen je Tabelle:\n{}Ersetzte Werte sind überall dieselben, wo das Modell sie verbindet. Werte, die im Modell stehen, bleiben. \
                 Planwerte, Nutzer und Protokoll kommen nicht mit.\nZum Holen denselben Befehl mit: --ja {print}", taken.limit(), taken.describe()));
        };
        if agreed != print {
            return Err("seit der Vorschau hat sich auf dem Server geändert, was geschützt wird. Sieh dir die Vorschau noch einmal an".into());
        }
        let access = p.root.join("zugang");
        let text = format!("Testdaten geholt, {} Zeilen\n{}", taken.rows(), taken.describe());
        let data = taken.to_json()?;
        // What cannot be written down does not leave.
        crate::users::guarded(&access, || protocol::note(&access, user, "daten", &text))?;
        Ok(data)
    }

    /// Finish deleting somebody, also if that failed before. The caller holds `running`.
    fn finish_deletion(&self, user: &str) -> Result<(), String> {
        let (p, db) = {
            let app = self.app();
            (app.project.clone(), app.store.database().clone())
        };
        if !person::is_unfinished(&p)? {
            return Ok(());
        }
        self.uploads.clear();
        let done = person::finish(&p, &self.data, db, user, &mut || {
            self.fold_if(|_| true)?;
            if self.app().store.has_failed() { Err("die Datenbank kann gerade nicht speichern".into()) } else { Ok(()) }
        });
        tell_deletion(&self.watch, done.is_ok());
        done
    }

    /// Find, hand out or delete what there is about a person.
    fn someone(&self, r: &Request, person: &Person) -> Result<String, String> {
        let user = person.name.as_str();
        let (p, db) = {
            let app = self.app();
            (app.project.clone(), app.store.database().clone())
        };
        let what = r.value("tun").unwrap_or("zeigen");
        if what == "liste" {
            return person::list(&p);
        }
        let all = |name: &str| r.values.iter().filter(|(n, _)| n == name).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
        let mut asked = Asked::parse(&p, &all("wer"))?;
        asked.sums = r.value("summen") == Some("ja");
        asked.empty = all("leeren").into_iter().map(String::from).collect();
        // Who it was is not said, or it would have to be deleted there again.
        let by = asked.keys.iter().map(|k| k.0.as_str()).collect::<Vec<_>>().join(", ");
        let note = |what: &str| self.visits.note(user, &format!("{what}{}", if by.is_empty() { String::new() } else { format!(", nach {by}") }));
        if what != "loeschen" {
            let mut known = person::find(&p, &db, &asked)?;
            if person::is_unfinished(&p)? {
                known.warn("das Löschen einer anderen Person ist noch nicht zu Ende. Es geht beim nächsten Laden weiter".into());
            }
            note(if what == "auskunft" { "Auskunft über eine Person geholt" } else { "Nach einer Person gesucht" })?;
            return Ok(if what == "auskunft" { known.to_json().to_string() } else { known.show() });
        }
        // This cannot be undone, so a page that somebody has left open is not enough.
        if r.value("zustimmung").is_some() {
            if person.company {
                return Err("löschen kann Personen nur, wer mit einem eigenen Passwort von JSSDB angemeldet ist, nicht mit dem Firmenkonto".into());
            }
            self.sessions.confirm(&self.users.read()?.unwrap_or_default(), user, r.value("passwort").unwrap_or("")).map_err(|e| {
                self.visits.refused(user, &format!("Löschen einer Person abgelehnt: {e}"));
                if e == crate::users::WRONG { "dein Passwort stimmt nicht".into() } else { e }
            })?;
        }
        let _alone = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        drop((p, db));
        self.finish_deletion(user)?;
        loop {
            let (p, db) = {
                let app = self.app();
                (app.project.clone(), app.store.database().clone())
            };
            let ready = person::prepare(&p, &db, &asked, user)?;
            let Some(agreed) = r.value("zustimmung") else {
                return Ok(format!("Noch ist nichts geändert.\n{}Das lässt sich nicht zurücknehmen. Zum Löschen denselben Befehl mit: --ja {}", ready.text, ready.print));
            };
            if agreed != ready.print {
                return Err("seit der Vorschau haben sich die Daten geändert. Sieh dir die Vorschau noch einmal an".into());
            }
            drop(db);
            {
                let mut app = self.app_with_room();
                if !ready.fits(app.store.database()) {
                    continue;
                }
                let _storing = self.watch.storing();
                ready.store(&p, &mut app.store)?;
                app.renew();
                app.undo.clear();
            }
            self.answers.clear();
            self.finish_deletion(user)?;
            jssdb_hardware::give_back_memory();
            // So that older backups know of it, too. The others get it with the next point.
            if let Some(into) = &self.backups && let Err(e) = forget_old(&p.root, into) {
                eprintln!("Sicherungen: {e}");
            }
            return person::done(&p, self.backups.is_some());
        }
    }

    fn converse(&self, visitor: &Arc<Visitor>) {
        // Whoever sends something else gets no answer, and errors here are theirs.
        let mut plain = Hurried::new(visitor);
        let Some(tls) = &self.tls else { return self.exchange(visitor, &mut plain, Hurried::restart) };
        let Ok(connection) = ServerConnection::new(tls.config()) else { return };
        let mut stream = StreamOwned::new(connection, plain);
        self.exchange(visitor, &mut stream, |s| s.sock.restart());
        // Tells the browser that nothing was cut off.
        stream.conn.send_close_notify();
        let _ = stream.flush();
    }

    fn exchange<S: Read + Write>(&self, visitor: &Arc<Visitor>, stream: &mut S, restart: impl Fn(&mut S)) {
        let Ok(mut request) = http::read(&mut *stream, |r| {
            let person = self.is_ours(r).then(|| self.person(r).ok()).flatten();
            // From here on nobody takes the place away, however long the rest needs.
            person.iter().for_each(|_| visitor.is_known());
            person.is_some_and(|p| r.path == LOAD || !p.token.is_empty())
        }) else { return };
        visitor.has_asked();
        request.visitor = Some(visitor.clone());
        let begin = Instant::now();
        // Reading tables can fail in the middle if a disk breaks. Whoever asks should be told.
        let answer = catch_unwind(AssertUnwindSafe(|| self.answer(&request)));
        let response = match answer.unwrap_or_else(|_| Err(("500 Internal Server Error", "die Anfrage ist abgestürzt".into()))) {
            Ok(response) => response,
            Err((status, message)) if request.header("accept") == Some("text/plain") => {
                Response { status, kind: "text/plain", body: message.into_bytes(), cookie: None, headers: String::new() }
            }
            Err((status, message)) => {
                Response { status, kind: "application/json", body: format!("{{\"fehler\":{}}}", text(&message)).into_bytes(), cookie: None, headers: String::new() }
            }
        };
        self.watch.answered(response.status, begin.elapsed());
        self.trim();
        restart(stream);
        let _ = http::write(stream, &response, self.tls.is_some().then(|| self.addr.port()));
    }

    /// Whether this server's own page sent the request. Another page can make the browser send
    /// requests here too, or give its own name the address 127.0.0.1.
    fn is_ours(&self, r: &Request) -> bool {
        if self.tls.is_some() {
            // The certificate already proves the name, so it only has to be the same in both.
            let own = r.header("host").map(|h| format!("https://{h}"));
            return own.is_some()
                && r.header("origin").is_none_or(|o| own.as_deref() == Some(o))
                && (r.method == "GET" || r.header("x-jssdb") == Some("1"));
        }
        // Any port: through a tunnel of SSH the browser may use another one than this server. A page on another
        // port of this computer still cannot send requests here, because its origin is not the host.
        let Some(host) = r.header("host").filter(|h| is_this_computer(h)) else { return false };
        let origin = r.header("origin").is_none_or(|o| o.strip_prefix("http://") == Some(host));
        // A page elsewhere cannot send this header without asking first, and gets no permission.
        origin && (r.method == "GET" || r.header("x-jssdb") == Some("1"))
    }

    fn answer(&self, r: &Request) -> Result<Response, Failure> {
        if !self.is_ours(r) {
            return Err(forbidden("diese Anfrage kommt nicht von der eigenen Seite"));
        }
        let value = |name: &str| needed(r, name);
        let (mut cookie, mut headers) = (None, String::new());
        let (kind, body) = match (r.method.as_str(), r.path.as_str()) {
            // Without these nobody could sign in. They say nothing about the project.
            ("GET", "/") => ("text/html", include_str!("web/index.html").replacen("<html ", &format!("<html data-farben=\"{}\" ", colours(&self.app().project)), 1)),
            ("GET", "/app.js") => ("text/javascript", include_str!("web/app.js").into()),
            ("GET", "/forecast.js") => ("text/javascript", include_str!("web/forecast.js").into()),
            ("GET", "/documents.js") => ("text/javascript", include_str!("web/documents.js").into()),
            ("GET", "/admin.js") => ("text/javascript", include_str!("web/admin.js").into()),
            ("GET", "/chart.js") => ("text/javascript", include_str!("web/chart.js").into()),
            ("GET", "/app.css") => ("text/css", include_str!("web/app.css").into()),
            ("POST", "/api/anmelden") => {
                let users = self.users.read().map_err(broken)?.unwrap_or_default();
                let (name, password) = (value("name")?, value("passwort")?);
                let local = user_name(name).is_some_and(|n| users.contains_key(&n));
                // Without users nobody signs in, and a mistake in that file must not keep local ones out.
                let company = if local || users.is_empty() { None } else { self.company().map_err(|e| wrong(told(Failed::Unknown(e))))? };
                let from = self.from(r);
                let token = match company {
                    Some(c) => self.sessions.enter_company(&users, &c, &from, name, password),
                    None => self.sessions.enter(&users, &from, name, password),
                }.map_err(|e| {
                    self.turned_away(r, &users, name, &e);
                    wrong(e)
                })?;
                let device = self.sessions.remember(&from, name).map_err(broken)?;
                self.came(r, &token, "");
                // The browser forgets the session that it had, so nobody would end it.
                self.sessions.leave(r.cookie(&self.cookie()).unwrap_or(""));
                headers = format!("Set-Cookie: {}={device}; Path=/; HttpOnly; SameSite=Strict; Max-Age=15552000{}\r\n", self.device_cookie(), self.secure());
                cookie = Some((self.cookie(), token));
                ("application/json", "{}".into())
            }
            // Whether there is a button for the provider of the company, and what stands on it.
            ("GET", "/api/anmeldung") => {
                let button = match self.company() {
                    Ok(Some(Company { way: Way::OpenId(o), .. })) => text(&o.button),
                    _ => "null".into(),
                };
                ("application/json", format!("{{\"knopf\":{button}}}"))
            }
            // People see these two as pages of their own, not the program in the browser.
            ("GET", GO | BACK) => return Ok(self.provider(r).unwrap_or_else(|e| page(&told(e)))),
            ("POST", "/api/abmelden") => {
                if let Some(name) = self.sessions.leave(r.cookie(&self.cookie()).unwrap_or("")) {
                    self.visits.try_note(&name, "abgemeldet");
                }
                cookie = Some((self.cookie(), String::new()));
                headers = "Clear-Site-Data: \"storage\"\r\n".into();
                ("application/json", "{}".into())
            }
            ("GET", HEALTH | ALIVE) => return Ok(self.health(r)),
            ("GET", METRICS) => {
                self.may_measure(r)?;
                return Ok(Response { status: "200 OK", kind: metrics::KIND, body: self.metrics()?.into_bytes(), cookie, headers: String::new() });
            }
            ("GET", "/api/export") => {
                let person = self.person(r)?;
                let (kind, body) = self.may_be_refused(r, &person, self.export(r, &person))?;
                self.taken(r, &person, &format!("Bericht {} gespeichert als {}", value("name")?, value("format")?))?;
                let headers = attachment(&format!("{}.{}", value("name")?, value("format")?));
                return Ok(Response { status: "200 OK", kind, body, cookie, headers });
            }
            ("GET", "/api/belege_datei") => {
                let person = self.person(r)?;
                let (kind, body, about) = self.may_be_refused(r, &person, self.documents_file(r, &person))?;
                self.taken(r, &person, &format!("Belege aus dem Bericht {} gespeichert als {}\n{about}", value("name")?, value("format")?))?;
                return Ok(Response { status: "200 OK", kind, body, cookie, headers: attachment(&format!("{}-belege.{}", value("name")?, value("format")?)) });
            }
            ("GET", "/api/aussortiert.xlsx") => {
                let person = self.person(r)?;
                let (_, db) = self.may_be_refused(r, &person, self.loader(&person))?;
                let (rows, _) = set_aside(value("tabelle")?, 1_000_000, &db);
                let body = export::aside_xlsx(&rows).map_err(|e| ("500 Internal Server Error", e))?;
                self.taken(r, &person, &format!("Aussortierte Zeilen von {} gespeichert als xlsx", value("tabelle")?))?;
                return Ok(Response { status: "200 OK", kind: SPREADSHEET, body, cookie, headers: attachment("aussortiert.xlsx") });
            }
            ("GET", "/api/vorlage") => {
                let person = self.person(r)?;
                let body = self.may_be_refused(r, &person, self.form(r, &person))?;
                self.taken(r, &person, &format!("Planung {} gespeichert als xlsx", value("name")?))?;
                let headers = attachment(&format!("{}.xlsx", value("name")?));
                return Ok(Response { status: "200 OK", kind: SPREADSHEET, body, cookie, headers });
            }
            // Before the tables are asked for, because it also shows what is wrong with them.
            (_, path) if path.starts_with(admin::PATH) => ("application/json", self.administration(r)?),
            _ => {
                let person = self.person(r)?;
                load_own(self.app().store.database()).map_err(|e| ("500 Internal Server Error", e))?;
                if r.method == "POST" {
                    drop(self.app_with_room());
                }
                self.may_be_refused(r, &person, self.answer_person(r, &person))?
            }
        };
        let body = String::into_bytes(body);
        Ok(Response { status: "200 OK", kind, body, cookie, headers })
    }

    /// Write down that somebody has signed in. They come in even if that fails, or a full disk would keep out who can help.
    fn came(&self, r: &Request, token: &str, how: &str) {
        if let Some(name) = self.sessions.name(token) {
            self.visits.try_note(&name, &format!("angemeldet{how}, von {}", self.from(r).address));
        }
    }

    /// Write down that somebody could not sign in. People also type their password where the name belongs, so only names
    /// that there are are written down.
    fn turned_away(&self, r: &Request, users: &std::collections::BTreeMap<String, crate::users::User>, name: &str, why: &str) {
        let local = user_name(name).filter(|n| users.contains_key(n));
        let known = local.or_else(|| {
            let (company, name) = (self.company().ok()??, company::name_here(name).ok()?);
            company.people().ok()?.contains_key(&name).then_some(name)
        });
        let from = self.from(r).address;
        match known {
            Some(name) => self.visits.refused(&name, &format!("Anmeldung abgelehnt, von {from}: {why}")),
            None => self.visits.refused("", &format!("Anmeldung mit einem unbekannten Namen abgelehnt, von {from}")),
        }
    }

    /// Write down what somebody takes along. Without that line they do not get it.
    fn taken(&self, r: &Request, person: &Person, what: &str) -> Result<(), Failure> {
        let mut text = what.to_string();
        for (n, v) in r.values.iter().filter(|(n, v)| !v.is_empty() && !["name", "format", "tabelle"].contains(&n.as_str()) && !n.starts_with("beleg_")) {
            text.push_str(&format!("\n{n}: {v}"));
        }
        self.visits.note(&person.name, &text).map_err(|e| ("500 Internal Server Error", format!("das Protokoll lässt sich nicht schreiben, und ohne das geht kein Export: {e}")))
    }

    /// Write down if they were not allowed to.
    fn may_be_refused<T>(&self, r: &Request, person: &Person, answer: Result<T, Failure>) -> Result<T, Failure> {
        if let Err((status, why)) = &answer
            && status.starts_with("403")
        {
            self.visits.refused(&person.name, &format!("abgelehnt: {} {}: {why}", r.method, r.path));
        }
        answer
    }

    fn secure(&self) -> &'static str {
        if self.tls.is_some() { "; Secure" } else { "" }
    }

    /// Send somebody to the provider of the company, or let them in when they come back.
    fn provider(&self, r: &Request) -> Result<Response, Failed> {
        let nobody = || Failed::Refused("hier meldet man sich mit Name und Passwort an".into());
        // Without users nobody signs in, and if their file is gone nobody may.
        self.users.read().map_err(Failed::Unknown)?.ok_or_else(nobody)?;
        let c = self.company().map_err(Failed::Unknown)?.ok_or_else(nobody)?;
        let Way::OpenId(o) = &c.way else { return Err(nobody()) };
        let name = format!("{}_weg", self.cookie());
        // Browsers take the name that it has with encryption only for the whole server.
        let (secure, path) = (self.secure(), if self.tls.is_some() { "/" } else { "/anmeldung" });
        // The browser comes back from another page, and would not bring a strict cookie along.
        let keep = |value: &str, seconds: u32| format!("Set-Cookie: {name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}\r\n");
        let to = |address: &str, cookie, headers: String| Response {
            status: "303 See Other", kind: "text/plain", body: Vec::new(), cookie, headers: format!("Location: {address}\r\n{headers}"),
        };
        if r.path == GO {
            // It would come back to the other name, where the browser has no cookie from here.
            if r.header("host") != o.page.split_once("://").map(|p| p.1) {
                return Err(Failed::Refused(format!("öffne die Plattform unter {}, um dich mit dem Firmenkonto anzumelden", o.page)));
            }
            let (address, browser) = self.sessions.go(&c, &self.from(r), r.value("neu").is_some())?;
            if address.contains(char::is_control) {
                return Err(Failed::Unknown("der Anbieter nennt eine falsche Adresse".into()));
            }
            return Ok(to(&address, None, keep(&browser, 600)));
        }
        let value = |n: &str| r.value(n).unwrap_or("");
        let begun = self.sessions.begun(value("state"), r.cookie(&name).unwrap_or(""))?;
        if let Some(e) = r.value("error") {
            let part = |t: &str| t.chars().filter(|c| !c.is_control()).take(300).collect::<String>();
            eprintln!("Firmenanmeldung: der Anbieter hat abgelehnt: {} {}", part(e), part(r.value("error_description").unwrap_or("")));
            return Err(Failed::Refused("der Anbieter hat die Anmeldung abgelehnt oder abgebrochen".into()));
        }
        let token = self.sessions.come_back(&c, begun, value("code")).inspect_err(|e| {
            let why = match e {
                Failed::Refused(m) => m,
                Failed::Unknown(_) | Failed::Down(_) => "der Anbieter antwortet nicht richtig",
            };
            self.visits.refused("", &format!("Anmeldung mit dem Firmenkonto abgelehnt, von {}: {why}", self.from(r).address));
        })?;
        self.came(r, &token, " mit dem Firmenkonto");
        Ok(to("/", Some((self.cookie(), token)), keep("", 0)))
    }

    fn may(&self, person: &Person, right: impl Fn(&Rights) -> bool) -> bool {
        let app = self.app();
        right(&Rights::of(&app.project, &person.roles, &person.name, app.store.database()))
    }

    /// A report as `person` may see it, with what they chose for it.
    fn report(&self, r: &Request, person: &Person) -> Result<(Project, Report, Pivot, String), Failure> {
        let name = needed(r, "name")?;
        let now = self.report_now(name, person)?;
        self.compute(r, name, now)
    }

    fn compute(&self, r: &Request, name: &str, (p, db, state, reach): Now) -> Result<(Project, Report, Pivot, String), Failure> {
        let shown = chosen(&p, name, &choice(&r.values)?).map_err(wrong)?;
        let _turn = self.turn()?;
        let found = run(&p, &shown, &reach, &db).map_err(wrong)?;
        Ok((p, shown, found, state))
    }

    /// Wait until not too many others compute something.
    fn turn(&self) -> Result<Pass<'_>, Failure> {
        self.gate.enter(&Cancel::new()).map_err(|e| wrong(e.to_string()))
    }

    /// What a report answers to somebody, computed only if nobody has asked for the same since the
    /// data, the model or the day changed. `make` gets the model with what `person` may see of it.
    fn same_for_all(&self, r: &Request, person: &Person, make: impl FnOnce(&str, Now) -> Result<String, Failure>) -> Result<String, Failure> {
        let name = needed(r, "name")?;
        let now = self.report_now(name, person)?;
        // All of it and no checksum, because a wrong answer could show rows of others. The state names the data, the model, the roles and the day. People with the same roles can still see different
        // rows, and the report has only the figures that they may see.
        let key = format!("{} {} {:?} {:?} {:?}", r.path, now.2, now.3, now.0.reports[name], r.values);
        self.answers.get(key, || make(name, now)).map(|a| a.to_string())
    }

    /// Model and data of a report with what `person` may see of it, its state, and the rows that they may see.
    fn report_now(&self, name: &str, person: &Person) -> Result<Now, Failure> {
        let app = self.app();
        let mut p = app.project.clone();
        let reach = report_reach(&mut p, name, person, app.store.database())?;
        Ok((p, app.store.database().clone(), report_state(&app, name, person), reach))
    }

    /// Model and data for somebody who may load. What went wrong can contain any value.
    fn loader(&self, person: &Person) -> Result<(Project, Database), Failure> {
        if !self.may(person, |r| r.load()) {
            return Err(forbidden("die Läufe sieht nur, wer Daten laden darf"));
        }
        let app = self.app();
        load_own(app.store.database()).map_err(wrong)?;
        Ok((app.project.clone(), app.store.database().clone()))
    }

    /// The last runs, perhaps only those that did something to one table, the one that is under way, and how fresh the tables are.
    fn runs(&self, r: &Request, person: &Person) -> Result<String, Failure> {
        let state = self.runs_state(&self.app(), person);
        let (p, db) = self.loader(person)?;
        let only = r.value("tabelle").filter(|t| !t.is_empty());
        if let Some(t) = only.filter(|t| !p.tables.contains_key(*t)) {
            return Err(wrong(format!("die Tabelle '{t}' gibt es im Modell nicht")));
        }
        let most = r.value("anzahl").and_then(|n| n.parse().ok()).unwrap_or(50).min(MAX_RUNS);
        let mut own: HashMap<i64, Vec<Loaded>> = HashMap::new();
        for s in steps(&db).into_iter().filter(|s| only.is_none_or(|t| t == s.table)) {
            own.entry(s.run).or_default().push(s);
        }
        let mut found: Vec<Past> = past(&db).filter(|l| only.is_none() || own.contains_key(&l.begin)).take(most + 1).collect();
        let more = found.len() > most && most < MAX_RUNS;
        found.truncate(most);
        if only.is_none() && let Some(l) = self.app().unwritten.clone() {
            found.insert(0, l);
        }
        let line = |l: &Past| {
            let took = if l.reason == QUICK { format!("bis {}", show_time(l.end)) } else { show_millis((l.end - l.begin) / 1000) };
            let own = own.get(&l.begin).map_or(&[][..], Vec::as_slice);
            format!("{{\"lauf\":\"{}\",\"beginn\":{},\"dauer\":{},\"anlass\":{},\"nutzer\":{},\"ergebnis\":{},\"meldung\":{},\"schritte\":{}}}",
                l.begin, text(&show_time(l.begin)), text(&took), text(&l.reason), text(&l.user), text(&l.result), text(&l.message), list(own.iter().map(step_json)))
        };
        let unwritten = self.app().unwritten.clone();
        let control = self.control(&p, &db, unwritten);
        let fresh = fresh(&p, &db).map_err(wrong)?;
        let table = |f: &Fresh| {
            let time = |s: &Option<Loaded>| s.as_ref().map_or("null".into(), |s| text(&show_time(s.end())));
            format!("{{\"tabelle\":{},\"roh\":{},\"quelle\":{},\"zeilen\":{},\"geaendert\":{},\"fehler_seit\":{},\"fehler\":{},\"bis\":{},\"zu_alt\":{},\"aussortiert\":{}}}",
                text(&f.table), f.raw, text(&f.from), f.rows, time(&f.changed), time(&f.failed), text(f.failed.as_ref().map_or("", |s| &s.message)),
                f.reached.as_ref().map_or("null".into(), |(c, v)| text(&format!("{c} {v}"))), f.too_old.as_ref().map_or("null".into(), |m| text(m)), f.aside)
        };
        let current = self.current().clone().map_or("null".into(), |c| {
            let now_at = c.progress.now();
            let took = |since: i64| text(&show_millis((now() - since) / 1000));
            format!("{{\"beginn\":{},\"dauer\":{},\"anlass\":{},\"nutzer\":{},\"tabellen\":{},\"fertig\":{},\"jetzt\":{}}}",
                text(&show_time(c.begin)), took(c.begin), text(&c.reason), text(&c.user), now_at.tables, now_at.done.len(),
                now_at.table.map_or("null".into(), |(t, w)| list([text(&t), text(&w.from), took(w.begin)])))
        });
        let (aside, all) = only.map_or((Vec::new(), 0), |t| set_aside(t, ASIDE_SHOWN, &db));
        Ok(format!("{{\"zustand\":\"{state}\",\"laufend\":{current},\"laeufe\":{},\"mehr\":{more},\"steuerung\":{},\"nachrichten\":{},\"tabellen\":{},\"aussortiert\":{},\"aussortiert_alle\":{all}}}",
            list(found.iter().map(line)), list(control.iter().map(|l| {
                let last = l.last.as_ref().map_or("null".into(), |(at, result)| list([text(at), text(result)]));
                list([l.of.as_ref().map_or("null".into(), |n| text(n)), text(&l.title), text(&l.rule), last, text(&l.next)])
            })), list(self.told().iter().map(|(name, way, failed)| list([text(name), text(way), text(failed)]))), list(fresh.iter().filter(|f| only.is_none_or(|t| t == f.table)).map(table)),
            list(aside.iter().map(|r| list(r.iter().map(|v| text(v)))))))
    }

    /// What starts runs, and how it is with each of them.
    fn control(&self, p: &Project, db: &Database, unwritten: Option<Past>) -> Vec<crate::start::Line> {
        if p.schedules().next().is_none() {
            return Vec::new();
        }
        let log = with_unwritten(past(db), unwritten.into_iter());
        Moment { p, log: &log, now: now(), start: self.start, files: &self.arrivals, zone: &TimeZone::system() }.lines()
    }

    /// Differs whenever `runs` has something new to say.
    fn runs_state(&self, app: &App, person: &Person) -> String {
        let current = self.current().as_ref().map(|c| {
            let at = c.progress.now();
            // While a table takes long, its time goes on.
            (c.begin, at.done.len(), at.table.map(|(t, w)| (t, (now() - w.begin) / 1_000_000)))
        });
        // What is due changes with the clock and with files.
        let control: Vec<String> = self.control(&app.project, app.store.database(), app.unwritten.clone()).into_iter().map(|l| l.next).collect();
        checksum(format!("{} {current:?} {control:?} {:?} {:?}", state(app, person, |t| t == RUNS || t == LOADED || app.project.tables.contains_key(t)), self.told(), app.unwritten).as_bytes())
    }

    fn export(&self, r: &Request, person: &Person) -> Result<(&'static str, Vec<u8>), Failure> {
        let (p, shown, found, _) = self.report(r, person)?;
        let lights = lights_text(&p, &shown).into_iter().map(|(of, text)| format!("Ampel {of}: {text}"));
        let about: Vec<String> = filters_text(&p, &shown, false).into_iter().chain(lights).collect();
        let failed = |e: String| ("500 Internal Server Error", e);
        match r.value("format") {
            Some("csv") => Ok(("text/csv", export::csv(&p, &shown, &found).into_bytes())),
            Some("xlsx") => Ok((SPREADSHEET, export::xlsx(&p, &shown, &found, &about).map_err(failed)?)),
            _ => Err(wrong("'format' ist csv oder xlsx".into())),
        }
    }

    /// The rows behind the cell that `beleg_zeile` and `beleg_spalte` name, counted from 0, of the report as it was in `beleg_stand`.
    fn documents(&self, r: &Request, name: &str, (p, db, state, reach): Now, most: usize) -> Result<(Project, Documents), Failure> {
        // The places are only right while nothing has changed.
        if needed(r, "beleg_stand")? != state {
            return Err(("409 Conflict", "der Bericht hat sich gerade geändert. Wähle die Zahl noch einmal".into()));
        }
        let place = |n: &str| needed(r, n)?.parse().map_err(|_| wrong(format!("'{n}' ist eine Zahl ab 0")));
        let at = (place("beleg_zeile")?, place("beleg_spalte")?);
        let shown = chosen(&p, name, &choice(&r.values)?).map_err(wrong)?;
        let _turn = self.turn()?;
        let found = documents(&p, &shown, at, most, &reach, &db).map_err(wrong)?;
        Ok((p, found))
    }

    /// The same as a file, and what it is about.
    fn documents_file(&self, r: &Request, person: &Person) -> Result<(&'static str, Vec<u8>, String), Failure> {
        let name = needed(r, "name")?;
        let (p, found) = self.documents(r, name, self.report_now(name, person)?, MOST_IN_FILE)?;
        let about = found.told(&p);
        let (kind, body) = match r.value("format") {
            Some("csv") => ("text/csv", export::csv(&p, &found.report, &found.rows).into_bytes()),
            Some("xlsx") => (SPREADSHEET, export::xlsx(&p, &found.report, &found.rows, &about).map_err(|e| ("500 Internal Server Error", e))?),
            _ => return Err(wrong("'format' ist csv oder xlsx".into())),
        };
        Ok((kind, body, found.about.join("\n")))
    }

    /// A planning form as an Excel file.
    fn form(&self, r: &Request, person: &Person) -> Result<Vec<u8>, Failure> {
        let (name, version) = (needed(r, "name")?, version(r, person)?);
        let mut app = self.app_with(name);
        let reach = planning_reach(&app.project, name, person, app.store.database())?;
        let actual = app.actual(name).map_err(wrong)?;
        let (p, db) = (app.project.clone(), app.store.database().clone());
        drop(app);
        let m = mask(&p, name, &version, &actual, &reach, &db).map_err(wrong)?;
        let locks = Locks::read(name, &p.plannings[name], &version, &db);
        workbook::save(&p, name, &version, &m, &locks).map_err(|e| ("500 Internal Server Error", e))
    }

    /// Every request here must check the rights of `person`.
    fn answer_person(&self, r: &Request, person: &Person) -> Result<(&'static str, String), Failure> {
        let value = |name: &str| needed(r, name);
        let version = || version(r, person);
        const JSON: &str = "application/json";
        Ok(match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/app") => (JSON, {
                let backup = self.backup_json();
                let app = self.app();
                let state = app_state(&app, person, &backup);
                overview(&app, person, &backup, &state)
            }),
            // What an open page asks every few seconds. It computes nothing.
            ("GET", "/api/zustand") => {
                let backup = self.backup_json();
                let app = self.app();
                let one = |(n, v): &(String, String)| {
                    let state = match n.as_str() {
                        "bericht" => Rights::of(&app.project, &person.roles, &person.name, app.store.database()).open(&app.project, v).map(|_| report_state(&app, v, person)),
                        "planung" => planning_reach(&app.project, v, person, app.store.database()).ok().map(|_| planning_state(&app, v, person)),
                        "laeufe" => Rights::of(&app.project, &person.roles, &person.name, app.store.database()).load().then(|| self.runs_state(&app, person)),
                        "hochladen" => Some(uploads_state(&app, person)),
                        "verwaltung" => person.roles.iter().any(|r| r == EVERYTHING).then(|| self.administration_state()),
                        _ => return None,
                    };
                    Some(state.map_or("null".into(), |s| text(&s)))
                };
                (JSON, format!("{{\"app\":{},\"teile\":{}}}", text(&app_state(&app, person, &backup)), list(r.values.iter().filter_map(one))))
            }
            ("GET", "/api/bericht") => (JSON, self.same_for_all(r, person, |name, now| {
                let (p, shown, found, state) = self.compute(r, name, now)?;
                Ok(report_json(&p, name, &shown, &found, &state))
            })?),
            // Only the sums of everything, for a tile.
            ("GET", "/api/gesamt") => (JSON, self.same_for_all(r, person, |name, (p, db, state, reach)| {
                let shown = chosen(&p, name, &choice(&r.values)?).map_err(wrong)?.figures(&p);
                let _turn = self.turn()?;
                let found = run(&p, &shown, &reach, &db).map_err(wrong)?;
                let last = found.lines.len().checked_sub(1);
                let labels = found.headings(|f| measure_label(&p, &shown.view.0, &shown.computed, &f.name)).split_off(found.rows.len());
                let one = |(i, label): (usize, &String)| last.map(|l| list([text(label), text(&found.cell(l, i)), found.is_exact(l, i).to_string(), found.light(l, i).map_or("null".into(), |c| text(c.name()))]));
                Ok(format!("{{\"zustand\":\"{state}\",\"titel\":{},{},\"ampeln\":{},\"summen\":{}}}", text(&shown.title),
                    filters_json(&p, &shown), lights_json(&p, &shown, &found), list(labels.iter().enumerate().filter_map(one))))
            })?),
            // The single rows behind a number of a report that somebody looks at.
            ("GET", "/api/belege") => (JSON, self.same_for_all(r, person, |name, now| {
                let (p, found) = self.documents(r, name, now, DOCUMENTS_SHOWN)?;
                Ok(documents_json(&p, &found))
            })?),
            ("GET", "/api/werte") => (JSON, self.same_for_all(r, person, |name, (p, db, _, reach)| {
                let _turn = self.turn()?;
                let (found, more) = values(&p, name, value("merkmal")?, choice(&r.values)?.day, &reach, &db).map_err(wrong)?;
                Ok(format!("{{\"werte\":{},\"mehr\":{more}}}", list(found.iter().map(|(v, shown)| list([text(v), text(shown)])))))
            })?),
            ("GET", "/api/planung") => (JSON, self.mask(value("name")?, &version()?, person)?),
            ("POST", "/api/planung") => {
                let key = r.values.iter().filter_map(|(n, v)| match n.as_str() {
                    "merkmal" => Some(Some(v.clone())),
                    // The sum over the values below a node of the hierarchy.
                    "knoten" => Some(Some(v.clone())),
                    "leer" | "alle" => Some(None),
                    _ => None,
                });
                // A sum over all values of these.
                let all: Vec<bool> = r.values.iter().filter(|(n, _)| ["merkmal", "leer", "alle", "knoten"].contains(&n.as_str())).map(|(n, _)| n == "alle" || n == "knoten").collect();
                let version = version()?;
                let e = Entry {
                    planning: value("name")?,
                    version: &version,
                    key: key.collect(),
                    seen: value("gesehen")?,
                    new: value("neu")?,
                    user: &person.name,
                };
                let basis = match r.value("grundlage") {
                    Some(b) => Some(Basis::ALL.into_iter().find(|a| a.name() == b).ok_or_else(|| wrong(format!("die Grundlage '{b}' gibt es nicht")))?),
                    None => None,
                };
                let mut app = if all.contains(&true) { self.app_with(e.planning) } else { self.app() };
                let reach = change_reach(&app.project, e.planning, person, app.store.database())?;
                let actual = if all.contains(&true) { Some(app.actual(e.planning).map_err(wrong)?) } else { None };
                let App { project, store, .. } = &mut *app;
                let done = match actual {
                    Some(actual) => spread_by(project, &e, (&all, basis), &actual, &reach, store),
                    None => enter(project, &e, &reach, store),
                };
                // Nothing is saved yet. The page asks and sends the same entry again.
                if let Err(Refused::Basis(c)) = &done {
                    let offered = list(c.offered.iter().map(|b| list([text(b.name()), text(b.how())])));
                    let body = format!("{{\"wahl\":{{\"grund\":{},\"moeglich\":{offered},\"vorschlag\":{}}}}}", text(&c.why), text(c.proposed.name()));
                    return Ok((JSON, body));
                }
                let done = done.map_err(refused)?;
                let done = app.remember(e.planning, e.version, person, done);
                drop(app);
                (JSON, self.changed(&done, e.planning, e.version, person)?)
            }
            ("POST", "/api/rueckgaengig") => {
                let (name, version) = (value("name")?, &*version()?);
                let mut app = self.app();
                let reach = change_reach(&app.project, name, person, app.store.database())?;
                let App { project, store, undo, .. } = &mut *app;
                let nothing = || wrong("es gibt nichts, das du zurücknehmen kannst".into());
                let list = undo.get_mut(&[name, version, &person.name].map(String::from)).ok_or_else(nothing)?;
                let done = take_back(project, name, version, list.last().ok_or_else(nothing)?, &reach, &person.name, store);
                // What has changed since cannot be taken back later either.
                if matches!(done, Ok(_) | Err(Refused::Changed(_))) {
                    list.pop();
                }
                let done = done.map_err(refused)?;
                drop(app);
                (JSON, self.changed(&done.message, name, version, person)?)
            }
            ("POST", "/api/sperren") => {
                let (name, version) = (value("name")?, &*version()?);
                let locked = match value("sperren")? {
                    "ja" => true,
                    "nein" => false,
                    _ => return Err(wrong("'sperren' ist ja oder nein".into())),
                };
                let mut app = self.app();
                planning_reach(&app.project, name, person, app.store.database())?;
                if !Rights::of(&app.project, &person.roles, &person.name, app.store.database()).lock(&app.project, name) {
                    return Err(forbidden("du hast keine Rechte, diese Planung zu sperren"));
                }
                let App { project, store, .. } = &mut *app;
                let plan = planning(project, name, version).map_err(wrong)?;
                let column = match (r.value("merkmal"), plan.traits.last()) {
                    (Some(v), Some((t, _))) => Some(typed(project, t, v).map_err(wrong)?),
                    _ => r.value("leer").map(|_| Value::Null),
                };
                lock(name, plan, base(version), column.as_ref(), locked, &person.name, store).map_err(wrong)?;
                drop(app);
                (JSON, self.changed(if locked { "Gesperrt." } else { "Entsperrt." }, name, version, person)?)
            }
            ("POST", "/api/kommentar") => {
                let (name, version) = (value("name")?, &*version()?);
                let mut app = self.app_with(name);
                let reach = planning_reach(&app.project, name, person, app.store.database())?;
                let actual = app.actual(name).map_err(wrong)?;
                let App { project, store, .. } = &mut *app;
                let m = mask(project, name, version, &actual, &reach, store.database()).map_err(wrong)?;
                let key = r.values.iter().filter_map(|(n, v)| match n.as_str() {
                    "merkmal" => Some(Some(v.as_str())),
                    "leer" => Some(None),
                    _ => None,
                });
                comment(name, base(version), &key.collect::<Vec<_>>(), value("text")?, &m, &person.name, store).map_err(wrong)?;
                drop(app);
                (JSON, self.changed("Kommentar gespeichert.", name, version, person)?)
            }
            ("POST", "/api/freigabe") => {
                let (name, version) = (value("name")?, &*version()?);
                let step = Step::parse(value("schritt")?).ok_or(wrong("diesen Schritt gibt es nicht".into()))?;
                let mut app = self.app();
                planning_reach(&app.project, name, person, app.store.database())?;
                let App { project, store, .. } = &mut *app;
                let plan = planning(project, name, version).map_err(wrong)?;
                let who = reviewer(project, name, person, store.database());
                take(name, plan, base(version), step, value("bemerkung")?, &who, store).map_err(wrong)?;
                drop(app);
                let message = match step {
                    Step::Submit => "Eingereicht. Bis zur Entscheidung kann niemand die Version ändern.",
                    Step::Withdraw => "Zurückgezogen. Die Version ist wieder offen.",
                    Step::Approve => "Freigegeben.",
                    Step::Return => "Zurückgegeben. Die Version ist wieder offen.",
                };
                (JSON, self.changed(message, name, version, person)?)
            }
            ("POST", "/api/uebernehmen") => {
                let (name, version) = (value("name")?, &*version()?);
                let mut app = self.app();
                let App { project, store, .. } = &mut *app;
                // Whoever sees only a part cannot know whether the version is empty.
                if change_reach(project, name, person, store.database())? != Reach::All {
                    return Err(forbidden("die Ist-Werte kann nur übernehmen, wer alle Werte der Planung ändern darf"));
                }
                let done = copy_actual(project, name, version, &person.name, store).map_err(wrong)?;
                let done = app.remember(name, version, person, done);
                drop(app);
                (JSON, self.changed(&done, name, version, person)?)
            }
            ("POST", "/api/funktion") => {
                let (version, function) = (&*version()?, value("funktion")?);
                let inputs: Vec<_> = r.values.iter().filter(|(n, _)| n == "eingabe").map(|(_, v)| v.clone()).collect();
                let mut app = self.app_with(value("name")?);
                let of = app.project.functions.get(function).map(|f| f.planning.0.clone());
                // Rights belong to the planning, so it must be the one of the function.
                let name = of.filter(|n| Ok(n.as_str()) == value("name")).ok_or_else(|| hidden("die Funktion", function))?;
                let reach = change_reach(&app.project, &name, person, app.store.database())?;
                let actual = app.actual(&name).map_err(wrong)?;
                let App { project, store, .. } = &mut *app;
                let call = functions::Call { function, version, inputs: &inputs, user: &person.name };
                let done = functions::run(project, &call, &actual, &reach, store).map_err(refused)?;
                let done = app.remember(&name, version, person, done);
                drop(app);
                (JSON, self.changed(&done, &name, version, person)?)
            }
            ("GET", "/api/prognose") => {
                let name = value("name")?;
                let (p, db, actual, reach) = {
                    let mut app = self.app_with(name);
                    let reach = planning_reach(&app.project, name, person, app.store.database())?;
                    (app.project.clone(), app.store.database().clone(), app.actual(name).map_err(wrong)?, reach)
                };
                let _turn = self.turn()?;
                let source = Foreseen { p: &p, name, actual: &actual, db: &db };
                let found = source.outlook(r.value("bis"), &reach, today()).map_err(wrong)?;
                (JSON, outlook::as_json(&source, &found).map_err(wrong)?)
            }
            ("POST", "/api/prognose") => {
                let (name, version) = (value("name")?, &*version()?);
                let wanted = Wanted::parse(value("wert")?).ok_or(wrong("'wert' ist mitte, unten oder oben".into()))?;
                let (p, db, actual, reach) = {
                    let mut app = self.app_with(name);
                    change_reach(&app.project, name, person, app.store.database())?;
                    let reach = planning_reach(&app.project, name, person, app.store.database())?;
                    (app.project.clone(), app.store.database().clone(), app.actual(name).map_err(wrong)?, reach)
                };
                let found = {
                    let _turn = self.turn()?;
                    Foreseen { p: &p, name, actual: &actual, db: &db }.outlook(r.value("bis"), &reach, today()).map_err(wrong)?
                };
                let mut app = self.app_with(name);
                // What is written must be what was on the screen, with the data that it came from.
                if found.print() != value("gesehen")? || !Arc::ptr_eq(&actual, &app.actual(name).map_err(wrong)?) {
                    return Err(refused(Refused::Changed("inzwischen sind neue Daten da, und die Prognose ist eine andere. Sieh sie dir noch einmal an".into())));
                }
                let change = change_reach(&app.project, name, person, app.store.database())?;
                let App { project, store, .. } = &mut *app;
                let done = outlook::apply(project, (name, version), &found, (wanted, r.value("ist").is_some()), &actual, &change, &person.name, store).map_err(refused)?;
                let done = app.remember(name, version, person, done);
                drop(app);
                (JSON, self.changed(&done, name, version, person)?)
            }
            ("POST", LOAD) => {
                let (name, version) = (value("name")?, &*version()?);
                let mut app = self.app_with(name);
                let reach = change_reach(&app.project, name, person, app.store.database())?;
                let actual = app.actual(name).map_err(wrong)?;
                // First people see what would change. Nothing is written until they send that back.
                let Some(seen) = r.value("gesehen") else {
                    let (p, db) = (app.project.clone(), app.store.database().clone());
                    drop(app);
                    let _turn = self.turn()?;
                    let preview = workbook::preview(&p, (name, version), &r.file, &actual, &reach, &db).map_err(refused)?;
                    return Ok((JSON, preview_json(&p, &p.plannings[name].view.0, &preview, &actual)));
                };
                let chosen: Vec<&str> = r.value("nimm").unwrap_or("").split(',').collect();
                let App { project, store, .. } = &mut *app;
                let done = workbook::load(project, (name, version), &r.file, (seen, &chosen), &actual, &reach, &person.name, store).map_err(refused)?;
                let done = app.remember(name, version, person, done);
                drop(app);
                (JSON, self.changed(&done, name, version, person)?)
            }
            ("POST", "/api/veroeffentlichen") => {
                let (name, version) = (value("name")?, &*version()?);
                let mut app = self.app();
                let reach = planning_reach(&app.project, name, person, app.store.database())?;
                let change = change_reach(&app.project, name, person, app.store.database())?;
                let App { project, store, undo, .. } = &mut *app;
                let done = publish(project, name, version, value("stand")?, (&reach, &change), &person.name, store).map_err(refused)?;
                undo.remove(&[name, version, &person.name].map(String::from));
                let done = app.remember(name, base(version), person, done);
                drop(app);
                (JSON, self.changed(&done, name, version, person)?)
            }
            ("POST", "/api/verwerfen") => {
                let (name, version) = (value("name")?, &*version()?);
                let mut app = self.app();
                change_reach(&app.project, name, person, app.store.database())?;
                let App { project, store, .. } = &mut *app;
                let done = discard(project, name, version, &person.name, store).map_err(refused)?;
                let done = app.remember(name, version, person, done);
                drop(app);
                (JSON, self.changed(&done, name, version, person)?)
            }
            ("GET", "/api/protokoll") => {
                let (p, db) = {
                    let app = self.app();
                    (app.project.clone(), app.store.database().clone())
                };
                // It names everybody and says what others planned.
                if !matches!(Rights::of(&p, &person.roles, &person.name, &db), Rights::Everything) {
                    return Err(forbidden("das Protokoll sieht nur, wer die Rolle 'alles' hat"));
                }
                let before = r.value("vor").map_or(Ok(i64::MAX), |v| v.parse().map_err(|_| wrong("'vor' ist kein Zeitpunkt".into())))?;
                let kind = r.value("art").filter(|k| KINDS.contains(k)).unwrap_or("");
                let (lines, more) = protocol::lines(&p.root, Some(&db), before, kind, 500).map_err(wrong)?;
                let line = |l: &Line| list([text(&l.time.to_string()), text(&show_time(l.time)), text(&l.user), text(&l.kind), text(&l.text)]);
                (JSON, format!("{{\"zeilen\":{},\"mehr\":{more}}}", list(lines.iter().map(line))))
            }
            ("GET", "/api/laeufe") => (JSON, self.runs(r, person)?),
            ("POST", "/api/ausfuehren") => {
                if !self.may(person, |r| r.load()) {
                    return Err(forbidden("du hast keine Rechte, Daten zu laden"));
                }
                let load = match (r.value("tabelle"), r.value("bereich")) {
                    (Some(t), _) => Load::Table(t),
                    (_, Some(a)) if a == crate::area::SHARED || self.app().project.areas.contains_key(a) => Load::Area(a),
                    (_, Some(a)) => return Err(wrong(format!("den Bereich '{a}' gibt es nicht"))),
                    _ => Load::All,
                };
                let warnings = self.run("Seite", &person.name, load).map_err(wrong)?;
                (JSON, format!("{{\"hinweise\":{}}}", list(warnings.iter().map(|w| text(w)))))
            }
            ("POST", SHIP) => {
                // Without users this would let every program here replace the model.
                if person.token.is_empty() || !self.may(person, |r| matches!(r, Rights::Everything)) {
                    return Err(forbidden("ausliefern darf nur, wer sich anmeldet und die Rolle 'alles' hat"));
                }
                ("text/plain", self.ship(r, &person.name).map_err(wrong)?)
            }
            ("POST", RELEASE) => (JSON, self.release(r, person)?),
            ("GET", "/api/lieferungen") => (JSON, self.deliveries(person)?),
            ("POST", UPLOAD) => (JSON, self.receive(r, person)?),
            ("POST", TAKE) => (JSON, self.take(r, person)?),
            ("POST", TESTS) => {
                if person.token.is_empty() || !self.may(person, |r| r.test_data()) {
                    return Err(forbidden("Testdaten holen darf nur, wer sich anmeldet und die Rolle 'alles' oder eine mit 'testdaten: ja' hat"));
                }
                ("text/plain", self.test_data(r, &person.name).map_err(wrong)?)
            }
            ("POST", PERSON) => {
                if person.token.is_empty() || !self.may(person, |r| matches!(r, Rights::Everything)) {
                    return Err(forbidden("nach Personen suchen und sie löschen darf nur, wer sich anmeldet und die Rolle 'alles' hat"));
                }
                ("text/plain", self.someone(r, person).map_err(wrong)?)
            }
            // What somebody chose for a page, kept for them alone.
            ("POST", "/api/ansicht") => {
                let (kind, page, name) = (value("art")?, value("seite")?, value("ansicht")?);
                let sent = saved::choice_in(&r.values);
                let mut app = self.app();
                let App { project, store, .. } = &mut *app;
                if !has_page(project, &Rights::of(project, &person.roles, &person.name, store.database()), kind, page) {
                    return Err(hidden("die Seite", page));
                }
                let wish = choice(&sent)?;
                if kind == "bericht" {
                    // What the page cannot show is not kept either.
                    let mut own = project.clone();
                    report_reach(&mut own, page, person, store.database())?;
                    chosen(&own, page, &wish).map_err(wrong)?;
                }
                saved::save(&person.name, kind, page, name, &sent, store).map_err(wrong)?;
                (JSON, "{}".into())
            }
            ("POST", "/api/ansicht_loeschen") => {
                saved::delete(&person.name, value("art")?, value("seite")?, value("ansicht")?, &mut self.app().store).map_err(wrong)?;
                (JSON, "{}".into())
            }
            ("POST", "/api/passwort") => {
                if person.token.is_empty() {
                    return Err(wrong("es gibt keine Nutzer".into()));
                }
                if person.company {
                    return Err(wrong("dein Passwort gehört der Firma und lässt sich nur dort ändern".into()));
                }
                self.sessions.change_password(&self.users, &person.token, &person.name, value("alt")?, value("neu")?).map_err(|e| {
                    self.visits.refused(&person.name, &format!("Passwort nicht geändert: {e}"));
                    wrong(e)
                })?;
                (JSON, "{}".into())
            }
            _ => return Err(("404 Not Found", UNKNOWN.into())),
        })
    }
}

fn file_sum(path: &std::path::Path) -> Result<String, String> {
    crate::build::file_checksum(path).map_err(|e| format!("die hochgeladene Datei ist nicht lesbar: {e}"))
}

/// Something about the server itself. Those who ask may not have signed in, so only its log says what.
fn broken(e: String) -> Failure {
    eprintln!("Anmeldung: {e}");
    ("500 Internal Server Error", "die Nutzer lassen sich gerade nicht lesen. Der Grund steht im Log der Plattform. Wende dich an den Administrator".into())
}

/// What somebody who signs in may know about what went wrong. The rest is for the administrator.
fn told(e: Failed) -> String {
    match e {
        Failed::Refused(m) => m,
        Failed::Unknown(e) => {
            eprintln!("Firmenanmeldung: {e}");
            "die Firmenanmeldung ist falsch eingerichtet oder gerade überlastet. Wende dich an den Administrator".into()
        }
        Failed::Down(e) => {
            eprintln!("Firmenanmeldung: {e}");
            "der Anbieter der Firmenanmeldung antwortet nicht. Versuche es später noch einmal".into()
        }
    }
}

/// A message for somebody who comes from another page.
fn page(message: &str) -> Response {
    let safe: String = message.chars().map(|c| match c {
        '<' => "&lt;".into(),
        '>' => "&gt;".into(),
        '&' => "&amp;".into(),
        c => c.to_string(),
    }).collect();
    let body = format!("<!DOCTYPE html>\n<html lang=\"de\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
        <title>Anmelden</title><link rel=\"stylesheet\" href=\"/app.css\"></head><body class=\"anmeldung\"><main><h2>Anmelden</h2>\
        <p class=\"fehler\">Die Anmeldung hat nicht geklappt: {safe}.</p><p><a href=\"/\">Zurück zur Anmeldung</a></p><p><a href=\"{GO}?neu=ja\">Mit einem anderen Firmenkonto anmelden</a></p></main></body></html>");
    Response { status: "403 Forbidden", kind: "text/html", body: body.into_bytes(), cookie: None, headers: String::new() }
}

fn needed<'a>(r: &'a Request, name: &str) -> Result<&'a str, Failure> {
    r.value(name).ok_or(wrong(format!("die Angabe '{name}' fehlt")))
}

/// The version that is asked for, or this person's draft of it. Drafts of others are theirs.
fn version(r: &Request, person: &Person) -> Result<String, Failure> {
    match needed(r, "version")? {
        v if v.contains('/') => Err(wrong(format!("die Version '{v}' gibt es nicht"))),
        v if r.value("entwurf") == Some("ja") => Ok(draft(v, &person.name)),
        v => Ok(v.to_string()),
    }
}

fn refused(e: Refused) -> Failure {
    match e {
        Refused::Changed(m) => ("409 Conflict", m),
        Refused::Wrong(m) => wrong(m),
        Refused::Basis(c) => wrong(c.why),
    }
}

/// Leaves in the report of `p` only the `Kennzahlen` that this person may see.
fn report_reach(p: &mut Project, name: &str, person: &Person, db: &Database) -> Result<Reach, Failure> {
    let (report, reach) = Rights::of(p, &person.roles, &person.name, db).open(p, name).ok_or_else(|| hidden("den Bericht", name))?;
    p.reports.insert(name.into(), report);
    Ok(reach)
}

/// `zeile` for each `Merkmal` in the rows, `spalte`, which may be empty, and after each `filter`
/// either every `wert`, or every `ausser`, or `von` and `bis`, or `zeitraum` with `bis`, `vor` and `letzte`. After `sortiert`,
/// which may be empty, `sortspalte` for a structure in the columns, `richtung` and `hoechstens`.
fn choice(sent: &[(String, String)]) -> Result<Choice, Failure> {
    let mut out = Choice::default();
    for (n, v) in sent {
        let v = || (v.clone(), 0);
        match (n.as_str(), out.filters.last_mut().map(|f| &mut f.1)) {
            ("zeile", _) => out.rows.get_or_insert_default().push(v().0),
            ("spalte", _) => out.column = Some(Some(v().0).filter(|c| !c.is_empty())),
            ("filter", _) => out.filters.push((v().0, Limit::Values(Vec::new()))),
            ("wert", Some(Limit::Values(all))) => all.push(v()),
            ("ausser", Some(limit @ Limit::Values(_))) if *limit == Limit::Values(Vec::new()) => *limit = Limit::Except(vec![v()]),
            ("ausser", Some(Limit::Except(all))) => all.push(v()),
            ("zeitraum", Some(limit)) => *limit = Limit::Period(Period { of: v(), so_far: false, back: 0, count: 1 }),
            ("bis", Some(Limit::Period(period))) if v().0 == Period::DAY => period.so_far = true,
            ("vor" | "letzte", Some(Limit::Period(period))) => {
                let least = i64::from(n == "letzte");
                let number = Period::number(&v().0, least).ok_or_else(|| wrong(format!("'{n}' ist eine Zahl von {least} bis 1000")))?;
                *(if n == "vor" { &mut period.back } else { &mut period.count }) = number;
            }
            ("von" | "bis", Some(Limit::Period(_))) => return Err(wrong(format!("'{n}' passt nicht zu 'zeitraum'"))),
            ("von", Some(limit)) => *limit = Limit::Range(Some(v()), if let Limit::Range(_, to) = limit { to.take() } else { None }),
            ("bis", Some(limit)) => *limit = Limit::Range(if let Limit::Range(from, _) = limit { from.take() } else { None }, Some(v())),
            ("in", _) => out.unit = Some(v().0),
            ("sortiert", _) => out.sort = Some(Some(Sort { by: v().0, across: None, descending: true, most: None, line: 0 }).filter(|s| !s.by.is_empty())),
            ("sortspalte" | "richtung" | "hoechstens", _) => {
                let Some(Some(sort)) = &mut out.sort else { return Err(wrong(format!("'{n}' braucht 'sortiert' davor"))) };
                let failed = || wrong(format!("'{}' passt nicht zu '{n}'", v().0));
                match n.as_str() {
                    "sortspalte" => sort.across = Some(v().0),
                    "richtung" => sort.descending = match v().0.as_str() { "absteigend" => true, "aufsteigend" => false, _ => return Err(failed()) },
                    _ => sort.most = Some(v().0.parse().ok().filter(|m| (1..=Sort::MAX).contains(m)).ok_or_else(failed)?),
                }
            }
            ("stichtag", _) => {
                let day = jssdb_types::time::parse_date(&v().0);
                out.day = Some(day.ok_or_else(|| wrong(format!("'{}' ist kein Tag wie 2027-01-31", v().0)))?);
            }
            ("wert" | "ausser" | "von" | "bis" | "zeitraum" | "vor" | "letzte", _) => return Err(wrong(format!("'{n}' passt nicht zu dem, was davor steht"))),
            _ => {}
        }
    }
    Ok(out)
}

fn reviewer<'a>(p: &Project, name: &str, person: &'a Person, db: &Database) -> Reviewer<'a> {
    let rights = Rights::of(p, &person.roles, &person.name, db);
    Reviewer { name: &person.name, all: rights.change(p, name) == Reach::All, approves: rights.approve(p, name) }
}

fn planning_reach(p: &Project, name: &str, person: &Person, db: &Database) -> Result<Reach, Failure> {
    let reach = Rights::of(p, &person.roles, &person.name, db).planning(p, name);
    if reach == Reach::Nothing || !p.plannings.contains_key(name) {
        return Err(hidden("die Planung", name));
    }
    Ok(reach)
}

/// Differs whenever the rows of the tables do that `read` names, the model, the rights or the day.
fn state(app: &App, person: &Person, read: impl Fn(&str) -> bool) -> String {
    let mut text = format!("{} {:?} {}", app.print, person.roles, today());
    for (name, t) in app.store.database().tables().filter(|(n, _)| read(n)) {
        // A table without columns has no rows.
        let columns: Vec<u64> = t.columns().iter().map(|c| **c.identity()).collect();
        text.push_str(&format!(" {name} {columns:?}"));
    }
    checksum(text.as_bytes())
}

/// A report reads tables of the model, and entries of the plannings beside it.
fn report_state(app: &App, name: &str, person: &Person) -> String {
    let p = &app.project;
    let plans: Vec<_> = p.reports[name].plans.iter().map(|(n, ..)| Journal::table(n)).collect();
    state(app, person, |t| p.tables.contains_key(t) || plans.iter().any(|j| j == t))
}

/// A planning reads tables of the model, its own entries, and locks, comments and approvals.
fn uploads_state(app: &App, person: &Person) -> String {
    state(app, person, |t| app.project.tables.contains_key(t))
}

fn planning_state(app: &App, name: &str, person: &Person) -> String {
    let (p, own) = (&app.project, Journal::table(name));
    state(app, person, |t| p.tables.contains_key(t) || t == own || [LOCKS, COMMENTS, STEPS].contains(&t))
}

/// What stands beside every page: the last run, the last backup and what there is to see.
fn app_state(app: &App, person: &Person, backup: &str) -> String {
    checksum(format!("{} {backup} {:?}", state(app, person, |t| t == RUNS || t == VIEWS), app.unwritten).as_bytes())
}

/// The part of a planning that this person may change.
fn change_reach(p: &Project, name: &str, person: &Person, db: &Database) -> Result<Reach, Failure> {
    planning_reach(p, name, person, db)?;
    match Rights::of(p, &person.roles, &person.name, db).change(p, name) {
        Reach::Nothing => Err(forbidden("diese Planung kannst du ansehen, aber nicht ändern")),
        reach => Ok(reach),
    }
}

fn step_json(s: &Loaded) -> String {
    let number = |n: i64| n.to_string();
    let w = &s.work;
    list([text(&s.table), text(&w.from), w.read.map_or("null".into(), number), number(s.new), number(s.changed), number(s.removed), number(w.aside),
        number(s.rows), text(&show_millis(w.millis)), text(&s.result), text(&s.message)])
}

/// What the page needs to show what this person may see.
fn overview(app: &App, person: &Person, backup: &str, state: &str) -> String {
    let (p, db) = (&app.project, app.store.database());
    let rights = Rights::of(p, &person.roles, &person.name, db);
    let last = app.unwritten.clone().filter(whole).or_else(|| last_whole(db));
    let zone = TimeZone::system();
    let next = p.schedule.as_ref().and_then(|s| next_due(s, last.as_ref().map_or_else(now, |l| l.begin), &zone));
    // The message can contain values.
    let said = |l: &Past, at: i64| list([text(&show_time(at)), text(&l.result), text(if rights.load() { &l.message } else { "" })]);
    let last = last.map_or("null".into(), |l| said(&l, l.begin));
    let quick = p.schedule.as_ref().and_then(|s| s.quick).map_or("null".into(), |(seconds, _)| {
        list([seconds.to_string(), last_quick(db).map_or("null".into(), |l| said(&l, l.end))])
    });
    let next = next.map_or("null".into(), |t| text(&show_time(t)));
    let root = p.root.canonicalize().unwrap_or_else(|_| p.root.clone());
    let name = root.file_name().map_or("JSSDB".into(), |n| n.to_string_lossy());
    let planning = |(n, plan): (&String, &crate::model::Planning)| {
        let versions = list(plan.writable().map(text));
        let scenarios: Vec<_> = plan.scenarios.iter().map(|(s, base)| format!("{}:{}", text(s), text(base))).collect();
        let change = rights.change(p, n);
        let (some, all) = (change != Reach::Nothing, change == Reach::All);
        let input = |i: &Input| {
            let default = i.default.as_ref().map_or("", |d| &d.0);
            // People type a comma, the model has a point.
            let number = matches!(i.ty.ty, DataType::Float64) || matches!(i.ty.meaning, Meaning::Decimal(_));
            format!("[{},{}]", text(&i.label), text(&if number { default.replace('.', ",") } else { default.into() }))
        };
        let functions = p.functions.iter().filter(|(_, f)| f.planning.0 == *n);
        let functions = list(functions.map(|(name, f)| format!("[{},{},{}]", text(name), text(&f.label), list(f.inputs.iter().map(input)))));
        format!(
            "{{\"name\":{},\"titel\":{},\"versionen\":{versions},\"szenarien\":{{{}}},\"aendern\":{some},\"uebernehmen\":{all},\"funktionen\":{functions}{}}}",
            text(n), text(&plan.title), scenarios.join(","), if plan.foresight.is_some() { ",\"prognose\":true" } else { "" })
    };
    // Tiles that somebody may not see are left out, and so are pages without any others.
    // What somebody may not see is not named here either.
    let areas = |folder: &str, kind: &str, seen: Vec<&String>| {
        let labels = seen.into_iter().filter_map(|n| Some((n, p.areas.get(p.area(folder, n)?)?)));
        labels.map(|(n, a)| format!("{}:{}", text(&format!("{kind}/{n}")), text(&a.label))).collect::<Vec<_>>()
    };
    let tiles = |(n, o): (&String, &Overview)| {
        let seen: Vec<_> = o.tiles.iter().filter(|t| rights.report(p, &t.report.0) != Reach::Nothing).map(|t| {
            let show = match t.show {
                Show::Chart(c) => c.name(),
                Show::Total => "zahl",
                Show::Table => "tabelle",
                Show::Usual => p.reports[&t.report.0].chart.map_or("tabelle", Chart::name),
            };
            let own = t.filters.iter().flat_map(|(f, _, limit)| std::iter::once(("filter", f.clone())).chain(limit.sent())).map(|(n, v)| list([text(n), text(&v)]));
            list([text(&t.report.0), text(show), t.wide.to_string(), t.title.as_ref().map_or("null".into(), |t| text(t)), list(own)])
        }).collect();
        let filters = o.filters.iter().map(|(f, _)| list([text(f), text(trait_label(p, f)), text(filter_kind(p, f)), periods(p, f)]));
        (!seen.is_empty()).then(|| list([text(n), text(&o.title), list(seen), list(filters), if o.any_day { text(&jssdb_types::time::format_date(today())) } else { "null".into() }]))
    };
    format!(
        "{{\"zustand\":\"{state}\",\"farben\":\"{}\",\"name\":{},\"firma\":{},\"nutzer\":{},\"protokoll\":{},\"freigabe\":{},\"laden\":{},\"hochladen\":{},\"sicherung\":{},\"paket\":{},\"neuer\":{},\"letzter\":{last},\"naechster\":{next},\"neue_zeilen\":{quick},\"uebersichten\":{},\"berichte\":{},\"planungen\":{},\"ansichten\":{},\"bereiche\":{{{}}}}}",
        colours(p),
        text(&name),
        person.company,
        if person.token.is_empty() { "null".into() } else { text(&person.name) },
        matches!(rights, Rights::Everything),
        !person.token.is_empty() && { let t = Transport::of(&p.root); t.may_release(&person.name) || t.releases() && matches!(rights, Rights::Everything) },
        rights.load(),
        !person.token.is_empty() && p.tables.iter().any(|(n, t)| upload::takes(t) && rights.upload(n)),
        if rights.load() { backup } else { "null" },
        // The pages name commands for the server, and those of the package for Linux need the project.
        if rights.load() && in_package() { text(&admin::project_name(&p.root)) } else { "null".into() },
        // For those who can do something about it.
        newer().filter(|_| matches!(rights, Rights::Everything)).map_or("null".into(), |(n, page)| list([text(&n), text(&page)])),
        list(p.overviews.iter().filter_map(tiles)),
        list(p.reports.iter().filter(|(n, _)| rights.report(p, n) != Reach::Nothing).map(|(n, r)| list([text(n), text(&r.title)]))),
        list(p.plannings.iter().filter(|(n, _)| rights.planning(p, n) != Reach::Nothing).map(planning)),
        list(saved::of(&person.name, db).iter().filter(|s| has_page(p, &rights, &s.kind, &s.page)).map(|s| {
            let choice = saved::pairs(&s.choice);
            list([text(&s.kind), text(&s.page), text(&s.name), list(choice.iter().map(|(n, v)| list([text(n), text(v)])))])
        })),
        [
            areas("uebersichten", "uebersicht", p.overviews.iter().filter(|(_, o)| o.tiles.iter().any(|t| rights.report(p, &t.report.0) != Reach::Nothing)).map(|o| o.0).collect()),
            areas("berichte", "bericht", p.reports.keys().filter(|n| rights.report(p, n) != Reach::Nothing).collect()),
            areas("planungen", "planung", p.plannings.keys().filter(|n| rights.planning(p, n) != Reach::Nothing).collect()),
        ].concat().join(","))
}

/// Whether somebody may open a report or an overview.
fn has_page(p: &Project, rights: &Rights, kind: &str, page: &str) -> bool {
    match kind {
        "bericht" => rights.report(p, page) != Reach::Nothing,
        "uebersicht" => p.overviews.get(page).is_some_and(|o| o.tiles.iter().any(|t| rights.report(p, &t.report.0) != Reach::Nothing)),
        _ => false,
    }
}

/// Whether `host` from a request names this computer itself, with a port or without.
fn is_this_computer(host: &str) -> bool {
    let (name, port) = host.split_once(':').unwrap_or((host, "80"));
    ["127.0.0.1", "localhost"].contains(&name) && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// The colours that the project chose for its pages.
fn colours(p: &Project) -> &'static str {
    p.colours.unwrap_or(COLOURS[0])
}

fn label(p: &Project, f: &Field) -> String {
    text(trait_label(p, &f.name))
}

/// The heading of a `Kennzahl` of a view, with its unit.
fn unit(p: &Project, view: &str, f: &Field) -> String {
    text(&measure_label(p, view, &[], &f.name))
}

/// How many changes of a file the page lists, and how many that others have made meanwhile.
const MAX_SHOWN: usize = 200;

/// What a file would change: `[[Merkmale], before, after, whether nothing was there]`, and for what others
/// have changed `[[Merkmale], in the file at first, now, after, cell]`.
fn preview_json(p: &Project, view: &str, v: &workbook::Preview, actual: &Actual) -> String {
    let number = |n: Option<i64>| text(&n.map_or(String::new(), |n| show_measure(&v.measure, &Value::Int64(n))));
    let key = |c: &workbook::Change| list(v.traits.iter().zip(&c.key).zip(&actual.texts).map(|((f, k), t)| text(&show_with(f, k, t))));
    let (theirs, own): (Vec<_>, Vec<_>) = v.changes.iter().partition(|c| c.conflict.is_some());
    format!("{{\"vorschau\":{{\"stand\":{},\"merkmale\":{},\"kennzahl\":{},\"anzahl\":{},\"werte\":{},\"geaendert\":{},\"konflikte\":{},\"hinweise\":{}}}}}",
        text(&v.print), list(v.traits.iter().map(|f| label(p, f))), unit(p, view, &v.measure), own.len(),
        list(own.iter().take(MAX_SHOWN).map(|c| list([key(c), number(c.before), number(Some(c.after)), c.fresh.to_string()]))),
        theirs.len(),
        list(theirs.iter().take(MAX_SHOWN).map(|c| list([key(c), number(c.conflict), number(Some(c.before.unwrap_or(0))), number(Some(c.after)), text(&c.place)]))),
        text(v.notes.trim()))
}

/// `[shown, value to send back]`, where the second is null for an empty `Merkmal`.
fn trait_value(f: Option<&Field>, v: &Value, texts: Option<&HashMap<String, String>>) -> String {
    match (f, texts) {
        (Some(f), Some(t)) if *v != Value::Null => format!("[{},{}]", text(&show_with(f, v, t)), text(&f.show(v))),
        _ => "[\"(leer)\",null]".into(),
    }
}

/// Texts and yes or no have no range that people would ask for, nor has a hierarchy. Empty for the days of a course.
fn filter_kind(p: &Project, of: &str) -> &'static str {
    if p.hierarchies.contains_key(of) {
        return "knoten";
    }
    match p.traits.get(of).map(|t| t.ty.ty) {
        None => "",
        Some(DataType::Int64) => "bereich",
        Some(_) => "werte",
    }
}

/// Periods that readers choose from in a filter, each with what to send for it.
fn periods(p: &Project, of: &str) -> String {
    let one = |(label, limit): (String, Limit)| list([text(&label), list(limit.sent().iter().map(|(n, v)| list([text(n), text(v)])))]);
    list(Period::offered(p, of, today()).into_iter().map(one))
}

/// The `Merkmale` of a report: name, label, where it stands now, and how one can filter by it.
fn report_traits(p: &Project, name: &str, shown: &Report) -> String {
    let of = &p.reports[name];
    list(of.rows.iter().chain(&of.column).chain(&of.more).map(|(t, _)| {
        let place = if let Some(at) = shown.rows.iter().position(|r| r.0 == *t) { at.to_string() }
            else if shown.column.as_ref().is_some_and(|c| c.0 == *t) { "\"spalte\"".into() } else { "null".into() };
        list([text(t), text(trait_label(p, t)), place, text(filter_kind(p, t)), periods(p, t)])
    }))
}

/// What the rows can be sorted by, each with the column of a structure, or nothing, and its label.
fn orders(p: &Project, shown: &Report, r: &Pivot) -> Vec<String> {
    let columns: Vec<_> = match shown.column.as_ref().and_then(|c| p.structures.get(&c.0)) {
        Some(s) => s.lines.iter().map(|l| Some((&l.name, &l.label))).collect(),
        None => vec![None],
    };
    let one = |f: &Field, column: Option<(&String, &String)>| {
        let by = Sort { by: f.name.clone(), across: column.map(|c| c.0.clone()), descending: true, most: None, line: 0 };
        sortable(p, &Report { sort: Some(by), ..shown.clone() }).ok()?;
        let label = measure_label(p, &shown.view.0, &shown.computed, &f.name);
        let label = column.map_or(label.clone(), |(_, of)| if r.measures.len() == 1 { of.clone() } else { format!("{of} {label}") });
        Some(list([text(&f.name), text(column.map_or("", |c| c.0)), text(&label)]))
    };
    columns.into_iter().flat_map(|c| r.measures.iter().filter_map(move |f| one(f, c))).collect()
}

/// What limits a report in short, and as a whole if that is more.
fn filters_json(p: &Project, r: &Report) -> String {
    let (short, whole) = (filters_text(p, r, true), filters_text(p, r, false));
    let more = if short == whole { "null".into() } else { text(&whole.join(" · ")) };
    format!("\"filter_ganz\":{more},\"filter\":{}", list(short.iter().map(|f| text(f))))
}

/// The limits of all lights, each with what they are for. Nothing if no cell can have one.
fn lights_json(p: &Project, shown: &Report, r: &Pivot) -> String {
    let all = if r.has_lights() { lights_text(p, shown) } else { Vec::new() };
    list(all.iter().map(|(of, limits)| list([text(of), text(limits)])))
}

/// For each line with lights one letter for each of its cells: `g`reen, `y`ellow, `r`ed, or `-`.
fn lit_json(r: &Pivot) -> String {
    if !r.has_lights() {
        return "{}".into();
    }
    let letter = |l: Option<Colour>| match l {
        Some(Colour::Green) => 'g',
        Some(Colour::Yellow) => 'y',
        Some(Colour::Red) => 'r',
        None => '-',
    };
    let line = |(n, (_, cells)): (usize, &(Vec<Value>, Vec<Value>))| {
        let all: String = (0..cells.len()).map(|c| letter(r.light(n, c))).collect();
        all.contains(|c| c != '-').then(|| format!("\"{n}\":\"{all}\""))
    };
    format!("{{{}}}", r.lines.iter().enumerate().filter_map(line).collect::<Vec<_>>().join(","))
}

/// Which cells lead to single rows: for each of a line, and the lines that have none.
fn open_json(p: &Project, shown: &Report, r: &Pivot) -> String {
    documents::open(p, shown, r).map_or("null".into(), |(cells, without)| {
        format!("{{\"zellen\":{},\"ohne\":{}}}", list(cells.iter().map(bool::to_string)), list(without.iter().map(usize::to_string)))
    })
}

fn documents_json(p: &Project, d: &Documents) -> String {
    let r = &d.rows;
    let line = |(n, (keys, cells)): (usize, &(Vec<Value>, Vec<Value>))| {
        format!("[{},{}]", list(r.head(keys).iter().map(|k| text(k))), list((0..cells.len()).map(|c| text(&r.cell(n, c)))))
    };
    let texts = |all: &[String]| list(all.iter().map(|t| text(t)));
    format!("{{\"zu\":{},\"hinweise\":{},\"merkmale\":{},\"kennzahlen\":{},\"anzahl\":{},\"summen\":{},\"daten\":{}}}",
        texts(&d.about), texts(&d.notes), list(r.rows.iter().map(|f| label(p, f))),
        list(r.measures.iter().map(|f| text(&measure_label(p, &d.report.view.0, &[], &f.name)))),
        d.count, texts(&d.sums), list(r.lines.iter().enumerate().map(line)))
}

fn report_json(p: &Project, name: &str, shown: &Report, r: &Pivot, state: &str) -> String {
    let view = &shown.view.0;
    let line = |(i, (keys, cells)): (usize, &(Vec<Value>, Vec<Value>))| {
        let is_sum = keys.len() < r.rows.len();
        let keys = list(r.head(keys).iter().map(|k| text(k)));
        let cells = list((0..cells.len()).map(|c| text(&r.cell(i, c))));
        let place = r.places.get(i).map_or(String::new(), |(level, node)| format!(",{level},{node}"));
        format!("[{keys},{cells},{is_sum}{place}]")
    };
    format!(
        "{{\"zustand\":\"{state}\",\"titel\":{},\"merkmale\":{},{},\"zeilen\":{},\"spalte\":{},\"werte\":{},\"kennzahlen\":{},\"daten\":{},\"hierarchie\":{},\"struktur\":{},\"uebrige\":{},\"diagramm\":{},\"achsen\":{},\"namen\":{},\"sortierung\":{},\"umrechnung\":{},\"stichtag\":{},\"ampeln\":{},\"lichter\":{},\"belege\":{}}}",
        text(&shown.title),
        report_traits(p, name, shown),
        filters_json(p, shown),
        list(r.rows.iter().map(|f| label(p, f))),
        r.column.as_ref().map_or("null".into(), |c| label(p, c)),
        list(r.across.iter().map(|v| text(&r.over(v)))),
        list(r.measures.iter().map(|f| text(&measure_label(p, view, &shown.computed, &f.name)))),
        list(r.lines.iter().enumerate().map(line)),
        r.hierarchy.map_or("null".into(), |at| at.to_string()),
        r.structure,
        r.rest.map_or("null".into(), |at| at.to_string()),
        shown.chart.map_or("null".into(), |c| text(c.name())),
        list(axes(shown, &r.measures).iter().map(|a| a.map_or("null".into(), |a| a.to_string()))),
        list(orders(p, shown, r)),
        shown.sort.as_ref().map_or("null".into(), |s| {
            list([text(&s.by), text(if s.descending { "absteigend" } else { "aufsteigend" }), s.most.map_or("null".into(), |n| n.to_string()), text(s.across.as_deref().unwrap_or(""))])
        }),
        // The unit now, and all that the model names.
        p.reports.get(name).and_then(|r| r.convert.as_ref()).map_or("null".into(), |c| {
            list([text(shown.convert.as_ref().map_or("", |c| &c.to[0].0)), list(c.to.iter().map(|t| text(&t.0)))])
        }),
        // Only if one can choose another one.
        if shown.any_day { text(&jssdb_types::time::format_date(shown.day.unwrap_or_else(today))) } else { "null".into() },
        lights_json(p, shown, r),
        lit_json(r),
        open_json(p, shown, r),
    )
}

fn mask_json(p: &Project, view: &str, m: &Mask) -> String {
    let looking = |c: &Cell, look: Option<&Look>| {
        let measure = look.and_then(|l| l.places).map_or(m.measure.clone(), |s| crate::model::Type::decimal(s).field("", true));
        let number = |v: Option<i64>| text(&v.map_or(String::new(), |v| show_measure(&measure, &Value::Int64(v))));
        let more = match (c.draft, c.fixed) {
            (false, false) => "",
            (true, false) => ",true",
            (false, true) => ",false,true",
            (true, true) => ",true,true",
        };
        // Without a `*` the sum would look as if there was nothing below it.
        let own = look.and_then(|l| l.unit.as_ref()).filter(|_| c.unit != CellUnit::Several && (c.actual.is_some() || c.plan.is_some()));
        let unit = match c.unit {
            _ if let Some(own) = own => format!("{}{}", if more.is_empty() { ",false,false," } else { "," }, text(own)),
            CellUnit::Same => String::new(),
            CellUnit::One(i) => format!("{}{}", if more.is_empty() { ",false,false," } else if c.fixed { "," } else { ",false," }, text(&m.units[i])),
            CellUnit::Several => r#","*""#.into(),
        };
        format!("[{},{}{more}{unit}]", number(c.actual), number(c.plan))
    };
    let cell = |c: &Cell| looking(c, None);
    let shown = |keys: &[Value]| m.rows.iter().zip(keys).zip(&m.texts).map(|((f, v), t)| trait_value(Some(f), v, Some(t))).collect::<Vec<_>>();
    let line = |(keys, cells, sum): &(Vec<Value>, Vec<Cell>, Cell), more: &str| {
        format!("[{},{},{}{more}]", list(shown(keys)), list(cells.iter().map(cell)), cell(sum))
    };
    let lines = match &m.hierarchy {
        None => list(m.lines.iter().map(|l| line(l, ""))),
        Some((_, places)) => list(places.iter().map(|place| match place {
            Place::Line(i, level) => line(&m.lines[*i], &format!(",{level},false")),
            Place::Node(n) => {
                let mut keys = shown(&n.before);
                keys.push(format!("[{},{{\"knoten\":{}}}]", text(&n.label), text(&n.name)));
                keys.resize(m.rows.len(), "[\"Summe\",{\"alle\":true}]".into());
                format!("[{},{},{},{},true]", list(keys), list(n.cells.iter().map(|c| looking(c, n.look.as_ref()))), looking(&n.total, n.look.as_ref()), n.level)
            }
        })),
    };
    format!(
        "{{\"zeilen\":{},\"spalte\":{},\"werte\":{},\"kennzahl\":{},\"daten\":{},\"summen\":{},\"gesamt\":{},\"stand\":\"{}\",\"struktur\":{},\"hierarchie\":{}}}",
        list(m.rows.iter().map(|f| label(p, f))),
        m.column.as_ref().map_or("null".into(), |c| label(p, c)),
        list(m.across.iter().map(|v| trait_value(m.column.as_ref(), v, m.texts.last()))),
        unit(p, view, &m.measure),
        lines,
        list(m.totals.0.iter().map(cell)),
        cell(&m.totals.1),
        m.state,
        m.structured,
        m.hierarchy.as_ref().map_or("null".into(), |(at, _)| at.to_string()),
    )
}
