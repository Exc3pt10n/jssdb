//! Who may sign in: names, hashed passwords and roles in a file that never belongs into Git,
//! and the sessions of those who did.

use crate::disk::Reason;
use crate::company::{Checked, Company, Failed, Found, Gate, Way};
use crate::model::is_name;
use crate::openid::{Begun, Seen};
use crate::protocol::note;
use crate::tries::{Counter, Devices, From, Limits, Tries, of_address};
use crate::yaml::{self, Value};
use aws_lc_rs::digest::{SHA256, digest};
use argon2::{Argon2, Params};
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

const FILE: &str = "nutzer.yaml";
pub const MIN_PASSWORD: usize = 12;
/// Hashing takes longer the longer the password is.
const MAX_PASSWORD: usize = 200;
const SESSION: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_SESSIONS: usize = 10_000;
/// For one person, on several computers and after closing the browser.
const MAX_OWN: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    /// As Argon2 writes it, with its parameters and salt.
    pub hash: String,
    pub roles: Vec<String>,
}

/// The users of a project. Without the file nobody has to sign in.
#[derive(Clone, Debug)]
pub struct Users {
    dir: PathBuf,
}

/// How somebody is called who signs in: like a person or an address, in lower case.
pub fn user_name(text: &str) -> Option<String> {
    let name = text.trim().to_lowercase();
    let fits = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '@');
    (!name.is_empty() && name.chars().count() <= 60 && name.chars().all(fits)).then_some(name)
}

/// The same for what somebody types. Windows shows people their name with that of the domain.
fn typed_name(text: &str) -> Option<String> {
    user_name(text.rsplit('\\').next().unwrap_or(text))
}

impl Users {
    pub fn of(project: &Path) -> Users {
        Users { dir: project.join("zugang") }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// Everybody, or `None` if there is no file. One that cannot be understood is an error, so
    /// that nobody gets in by breaking it.
    pub fn read(&self) -> Result<Option<BTreeMap<String, User>>, String> {
        let failed = |m: String| format!("{}: {m}", self.file().display());
        let text = match fs::read_to_string(self.file()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            text => text.map_err(|e| failed(e.to_string()))?,
        };
        let node = yaml::parse(&text).map_err(|(line, m)| failed(format!("Zeile {line}: {m}")))?;
        let Value::Map(entries) = node.value else { return Err(failed("keine Liste von Nutzern".into())) };
        let mut users = BTreeMap::new();
        for (key, node) in entries {
            if key == "nutzer" {
                let Value::Map(all) = node.value else { return Err(failed("keine Liste von Nutzern".into())) };
                for (name, node) in all {
                    let user = user(node.value).ok_or_else(|| failed(format!("die Angaben zu '{name}' sind unvollständig")))?;
                    users.insert(name, user);
                }
            }
        }
        Ok(Some(users))
    }

    /// Change the users, one change after the other also between programs. `who` does it, which the
    /// protocol says first, so that no change can be without its line.
    pub fn change<T>(&self, who: &str, f: impl FnOnce(&mut BTreeMap<String, User>) -> Result<T, String>) -> Result<T, String> {
        guarded(&self.dir, || {
            let mut users = self.read()?.unwrap_or_default();
            let before = users.clone();
            let done = f(&mut users)?;
            for line in changes(&before, &users) {
                note(&self.dir, who, "rechte", &line)?;
            }
            let mut text = String::from("# Geschrieben von 'jssdb app nutzer'. Gehört nicht in Git.\nnutzer: {\n");
            for (name, u) in &users {
                text.push_str(&format!("  \"{name}\": {{passwort: \"{}\", rollen: [{}]}},\n", u.hash, u.roles.join(", ")));
            }
            // Alone at the start of a line, the bracket is no valid YAML.
            text.push_str(" }\n");
            write_private(&self.dir, FILE, &text)?;
            Ok(done)
        })
    }
}

/// What is different about the users, in words.
fn changes(old: &BTreeMap<String, User>, new: &BTreeMap<String, User>) -> Vec<String> {
    let mut out = Vec::new();
    for (name, u) in new {
        let roles = u.roles.join(", ");
        match old.get(name) {
            None => out.push(format!("Nutzer '{name}' angelegt, Rollen: {roles}")),
            Some(o) => {
                if o.roles != u.roles {
                    out.push(format!("Nutzer '{name}': Rollen jetzt {roles}, vorher {}", o.roles.join(", ")));
                }
                if o.hash != u.hash {
                    out.push(format!("Nutzer '{name}': neues Passwort"));
                }
            }
        }
    }
    out.extend(old.iter().filter(|(n, _)| !new.contains_key(*n)).map(|(n, u)| format!("Nutzer '{n}' gelöscht, Rollen waren: {}", u.roles.join(", "))));
    out
}

/// The file that `guarded` locks.
pub const LOCK: &str = "sperre";

/// Do something in the folder with the secrets while no other program does. Makes the folder if
/// there is none.
pub fn guarded<T>(dir: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let failed = |e: io::Error| format!("{}: {}", dir.display(), e.reason());
    if !dir.is_dir() {
        create_private_dir(dir).map_err(failed)?;
    }
    // Passwords do not belong into Git, whatever the project ignores.
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        // Empty, it would let everything in.
        fs::write(&ignore, "*\n").inspect_err(|_| drop(fs::remove_file(&ignore))).map_err(failed)?;
    }
    let lock = patiently(|| File::create(dir.join(LOCK))).map_err(failed)?;
    lock.lock().map_err(failed)?;
    f()
}

/// Refuse to work as administrator in a folder that another account can change. It could have put links
/// there, and the administrator would overwrite whatever they lead to. The files would also belong to
/// the administrator afterwards, so that the platform could not use them any longer.
#[cfg(target_os = "linux")]
pub fn refuse_foreign(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let owner = |p: &Path| fs::metadata(p).map(|m| m.uid());
    if owner(Path::new("/proc/self")).ok() != Some(0) {
        return Ok(());
    }
    let whole = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Whoever owns a folder above can put another one in this place. What does not exist is made in the one above.
    let real = whole.ancestors().find_map(|p| p.canonicalize().ok()).unwrap_or_default();
    match whole.ancestors().chain(real.ancestors()).find_map(|p| Some((p, owner(p).ok().filter(|o| *o != 0)?))) {
        None => Ok(()),
        Some((folder, owner)) => Err(format!(
            "der Ordner {} gehört nicht root, sondern dem Konto mit der Nummer {owner}. Führe den Befehl unter diesem Konto aus: \
             su -s /bin/sh KONTO -c 'jssdb app ...'", folder.display())),
    }
}
#[cfg(not(target_os = "linux"))]
pub fn refuse_foreign(_: &Path) -> Result<(), String> {
    Ok(())
}

/// Write a file that only its owner can read. It takes the place of the old one in one step.
pub fn write_private(dir: &Path, name: &str, text: &str) -> Result<(), String> {
    let new = dir.join(name).with_extension("neu");
    let write = |mut file: File| file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
    let done = patiently(|| create_private(&new)).and_then(write).and_then(|()| patiently(|| fs::rename(&new, dir.join(name))));
    done.map_err(|e| {
        let _ = fs::remove_file(&new);
        format!("{}: {}", dir.display(), e.reason())
    })
}

/// On Windows, nobody may write, move or replace a file while another program reads it and does not allow that, as
/// virus scanners can. So try for two seconds before it is an error.
pub fn patiently<T>(mut act: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    /// Access denied, which also stands for a file in use when moving, and a sharing violation.
    const IN_USE: [i32; 2] = [5, 32];
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match act() {
            Err(e) if cfg!(windows) && e.raw_os_error().is_some_and(|c| IN_USE.contains(&c)) && Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            done => return done,
        }
    }
}

/// Add to the end of a file that only its owner can read. Lines of before never change.
pub fn append_private(dir: &Path, name: &str, text: &str) -> Result<(), String> {
    let path = dir.join(name);
    let failed = |e: io::Error| format!("{}: {}", path.display(), e.reason());
    let mut file = patiently(|| if path.exists() { fs::OpenOptions::new().read(true).append(true).open(&path) } else { create_private(&path) }).map_err(failed)?;
    let before = file.metadata().map_err(failed)?.len();
    // A crash can leave half a line, which must not spoil the next one.
    let mut last = *b"\n";
    if before > 0 {
        file.seek(SeekFrom::End(-1)).and_then(|_| file.read_exact(&mut last)).map_err(failed)?;
    }
    let text = if last[0] == b'\n' { text.to_string() } else { format!("\n{text}") };
    file.write_all(text.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| {
        // Otherwise it might say something that was refused.
        let _ = file.set_len(before);
        failed(e)
    })
}

fn user(v: Value) -> Option<User> {
    let Value::Map(entries) = v else { return None };
    let (mut hash, mut roles) = (None, None);
    for (key, node) in entries {
        match (key.as_str(), node.value) {
            ("passwort", Value::Text(t)) => hash = Some(t),
            ("rollen", Value::List(items)) => {
                let name = |n: yaml::Node| match n.value {
                    Value::Text(t) if is_name(&t) => Some(t),
                    _ => None,
                };
                roles = Some(items.into_iter().map(name).collect::<Option<Vec<_>>>()?);
            }
            _ => return None,
        }
    }
    Some(User { hash: hash?, roles: roles? })
}

#[cfg(unix)]
pub fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = fs::remove_file(path);
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}
#[cfg(unix)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}
/// Elsewhere the folder of the project decides who can read it.
#[cfg(not(unix))]
pub fn create_private(path: &Path) -> io::Result<File> {
    File::create(path)
}
#[cfg(not(unix))]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

pub fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| format!("keine Zufallszahlen: {e}"))?;
    Ok(bytes)
}

/// A secret that needs no escaping anywhere.
pub fn random_text() -> Result<String, String> {
    Ok(random::<32>()?.iter().map(|b| format!("{b:02x}")).collect())
}

/// A password nobody can guess, without characters that look alike.
pub fn new_password() -> Result<String, String> {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let letters: Vec<char> = random::<20>()?.iter().map(|b| char::from(LETTERS[usize::from(b % 32)])).collect();
    Ok(letters.chunks(5).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-"))
}

/// Passwords that many people have, with a note about where they come from.
const FREQUENT: &str = include_str!("haeufige-passwoerter.txt");

/// Whether somebody who knows the name and the program would try this soon.
fn is_easy(name: &str, password: &str) -> bool {
    let low = password.to_lowercase();
    let sum: String = digest(&SHA256, low.as_bytes()).as_ref()[..6].iter().map(|b| format!("{b:02x}")).collect();
    let mut rest = low;
    for word in [name, "jssdb", "jansesoft", "passwort", "password", "kennwort"] {
        rest = rest.replace(word, "");
    }
    rest.retain(char::is_alphanumeric);
    // Long enough in itself, but not with much besides these words, or only a few different characters.
    rest.chars().count() < 6 || rest.chars().collect::<HashSet<_>>().len() < 4 || FREQUENT.lines().any(|l| l == sum)
}

pub fn hash(password: &str) -> Result<String, String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!("das Passwort braucht mindestens {MIN_PASSWORD} Zeichen"));
    }
    if password.len() > MAX_PASSWORD {
        return Err("das Passwort ist zu lang".into());
    }
    let hash = Argon2::default().hash_password(password.as_bytes()).map_err(|e| e.to_string())?;
    Ok(hash.to_string())
}

fn is_right(password: &str, hash: &str) -> bool {
    password.len() <= MAX_PASSWORD
        && PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

struct Session {
    user: String,
    by: By,
    since: Instant,
}

/// How somebody has signed in.
enum By {
    /// With this hash at that time. A new password ends all older sessions.
    Password(String),
    /// With the account of the company. Locked while the directory is asked.
    Company(Arc<Mutex<Checked>>),
}

/// Somebody who signs in at a provider.
struct Away {
    begun: Begun,
    /// A secret of the browser. Another one cannot come back in its place.
    browser: String,
    since: Instant,
    /// Where the browser is.
    address: IpAddr,
}
/// For signing in at the provider.
const AWAY: Duration = Duration::from_secs(10 * 60);
/// Of more, the oldest is forgotten.
const MAX_AWAY: usize = 10_000;
/// The same for one address, which a whole company can share.
const MAX_AWAY_ADDRESS: usize = 1_000;

/// Everybody who is signed in. Ends with the program.
pub struct Sessions {
    open: Mutex<HashMap<String, Session>>,
    hashers: Hashers,
    checking: Checking,
    tries: Arc<Tries>,
    devices: Devices,
    gate: Arc<Gate>,
    seen: Arc<Seen>,
    /// Who is at the provider right now, by what they have to bring back.
    away: Mutex<HashMap<String, Away>>,
    /// Checked for unknown names, which then take as long as known ones.
    nobody: String,
}

/// The names whose passwords are being checked. For one name it goes one after the other, so that
/// each try knows how the one before it ended.
#[derive(Default)]
struct Checking {
    names: Mutex<HashSet<String>>,
    less: Condvar,
}

/// The right to check a password for a name, until it is dropped.
struct Turn<'a>(&'a Checking, &'a str);

impl Checking {
    fn names(&self) -> MutexGuard<'_, HashSet<String>> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn<'a>(&'a self, name: &'a str) -> Turn<'a> {
        let mut names = self.less.wait_while(self.names(), |n| n.contains(name)).unwrap_or_else(PoisonError::into_inner);
        names.insert(name.into());
        Turn(self, name)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.names().remove(self.1);
        self.0.less.notify_all();
    }
}

type Work = Box<dyn FnOnce() + Send>;

/// Threads that check and make hashes, in order of arrival. Each hash takes a core and 19 MB. If
/// the threads of the connections did it, each of them could keep that memory for the next one.
struct Hashers(mpsc::Sender<Work>);

impl Hashers {
    fn new() -> Result<Hashers, String> {
        let (send, work) = mpsc::channel::<Work>();
        let work = Arc::new(Mutex::new(work));
        for _ in 0..places() {
            let work = work.clone();
            let next = move || work.lock().unwrap_or_else(PoisonError::into_inner).recv();
            // Ends with the sender.
            std::thread::Builder::new().name("passwort".into()).spawn(move || while let Ok(f) = next() { f() }).map_err(|e| e.to_string())?;
        }
        Ok(Hashers(send))
    }

    fn run<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        let (send, answer) = mpsc::channel();
        let failed = |_| "das Passwort ließ sich nicht prüfen".to_string();
        // A panic in one must not cost the thread. Without an answer the password counts as wrong.
        let work = move || drop(catch_unwind(AssertUnwindSafe(|| send.send(f()))));
        self.0.send(Box::new(work)).map_err(|_| failed(mpsc::RecvError))?;
        answer.recv().map_err(failed)
    }
}

/// How many passwords to check at the same time: one core stays for the others, and all together
/// take at most a sixteenth of the memory.
fn places() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let each = u64::from(Params::DEFAULT_M_COST) * 1024;
    let fit = jssdb_hardware::memory().map_or(1, |m| m / 16 / each);
    cores.saturating_sub(1).min(usize::try_from(fit).unwrap_or(usize::MAX)).max(1)
}

pub const WRONG: &str = "Name oder Passwort stimmt nicht";

impl Sessions {
    pub fn new(devices: Devices) -> Result<Sessions, String> {
        let nobody = hash(&new_password()?)?;
        Ok(Sessions { open: Mutex::default(), hashers: Hashers::new()?, checking: Checking::default(), tries: Arc::default(), devices, gate: Arc::default(), seen: Arc::default(), away: Mutex::default(), nobody })
    }

    fn open(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the browser of somebody who has just signed in with this name keeps from now on.
    pub fn remember(&self, from: &From, name: &str) -> Result<String, String> {
        self.devices.remember(from.devices, &typed_name(name).ok_or(WRONG)?)
    }

    /// Strangers from an address with very many wrong passwords have to wait, whatever names they try.
    fn address(&self, from: &From, name: &str) -> Option<Counter> {
        (!self.devices.is_known(from, name)).then(|| of_address(from))
    }

    /// Whether the password is right. The same answer for a wrong name and a wrong password. `turn` is for whom it goes one after the other.
    fn verify(&self, users: &BTreeMap<String, User>, name: &str, password: &str, turn: &str, limits: &Limits, address: Option<Counter>) -> Result<(), String> {
        let _turn = self.checking.turn(turn);
        // Counted before the answer. Whoever has to wait costs nothing.
        let counted = self.tries.count(limits)?;
        let user = users.get(name);
        let (typed, hash, exists, tries) = (password.to_string(), user.map_or(&self.nobody, |u| &u.hash).clone(), user.is_some(), self.tries.clone());
        // The address is looked at only now, because many can have come at once, and a whole company with right passwords must not wait.
        let right = self.hashers.run(move || {
            address.as_ref().map_or(Ok(()), |a| tries.check(a))?;
            let right = is_right(&typed, &hash) && exists;
            if let Some(a) = address.filter(|_| !right) {
                tries.wrong(&a);
            }
            Ok(right)
        })?;
        match right {
            Ok(true) => self.tries.right(&counted),
            Ok(false) => return Err(WRONG.into()),
            Err(_) => self.tries.undo(&counted),
        }
        right.map(|_| ())
    }

    /// Sign in. Returns the secret that the browser sends along from then on.
    pub fn enter(&self, users: &BTreeMap<String, User>, from: &From, name: &str, password: &str) -> Result<String, String> {
        let name = user_name(name).ok_or(WRONG)?;
        // Strangers who try the same name must not hold up a browser that is known.
        let turn = if self.devices.is_known(from, &name) { format!("device {name}") } else { name.clone() };
        self.verify(users, &name, password, &turn, &self.devices.local(from, &name), self.address(from, &name))?;
        let user = users.get(&name).ok_or(WRONG)?;
        self.begin(name, By::Password(user.hash.clone()))
    }

    /// Sign in with a password that the directory of the company checks. A local user of the same
    /// name comes first, so that the directory cannot become one of them.
    pub fn enter_company(&self, users: &BTreeMap<String, User>, c: &Company, from: &From, name: &str, password: &str) -> Result<String, String> {
        let name = typed_name(name).ok_or(WRONG)?;
        // Providers have a page of their own for passwords.
        let Way::Directory(directory) = c.way.clone() else { return self.enter(users, from, &name, password) };
        let address = self.address(from, &name);
        address.as_ref().map_or(Ok(()), |a| self.tries.check(a))?;
        // Counted before the answer, so that many at once cannot try more, or lock an account of the company.
        let mut counters = self.tries.count(&self.devices.directory(from, &name))?;
        let is_wrong = || {
            address.iter().for_each(|a| self.tries.wrong(a));
            Err(WRONG.into())
        };
        if users.contains_key(&name) {
            return is_wrong();
        }
        // The directory knows people by more than one name. A known browser counts for itself here, too.
        let known = self.devices.is_known(from, &name);
        let person = Arc::new(Mutex::new(None));
        let (all, whose, limit) = (self.tries.clone(), person.clone(), address.clone());
        let (company, typed, password) = (c.clone(), name.clone(), password.to_string());
        let late = Arc::new(AtomicBool::new(false));
        let is_late = late.clone();
        let answer = self.gate.ask(move || {
            // Many can have come at once.
            limit.as_ref().map_or(Ok(()), |a| all.check(a)).map_err(|m| {
                late.store(true, Ordering::Relaxed);
                Failed::Refused(m)
            })?;
            directory.enter(&company, &typed, &password, |f| {
                if !known {
                    all.count(&Limits::person(&f.id))?;
                    *whose.lock().unwrap_or_else(PoisonError::into_inner) = Some(Counter::person(&f.id));
                }
                Ok(())
            })
        });
        counters.extend(person.lock().unwrap_or_else(PoisonError::into_inner).take());
        match answer {
            Ok(found) => {
                let token = self.admit(c, found, None)?;
                self.tries.right(&counters);
                Ok(token)
            }
            Err(Failed::Refused(m)) if m == WRONG => is_wrong(),
            Err(Failed::Refused(m)) => {
                if is_late.load(Ordering::Relaxed) {
                    self.tries.undo(&counters);
                }
                Err(m)
            }
            Err(Failed::Unknown(e) | Failed::Down(e)) => {
                self.tries.undo(&counters);
                eprintln!("Firmenanmeldung: {e}");
                Err("das Firmenverzeichnis antwortet nicht. Versuche es später noch einmal".into())
            }
        }
    }

    /// Begin a session for somebody whom the directory has confirmed.
    fn admit(&self, c: &Company, found: Found, token: Option<String>) -> Result<String, String> {
        c.admit(&found)?;
        self.begin(found.name.clone(), By::Company(Arc::new(Mutex::new(Checked::new(c, found, token)))))
    }

    /// Send a browser to the provider. Returns the address and a secret for the browser to keep.
    pub fn go(&self, c: &Company, from: &From, again: bool) -> Result<(String, String), Failed> {
        let Way::OpenId(o) = c.way.clone() else { return Err(Failed::Refused("hier meldet man sich mit Name und Passwort an".into())) };
        let seen = self.seen.clone();
        let (address, begun) = self.gate.ask(move || o.begin(&seen, again))?;
        let browser = random_text().map_err(Failed::Unknown)?;
        let mut away = self.away.lock().unwrap_or_else(PoisonError::into_inner);
        away.retain(|_, a| a.since.elapsed() < AWAY);
        let own = |a: &Away| a.address == from.address;
        let many = away.values().filter(|a| own(a)).count() >= MAX_AWAY_ADDRESS;
        if many || away.len() >= MAX_AWAY {
            let oldest = away.iter().filter(|(_, a)| !many || own(a)).min_by_key(|(_, a)| a.since).map(|(n, _)| n.clone());
            oldest.and_then(|n| away.remove(&n));
        }
        away.insert(begun.state.clone(), Away { begun, browser: browser.clone(), since: Instant::now(), address: from.address });
        Ok((address, browser))
    }

    /// What this browser began, when it comes back from the provider. Each way there counts once.
    pub fn begun(&self, state: &str, browser: &str) -> Result<Begun, Failed> {
        let mut away = self.away.lock().unwrap_or_else(PoisonError::into_inner);
        let own = away.get(state).is_some_and(|a| a.browser == browser && a.since.elapsed() < AWAY);
        let begun = if own { away.remove(state).map(|a| a.begun) } else { None };
        begun.ok_or_else(|| Failed::Refused("diese Anmeldung hat nicht hier begonnen oder zu lange gedauert. Versuche es noch einmal".into()))
    }

    /// Sign in somebody who comes back with a code.
    pub fn come_back(&self, c: &Company, begun: Begun, code: &str) -> Result<String, Failed> {
        let Way::OpenId(o) = c.way.clone() else { return Err(Failed::Refused("hier meldet man sich mit Name und Passwort an".into())) };
        let (seen, secret, code) = (self.seen.clone(), c.secret().map_err(Failed::Unknown)?, code.to_string());
        let (found, token) = self.gate.ask(move || o.finish(&seen, &secret, &code, &begun))?;
        self.admit(c, found, token).map_err(Failed::Refused)
    }

    fn begin(&self, user: String, by: By) -> Result<String, String> {
        let token = random_text()?;
        let mut open = self.open();
        open.retain(|_, s| s.since.elapsed() < SESSION);
        // The oldest one makes room, first of the same person.
        let own = open.values().filter(|s| s.user == user).count();
        if own >= MAX_OWN || open.len() >= MAX_SESSIONS {
            let mine = |s: &Session| own < MAX_OWN || s.user == user;
            let oldest = open.iter().filter(|(_, s)| mine(s)).min_by_key(|(_, s)| s.since).map(|(t, _)| t.clone());
            oldest.and_then(|t| open.remove(&t));
        }
        open.insert(token.clone(), Session { user, by, since: Instant::now() });
        Ok(token)
    }

    /// Whose session it is and their roles, if they may still sign in. `company` reads how the company does.
    pub fn who(&self, users: &BTreeMap<String, User>, company: impl FnOnce() -> Result<Option<Company>, String>, token: &str) -> Result<Option<(String, Vec<String>)>, String> {
        let open = self.open();
        let Some(s) = open.get(token).filter(|s| s.since.elapsed() < SESSION) else { return Ok(None) };
        let (name, local) = (s.user.clone(), users.get(&s.user));
        let checked = match &s.by {
            By::Password(hash) => return Ok(local.filter(|u| u.hash == *hash).map(|u| (name, u.roles.clone()))),
            By::Company(checked) => checked.clone(),
        };
        // Asking the directory can take a while, in which others go on.
        drop(open);
        let roles = match company()? {
            Some(c) if local.is_none() => checked.lock().unwrap_or_else(PoisonError::into_inner).roles(&c, &self.gate, &self.seen),
            _ => None,
        };
        if roles.is_none() {
            self.leave(token);
        }
        Ok(roles.map(|r| (name, r)))
    }

    /// Whether they signed in with the account of the company.
    pub fn is_company(&self, token: &str) -> bool {
        self.open().get(token).is_some_and(|s| matches!(s.by, By::Company(_)))
    }

    /// Ends a session. Returns whose it was.
    pub fn leave(&self, token: &str) -> Option<String> {
        self.open().remove(token).map(|s| s.user)
    }

    pub fn name(&self, token: &str) -> Option<String> {
        self.open().get(token).map(|s| s.user.clone())
    }

    /// How many people are signed in.
    pub fn people(&self) -> usize {
        self.open().values().filter(|s| s.since.elapsed() < SESSION).map(|s| &s.user).collect::<HashSet<_>>().len()
    }

    /// Make sure that it is still this person who sits there, before something that matters. Returns the hash of the password.
    pub fn confirm(&self, users: &BTreeMap<String, User>, name: &str, password: &str) -> Result<String, String> {
        self.verify(users, name, password, &format!("signed-in {name}"), &Limits::signed_in(name), None)?;
        users.get(name).map(|u| u.hash.clone()).ok_or(WRONG.into())
    }

    /// A new password, and its hash.
    pub fn make_password(&self) -> Result<(String, String), String> {
        let new = new_password()?;
        let typed = new.clone();
        Ok((new, self.hashers.run(move || hash(&typed))??))
    }

    /// Give somebody another password. Only this session of theirs goes on.
    pub fn change_password(&self, all: &Users, token: &str, name: &str, old: &str, new: &str) -> Result<(), String> {
        let users = all.read()?.unwrap_or_default();
        self.verify(&users, name, old, &format!("signed-in {name}"), &Limits::signed_in(name), None).map_err(|e| if e == WRONG { "das alte Passwort stimmt nicht".into() } else { e })?;
        if is_easy(name, new) {
            return Err("das neue Passwort ist zu leicht zu erraten. Nimm zum Beispiel vier Wörter, die nichts miteinander zu tun haben".into());
        }
        let new = new.to_string();
        let (before, new) = (users.get(name).map(|u| u.hash.clone()), self.hashers.run(move || hash(&new))??);
        all.change(name, |users| {
            let user = users.get_mut(name).filter(|u| Some(&u.hash) == before.as_ref()).ok_or("das Passwort wurde inzwischen geändert")?;
            user.hash.clone_from(&new);
            Ok(())
        })?;
        let mut open = self.open();
        open.retain(|t, s| s.user != name || t == token);
        if let Some(s) = open.get_mut(token) {
            s.by = By::Password(new);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tries::FREE;
    use std::net::Ipv4Addr;

    const HERE: From = there(1, "");
    const fn there(last: u8, devices: &str) -> From<'_> {
        From { address: IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)), devices }
    }

    /// As a virus scanner does it.
    #[cfg(windows)]
    #[test]
    fn a_file_that_somebody_looks_at_is_written_a_moment_later() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let dir = std::env::temp_dir().join(format!("jssdb-in-use-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        append_private(&dir, "a", "1\n").unwrap();
        type Act = fn(&Path) -> Result<(), String>;
        for (act, text) in [((|d| append_private(d, "a", "2\n")) as Act, "1\n2\n"), (|d| write_private(d, "a", "3\n"), "3\n")] {
            let looks = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(dir.join("a")).unwrap();
            std::thread::scope(|s| {
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    drop(looks);
                });
                act(&dir).unwrap();
            });
            assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), text);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrong_passwords_have_to_wait() {
        let s = Sessions::new(Devices::new()).unwrap();
        let users = BTreeMap::from([("anna".to_string(), User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] })]);
        for name in ["anna", "niemand"] {
            for _ in 0..FREE {
                assert_eq!(s.enter(&users, &HERE, name, "falsch"), Err(WRONG.into()));
            }
            assert!(s.enter(&users, &HERE, name, "ein gutes Passwort").unwrap_err().starts_with("zu viele"));
        }
        assert_eq!(s.enter(&users, &HERE, "a b", "x"), Err(WRONG.into()));
        let s = Sessions::new(Devices::new()).unwrap();
        let no = || Ok(None);
        let token = s.enter(&users, &HERE, " Anna", "ein gutes Passwort").unwrap();
        assert_eq!(s.who(&users, no, &token).unwrap().unwrap().0, "anna");
        assert!(s.who(&users, no, "").unwrap().is_none() && s.who(&BTreeMap::new(), no, &token).unwrap().is_none());
        s.leave(&token);
        assert!(s.who(&users, no, &token).unwrap().is_none());
    }

    #[test]
    fn many_at_once_get_no_more_tries() {
        let s = Sessions::new(Devices::new()).unwrap();
        let user = || User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] };
        let users: BTreeMap<_, _> = (0..8).map(|i| (format!("n{i}"), user())).collect();
        let at_once = |name: &(dyn Fn(usize) -> String + Sync), password: &str| -> Vec<Result<String, String>> {
            std::thread::scope(|t| {
                let all: Vec<_> = (0..16).map(|i| { let (s, users) = (&s, &users); t.spawn(move || s.enter(users, &HERE, &name(i), password)) }).collect();
                all.into_iter().map(|a| a.join().unwrap()).collect()
            })
        };
        // The same person on many computers is no attack.
        assert!(at_once(&|_| "n0".into(), "ein gutes Passwort").iter().all(Result::is_ok));
        assert!(at_once(&|i| format!("n{}", i % 8), "ein gutes Passwort").iter().all(Result::is_ok));
        let wrong = at_once(&|_| "n0".into(), "falsch");
        assert_eq!(wrong.iter().filter(|r| **r == Err(WRONG.into())).count(), FREE as usize);
        assert!(s.enter(&users, &HERE, "n0", "ein gutes Passwort").unwrap_err().starts_with("zu viele"));
        assert!(s.checking.names().is_empty() && s.enter(&users, &HERE, "n1", "ein gutes Passwort").is_ok());
    }

    #[test]
    fn one_name_does_not_hold_up_another() {
        let s = Sessions::new(Devices::new()).unwrap();
        let users = BTreeMap::from([("anna".to_string(), User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] })]);
        let _busy = s.checking.turn("ben");
        // Nor does something that breaks off.
        for _ in 0..20 {
            assert!(s.hashers.run(|| if true { panic!("on purpose") }).is_err());
        }
        assert!(s.enter(&users, &HERE, "anna", "ein gutes Passwort").is_ok());
    }

    #[test]
    fn the_oldest_session_makes_room() {
        let s = Sessions::new(Devices::new()).unwrap();
        let user = || User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] };
        let users = BTreeMap::from([("anna".to_string(), user()), ("ben".to_string(), user())]);
        let enter = |name: &str| s.enter(&users, &HERE, name, "ein gutes Passwort").unwrap();
        let no = || Ok(None);
        let ben = enter("ben");
        let anna: Vec<_> = (0..=MAX_OWN).map(|_| enter("anna")).collect();
        assert!(s.who(&users, no, &ben).unwrap().is_some() && s.who(&users, no, &anna[0]).unwrap().is_none());
        assert!(anna[1..].iter().all(|t| s.who(&users, no, t).unwrap().is_some()));
    }

    #[test]
    fn strangers_keep_nobody_out() {
        let s = Sessions::new(Devices::new()).unwrap();
        let user = || User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] };
        let users = BTreeMap::from([("anna".to_string(), user()), ("ben".to_string(), user())]);
        let waits = |r: Result<String, String>| r.is_err_and(|e| e.starts_with("zu viele"));
        let try_from = |from: &From, name: &str| s.enter(&users, from, name, "falsch");
        let device = s.remember(&HERE, "anna").unwrap();
        // Somebody at another address blocks only that one.
        (0..FREE).for_each(|_| assert_eq!(try_from(&there(9, ""), "anna"), Err(WRONG.into())));
        assert!(waits(s.enter(&users, &there(9, ""), "anna", "ein gutes Passwort")));
        assert!(s.enter(&users, &HERE, "anna", "ein gutes Passwort").is_ok());
        // Very many addresses together block new browsers, but not a known one, wherever it is now.
        let all: Vec<_> = (10..80).flat_map(|i| (0..FREE).map(move |_| i)).map(|i| try_from(&there(i, ""), "anna")).collect();
        assert_eq!(all.iter().filter(|r| **r == Err(WRONG.into())).count(), 50);
        assert!(waits(s.enter(&users, &HERE, "anna", "ein gutes Passwort")));
        for i in [1, 9] {
            assert!(s.enter(&users, &there(i, &device), "anna", "ein gutes Passwort").is_ok());
        }
        // It gets no more tries than others, and is unknown for somebody else.
        (0..FREE).for_each(|_| assert_eq!(try_from(&there(1, &device), "anna"), Err(WRONG.into())));
        assert!(waits(s.enter(&users, &there(1, &device), "anna", "ein gutes Passwort")));
        (0..FREE).for_each(|_| assert_eq!(try_from(&there(2, &device), "ben"), Err(WRONG.into())));
        assert!(waits(s.enter(&users, &there(2, &device), "ben", "ein gutes Passwort")));
    }

    #[test]
    fn one_address_cannot_try_all_names() {
        let s = Sessions::new(Devices::new()).unwrap();
        let users = BTreeMap::from([("anna".to_string(), User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] })]);
        let tried = (0..150).filter(|i| s.enter(&users, &there(9, ""), &format!("n{i}"), "falsch") == Err(WRONG.into())).count();
        assert!((100..110).contains(&tried), "{tried}");
        let device = s.remember(&HERE, "anna").unwrap();
        assert!(s.enter(&users, &there(9, &device), "anna", "ein gutes Passwort").is_ok() && s.enter(&users, &HERE, "anna", "ein gutes Passwort").is_ok());
    }

    #[test]
    fn many_names_at_once_get_no_more_tries() {
        let s = Sessions::new(Devices::new()).unwrap();
        let users = BTreeMap::from([("anna".to_string(), User { hash: hash("ein gutes Passwort").unwrap(), roles: vec![] })]);
        let tried = std::thread::scope(|scope| {
            let all: Vec<_> = (0..200).map(|i| (i, &s, &users)).map(|(i, s, users)| scope.spawn(move || s.enter(users, &there(9, ""), &format!("n{i}"), "falsch") == Err(WRONG.into()))).collect();
            all.into_iter().map(|t| usize::from(t.join().unwrap())).sum::<usize>()
        });
        assert!((100..100 + 3 * places() + 10).contains(&tried), "{tried}");
    }

    #[test]
    fn easy_passwords_are_refused() {
        for p in ["qwertyqwerty", "1qaz2wsx3edc", "QwertyQwerty", "passwort1234", "anna.passwort.1", "JSSDB-2027-anna", "aaaaaaaaaaaaaa", "121212121212"] {
            assert!(is_easy("anna", p), "{p}");
        }
        for p in ["ein neues Passwort", "pferd lampe wolke", "anna mag Regenbogen", &new_password().unwrap()] {
            assert!(!is_easy("anna", p), "{p}");
        }
    }

    #[test]
    fn names_and_passwords() {
        assert_eq!(user_name(" Jörg.M@firma.de "), Some("jörg.m@firma.de".into()));
        for n in ["", "a b", "a\"b", "a\nb", "a/b", &"x".repeat(61)] {
            assert_eq!(user_name(n), None, "{n:?}");
        }
        let p = new_password().unwrap();
        assert!(p.len() == 23 && p != new_password().unwrap() && is_right(&p, &hash(&p).unwrap()));
        assert!(hash("zu kurz").is_err() && hash(&"x".repeat(201)).is_err());
    }
}
