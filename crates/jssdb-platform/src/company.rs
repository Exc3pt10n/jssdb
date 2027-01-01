//! Signing in with the account of the company. The directory says who somebody is and to which
//! groups they belong, a file says which roles these groups have here. Nobody is created by hand,
//! and whoever leaves the company or a group loses their rights here soon after.

use crate::directory::Directory;
use crate::model::is_name;
use crate::openid::{OpenId, Seen};
use crate::protocol::{self, note};
use crate::users::{Users, guarded, user_name, write_private};
use crate::yaml::{self, Node, Value, quote};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Written by people, in the folder `zugang`. Contains no secrets.
pub const FILE: &str = "anmeldung.yaml";
/// The password of the account that reads the directory, or the secret of the platform at the provider. Left out of backups.
pub const SECRET: &str = "anmeldung-geheimnis.yaml";
/// Who has signed in so far.
const PEOPLE: &str = "personen.yaml";
/// How long somebody stays signed in while the directory does not answer.
const GRACE: Duration = Duration::from_secs(60 * 60);
/// Until it is asked again after it did not.
const AGAIN: Duration = Duration::from_secs(60);
/// Minutes from one look at the directory to the next.
const EVERY: u64 = 15;

/// Somebody the directory knows and lets in.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// As the platform calls them.
    pub name: String,
    /// Stays the same when the name changes, and is never given to somebody else.
    pub id: String,
    /// All that the file can call their groups by.
    pub groups: Vec<String>,
    /// If it changes, they have to sign in again.
    pub stamp: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Failed {
    /// Wrong password, or the directory does not let them in. For the one who signs in.
    Refused(String),
    /// Nobody can tell about this person right now. For the administrator.
    Unknown(String),
    /// Nor about anybody else.
    Down(String),
}

/// Lets only some requests wait for the directory, and none for long. Otherwise one that hangs would
/// take all connections, and local users could not get in either.
#[derive(Default)]
pub struct Gate {
    now: Mutex<Waiting>,
    less: Condvar,
}

#[derive(Default)]
struct Waiting {
    requests: usize,
    /// When it last did not answer.
    down: Option<Instant>,
}

/// Requests to the directory at the same time.
const MAX_WAITING: usize = 16;
/// How long one waits to become one of them.
const QUEUE: Duration = Duration::from_secs(1);
/// For all steps of a request together, also to find the address of the server.
const DEADLINE: Duration = Duration::from_secs(10);
/// How long nobody asks after it did not answer.
const PAUSE: Duration = Duration::from_secs(20);

impl Gate {
    fn now(&self) -> MutexGuard<'_, Waiting> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn ask<T: Send + 'static>(self: &Arc<Gate>, work: impl FnOnce() -> Result<T, Failed> + Send + 'static) -> Result<T, Failed> {
        let (mut now, _) = self.less.wait_timeout_while(self.now(), QUEUE, |w| w.requests >= MAX_WAITING).unwrap_or_else(PoisonError::into_inner);
        if now.down.is_some_and(|d| d.elapsed() < PAUSE) {
            return Err(Failed::Unknown("das Verzeichnis hat eben nicht geantwortet".into()));
        }
        if now.requests >= MAX_WAITING {
            return Err(Failed::Unknown("zu viele fragen gleichzeitig das Verzeichnis".into()));
        }
        now.requests += 1;
        drop(now);
        let (send, answer) = std::sync::mpsc::channel();
        // Counts down when the work ends, however it does, and not when nobody waits for it any longer.
        let place = Place(self.clone());
        let work = move || {
            let _place = place;
            let _ = send.send(work());
        };
        std::thread::Builder::new().spawn(work).map_err(|e| Failed::Unknown(e.to_string()))?;
        let done = answer.recv_timeout(DEADLINE).unwrap_or_else(|_| Err(Failed::Down("das Verzeichnis antwortet nicht rechtzeitig".into())));
        self.now().down = matches!(done, Err(Failed::Down(_))).then(Instant::now);
        done
    }
}

struct Place(Arc<Gate>);
impl Drop for Place {
    fn drop(&mut self) {
        self.0.now().requests -= 1;
        self.0.less.notify_one();
    }
}

/// How a company signs in, as its file says.
#[derive(Clone, Debug)]
pub struct Company {
    dir: PathBuf,
    pub way: Way,
    /// Groups with their roles.
    pub groups: Vec<(String, Vec<String>)>,
    every: Duration,
}

#[derive(Clone, Debug)]
pub enum Way {
    Directory(Directory),
    OpenId(OpenId),
}

/// Somebody who has signed in before.
#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub id: String,
    pub roles: Vec<String>,
}

/// The entries of a map in the file. Each has to be taken, so that a typing error is noticed.
pub struct Entries(Vec<(String, Node)>);

impl Entries {
    #[cfg(test)]
    pub fn new(all: Vec<(String, Node)>) -> Entries {
        Entries(all)
    }
    pub fn take(&mut self, key: &str) -> Option<Node> {
        let at = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(at).1)
    }
    pub fn text(&mut self, key: &str) -> Result<Option<String>, String> {
        match self.take(key) {
            None => Ok(None),
            Some(Node { value: Value::Text(t), .. }) if !t.trim().is_empty() => Ok(Some(t.trim().into())),
            Some(n) => Err(format!("Zeile {}: '{key}' braucht einen Text", n.line)),
        }
    }
    pub fn needed(&mut self, key: &str) -> Result<String, String> {
        self.text(key)?.ok_or_else(|| format!("die Angabe '{key}' fehlt"))
    }
    /// One text or several.
    pub fn texts(&mut self, key: &str) -> Result<Vec<String>, String> {
        self.take(key).map_or(Ok(Vec::new()), |n| texts(&n, key))
    }
}

fn texts(n: &Node, key: &str) -> Result<Vec<String>, String> {
    let one = |n: &Node| match &n.value {
        Value::Text(t) if !t.trim().is_empty() => Ok(t.trim().to_string()),
        _ => Err(format!("Zeile {}: '{key}' braucht einen Text oder eine Liste davon", n.line)),
    };
    match &n.value {
        Value::List(items) => items.iter().map(one).collect(),
        _ => Ok(vec![one(n)?]),
    }
}

impl Company {
    /// `None` if there is no file, so that only local users sign in.
    pub fn read(project: &Path) -> Result<Option<Company>, String> {
        let dir = project.join("zugang");
        let file = dir.join(FILE);
        let failed = |m: String| format!("{}: {m}", file.display());
        let text = match fs::read_to_string(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            text => text.map_err(|e| failed(e.to_string()))?,
        };
        Company::parse(dir, &text).map(Some).map_err(failed)
    }

    pub fn parse(dir: PathBuf, text: &str) -> Result<Company, String> {
        // Notepad begins files with it.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let node = yaml::parse(text).map_err(|(line, m)| format!("Zeile {line}: {m}"))?;
        let Value::Map(entries) = node.value else { return Err("keine Angaben wie 'art: active-directory'".into()) };
        let mut e = Entries(entries);
        let mut groups = Vec::new();
        match e.take("gruppen").map(|n| n.value) {
            Some(Value::Map(all)) if !all.is_empty() => {
                for (group, node) in all {
                    let roles = texts(&node, &group)?;
                    if let Some(r) = roles.iter().find(|r| !is_name(r)) {
                        return Err(format!("Zeile {}: '{r}' kann keine Rolle sein", node.line));
                    }
                    groups.push((group, roles));
                }
            }
            _ => return Err("unter 'gruppen' fehlt, welche Gruppe welche Rollen bekommt".into()),
        }
        let every = match e.text("pruefung_minuten")? {
            None => EVERY,
            Some(t) => t.parse().ok().filter(|m| (1..=60).contains(m)).ok_or("'pruefung_minuten' ist eine Zahl von 1 bis 60")?,
        };
        let way = match e.needed("art")?.as_str() {
            "active-directory" => Way::Directory(Directory::read(&mut e, &dir)?),
            kind @ ("entra" | "oidc") => Way::OpenId(OpenId::read(&mut e, kind, &dir)?),
            other => return Err(format!("'art: {other}' gibt es nicht. Möglich sind: active-directory, entra, oidc")),
        };
        if let Some((key, node)) = e.0.first() {
            return Err(format!("Zeile {}: die Angabe '{key}' gibt es hier nicht", node.line));
        }
        Ok(Company { dir, way, groups, every: Duration::from_secs(every * 60) })
    }

    /// Where people come from. In another place the same person has another identifier.
    fn origin(&self) -> String {
        match &self.way {
            Way::Directory(d) => d.base.clone(),
            Way::OpenId(o) => o.issuer.clone(),
        }
    }

    /// The file with the certificate of the authority, if one is named.
    pub fn authority(&self) -> Option<&PathBuf> {
        match &self.way {
            Way::Directory(d) => d.authority.as_ref(),
            Way::OpenId(o) => o.authority.as_ref(),
        }
    }

    /// The names of all groups in the file.
    pub fn group_names(&self) -> Vec<&str> {
        self.groups.iter().map(|(g, _)| g.as_str()).collect()
    }

    /// The roles of somebody in these groups. Only an Active Directory never has two names that differ in capitals alone.
    pub fn roles(&self, groups: &[String]) -> Vec<String> {
        let same = |a: &str, b: &str| match self.way {
            Way::Directory(_) => a.to_lowercase() == b.to_lowercase(),
            Way::OpenId(_) => a == b,
        };
        let mut out: Vec<String> = Vec::new();
        for (_, roles) in self.groups.iter().filter(|(g, _)| groups.iter().any(|o| same(o, g))) {
            out.extend(roles.iter().filter(|r| !out.contains(r)).cloned().collect::<Vec<_>>());
        }
        out
    }

    pub fn secret(&self) -> Result<String, String> {
        let file = self.dir.join(SECRET);
        let failed = |m: &str| format!("{}: {m}. Eintragen: jssdb app anmeldung PROJEKT --geheimnis", file.display());
        let text = fs::read_to_string(&file).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "es ist noch kein Geheimnis eingetragen: jssdb app anmeldung PROJEKT --geheimnis".into(),
            _ => failed(&e.to_string()),
        })?;
        match yaml::parse(&text).map(|n| n.value) {
            Ok(Value::Map(e)) => match e.into_iter().find(|(k, _)| k == "geheimnis").map(|(_, n)| n.value) {
                Some(Value::Text(t)) if !t.is_empty() => Ok(t),
                _ => Err(failed("darin steht kein Geheimnis")),
            },
            _ => Err(failed("nicht lesbar")),
        }
    }

    pub fn keep_secret(&self, who: &str, secret: &str) -> Result<(), String> {
        guarded(&self.dir, || {
            note(&self.dir, who, "rechte", "Firmenanmeldung: neues Geheimnis")?;
            let text = format!("# Geschrieben von 'jssdb app anmeldung'. Gehört nicht in Git.\ngeheimnis: {}\n", quote(secret));
            write_private(&self.dir, SECRET, &text)
        })
    }

    /// Everybody who has signed in so far, with the roles they had last.
    pub fn people(&self) -> Result<BTreeMap<String, Known>, String> {
        people(&self.dir)
    }

    /// Let somebody in whom the directory knows. Returns their roles. A name belongs to the first
    /// who signs in with it: what they planned and their rights in tables depend on it.
    pub fn admit(&self, f: &Found) -> Result<Vec<String>, String> {
        let name = &f.name;
        guarded(&self.dir, || {
            let mut all = people(&self.dir)?;
            if local(&self.dir)?.contains(name) {
                return Err(format!("den Namen '{name}' hat hier schon ein lokaler Nutzer. Wende dich an den Administrator"));
            }
            let roles = self.roles(&f.groups);
            let before = all.get(name).cloned();
            if before.as_ref().is_some_and(|b| b.id != f.id) {
                return Err(format!("unter dem Namen '{name}' hat sich hier schon jemand anderes angemeldet. Wende dich an den Administrator"));
            }
            let none = |r: &[String]| if r.is_empty() { "keine".into() } else { r.join(", ") };
            if before.as_ref().is_none_or(|b| b.roles != roles) {
                let line = match &before {
                    // Somebody without any rights is nobody here.
                    None if roles.is_empty() => None,
                    None => Some(format!("'{name}' zum ersten Mal mit dem Firmenkonto angemeldet, Rollen: {}", none(&roles))),
                    Some(b) => Some(format!("'{name}': Rollen aus dem Firmenverzeichnis jetzt {}, vorher {}", none(&roles), none(&b.roles))),
                };
                if let Some(line) = line {
                    note(&self.dir, name, "rechte", &line)?;
                    all.insert(name.clone(), Known { id: f.id.clone(), roles: roles.clone() });
                    write_people(&self.dir, &all)?;
                }
            }
            if roles.is_empty() {
                // Their own groups are no secret to them, and tell the administrator what to write down.
                let named = match f.groups.as_slice() {
                    // Of a directory only the groups of the file are asked for.
                    _ if matches!(self.way, Way::Directory(_)) => String::new(),
                    [] => " Der Anbieter nennt keine Gruppe von dir.".into(),
                    all => format!(" Der Anbieter nennt: {}{}.", all.iter().take(5).cloned().collect::<Vec<_>>().join(", "), if all.len() > 5 { format!(" und {} weitere", all.len() - 5) } else { String::new() }),
                };
                return Err(format!("dein Konto stimmt, aber keine deiner Gruppen hat hier Rechte.{named} Wende dich an den Administrator"));
            }
            Ok(roles)
        })
    }

    /// Give a name free for somebody else.
    pub fn forget(&self, who: &str, name: &str) -> Result<(), String> {
        guarded(&self.dir, || {
            let mut all = people(&self.dir)?;
            all.remove(name).ok_or(format!("unter dem Namen '{name}' hat sich niemand mit dem Firmenkonto angemeldet"))?;
            note(&self.dir, who, "rechte", &format!("Firmenanmeldung: der Name '{name}' ist wieder frei"))?;
            write_people(&self.dir, &all)
        })
    }
}

/// Forget people by their names, without a word in the protocol. The caller holds the lock of `guarded`.
pub fn remove(dir: &Path, is_gone: &dyn Fn(&str) -> bool) -> Result<(), String> {
    let all = people(dir)?;
    let left: BTreeMap<_, _> = all.iter().filter(|(n, _)| !is_gone(n)).map(|(n, k)| (n.clone(), k.clone())).collect();
    if left.len() < all.len() { write_people(dir, &left) } else { Ok(()) }
}

/// Names of those who sign in with a password that is kept here.
fn local(dir: &Path) -> Result<Vec<String>, String> {
    let project = dir.parent().unwrap_or(dir);
    Ok(Users::of(project).read()?.unwrap_or_default().into_keys().collect())
}

/// Whether somebody signs in here with this name and the account of the company.
pub fn is_taken(project: &Path, name: &str) -> Result<bool, String> {
    Ok(people(&project.join("zugang"))?.contains_key(name))
}

fn people(dir: &Path) -> Result<BTreeMap<String, Known>, String> {
    let file = dir.join(PEOPLE);
    let failed = |m: &str| format!("{}: {m}", file.display());
    let text = match fs::read_to_string(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        text => text.map_err(|e| failed(&e.to_string()))?,
    };
    let node = yaml::parse(&text).map_err(|(line, m)| failed(&format!("Zeile {line}: {m}")))?;
    let Value::Map(all) = node.value else { return Err(failed("keine Liste von Personen")) };
    let known = |v: Value| {
        let Value::Map(e) = v else { return Err("unvollständig".to_string()) };
        let mut e = Entries(e);
        Ok(Known { id: e.needed("kennung")?, roles: e.texts("rollen")? })
    };
    all.into_iter().map(|(n, node)| Ok((n.clone(), known(node.value).map_err(|e| failed(&format!("'{n}': {e}")))?))).collect()
}

fn write_people(dir: &Path, all: &BTreeMap<String, Known>) -> Result<(), String> {
    let mut text = String::from("# Geschrieben von der Plattform: wer sich mit dem Firmenkonto angemeldet hat. Gehört nicht in Git.\n{\n");
    for (name, k) in all {
        text.push_str(&format!("  {}: {{kennung: {}, rollen: [{}]}},\n", quote(name), quote(&k.id), k.roles.join(", ")));
    }
    text.push_str("}\n");
    write_private(dir, PEOPLE, &text)
}

/// Refuse a platform that nobody could manage once the directory is down, and write down how the
/// file has changed, because people edit it by hand.
pub fn prepare(project: &Path, who: &str) -> Result<(), String> {
    if Company::read(project)?.is_none() {
        return protocol::settings(project, FILE, who);
    }
    if !has_administrator(&Users::of(project).read()?.unwrap_or_default()) {
        return Err("zur Firmenanmeldung gehört ein lokaler Nutzer mit der Rolle 'alles', für den Fall, dass das Verzeichnis nicht antwortet. \
                    Anlegen: jssdb app nutzer PROJEKT notfall --rollen alles".into());
    }
    protocol::settings(project, FILE, who)
}

pub fn has_administrator(users: &BTreeMap<String, crate::users::User>) -> bool {
    users.values().any(|u| u.roles.iter().any(|r| r == crate::access::EVERYTHING))
}

/// What is known about somebody who has signed in with the account of the company.
pub struct Checked {
    found: Found,
    /// When the directory last confirmed it.
    last: Instant,
    /// When it last did not answer.
    failed: Option<Instant>,
    origin: String,
    /// What the provider wants to see to tell again who it is.
    token: Option<String>,
}

impl Checked {
    pub fn new(c: &Company, found: Found, token: Option<String>) -> Checked {
        Checked { found, last: Instant::now(), failed: None, origin: c.origin(), token }
    }

    /// The roles they have now, or `None` if they have to sign in again. Asks the directory from
    /// time to time. Changed groups in the file count at once.
    pub fn roles(&mut self, c: &Company, gate: &Arc<Gate>, seen: &Arc<Seen>) -> Option<Vec<String>> {
        let (company, seen, token) = (c.clone(), seen.clone(), self.token.clone());
        let mut new = None;
        let roles = self.roles_with(c, |id| {
            let id = id.to_string();
            let (found, token) = gate.ask(move || match (&company.way, token) {
                (Way::Directory(d), _) => Ok((d.look(&company, &id), None)),
                (Way::OpenId(o), Some(t)) => o.look(&seen, &company.secret().map_err(Failed::Unknown)?, &t),
                (Way::OpenId(_), None) => Err(Failed::Refused("neu anmelden".into())),
            })?;
            new = token;
            found
        });
        self.token = new.or(self.token.take());
        roles
    }

    fn roles_with(&mut self, c: &Company, look: impl FnOnce(&str) -> Result<Found, Failed>) -> Option<Vec<String>> {
        if self.origin != c.origin() {
            return None;
        }
        // The name can have been given free, and somebody else can have it by now.
        if c.people().ok()?.get(&self.found.name).is_none_or(|k| k.id != self.found.id) {
            return None;
        }
        let waits = self.failed.is_some_and(|f| f.elapsed() < AGAIN);
        // Some providers give nothing to ask again with. Then it lasts as long as if they did not answer.
        let asks = self.token.is_some() || matches!(c.way, Way::Directory(_));
        if self.last.elapsed() >= c.every && !waits && asks {
            match look(&self.found.id) {
                Ok(f) if (&f.name, &f.id, &f.stamp) == (&self.found.name, &self.found.id, &self.found.stamp) => {
                    let known = c.admit(&f);
                    (self.found, self.last, self.failed) = (f, Instant::now(), None);
                    known.ok()?;
                }
                Ok(_) | Err(Failed::Refused(_)) => return None,
                Err(Failed::Unknown(e) | Failed::Down(e)) => {
                    eprintln!("Firmenanmeldung: {e}");
                    self.failed = Some(Instant::now());
                }
            }
        }
        if self.last.elapsed() >= GRACE.max(c.every) + AGAIN {
            return None;
        }
        Some(c.roles(&self.found.groups)).filter(|r| !r.is_empty())
    }
}

/// The name that somebody gets here.
pub fn name_here(text: &str) -> Result<String, Failed> {
    user_name(text).ok_or_else(|| Failed::Refused(format!(
        "der Name '{text}' aus dem Firmenverzeichnis geht hier nicht: höchstens 60 Buchstaben, Ziffern und . - _ @")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::users::User;

    const TEXT: &str = "art: active-directory\nserver: dc1.firma.test\nbasis: DC=firma,DC=test\nkonto: jssdb@firma.test\n\
        gruppen:\n  JSSDB Vertrieb: [nord, obst]\n  \"JSSDB Leitung\": alles\n";

    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn folder(name: &str) -> (Folder, Company) {
        let root = std::env::temp_dir().join(format!("jssdb-company-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("zugang")).unwrap();
        fs::write(root.join("zugang").join(FILE), TEXT).unwrap();
        let c = Company::read(&root).unwrap().unwrap();
        (Folder(root), c)
    }
    fn found(name: &str, id: &str, groups: &[&str]) -> Found {
        Found { name: name.into(), id: id.into(), groups: groups.iter().map(ToString::to_string).collect(), stamp: "1".into() }
    }
    fn log(f: &Folder) -> String {
        fs::read_to_string(f.0.join("zugang/protokoll.jsonl")).unwrap_or_default()
    }

    #[test]
    fn mistakes_in_the_file_are_named() {
        let parse = |t: &str| Company::parse("zugang".into(), t).map(|_| ()).unwrap_err();
        for (from, to, says) in [
            ("active-directory", "ldap", "'art: ldap' gibt es nicht"),
            ("active-directory", "entra", "'mandant' fehlt"),
            ("active-directory", "entra\nmandant: common", "'mandant' ist die Verzeichnis-ID"),
            ("active-directory", "oidc\naussteller: http://firma.test", "beginnt mit https"),
            ("active-directory", "oidc\naussteller: https://firma.test\nseite: http://jssdb.firma.test", "'seite' ist die Adresse"),
            ("active-directory", "oidc\naussteller: https://firma.test\nseite: https://jssdb.firma.test/\nanwendung: x", "die Angabe 'server' gibt es hier nicht"),
            ("basis: DC=firma,DC=test\n", "", "'basis' fehlt"),
            ("konto:", "conto:", "'konto' fehlt"),
            ("server: dc1.firma.test", "server: ldap://dc1", "'ldap://dc1' ist kein Name eines Servers"),
            ("server: dc1.firma.test", "server: []", "'server' fehlt"),
            ("gruppen:", "gruppe:", "unter 'gruppen' fehlt"),
            ("[nord, obst]", "[Nord Ost]", "Zeile 6: 'Nord Ost' kann keine Rolle sein"),
            ("gruppen:", "passwort: geheim\ngruppen:", "Zeile 5: die Angabe 'passwort' gibt es hier nicht"),
            ("gruppen:", "pruefung_minuten: 0\ngruppen:", "1 bis 60"),
        ] {
            assert!(TEXT.contains(from));
            let e = parse(&TEXT.replace(from, to));
            assert!(e.contains(says), "{e}");
        }
        assert!(Company::parse("zugang".into(), &format!("\u{feff}{TEXT}")).is_ok());
    }

    #[test]
    fn groups_become_roles_and_a_name_belongs_to_one_person() {
        let (f, c) = folder("admit");
        assert_eq!(c.admit(&found("anna", "1", &["jssdb vertrieb", "Kantine"])).unwrap(), ["nord", "obst"]);
        assert_eq!(c.admit(&found("anna", "1", &["JSSDB LEITUNG", "JSSDB Vertrieb"])).unwrap(), ["nord", "obst", "alles"]);
        assert!(c.admit(&found("anna", "2", &["JSSDB Leitung"])).unwrap_err().contains("jemand anderes"));
        // Without rights nobody gets in, and strangers are not written down.
        assert!(c.admit(&found("eva", "3", &["Kantine"])).unwrap_err().contains("keine deiner Gruppen"));
        c.admit(&found("anna", "1", &[])).unwrap_err();
        assert_eq!(c.people().unwrap(), BTreeMap::from([("anna".into(), Known { id: "1".into(), roles: vec![] })]));
        let text = log(&f);
        for part in ["'anna' zum ersten Mal mit dem Firmenkonto angemeldet, Rollen: nord, obst", "jetzt nord, obst, alles, vorher nord, obst", "jetzt keine, vorher nord, obst, alles"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!text.contains("eva"));
        // A local user keeps the name, and the other way round.
        assert!(is_taken(&f.0, "anna").unwrap() && !is_taken(&f.0, "eva").unwrap());
        c.forget("chef", "anna").unwrap();
        c.forget("chef", "anna").unwrap_err();
        Users::of(&f.0).change("chef", |u| Ok(u.insert("anna".into(), User { hash: "x".into(), roles: vec!["nord".into()] }))).unwrap();
        assert!(c.admit(&found("anna", "2", &["JSSDB Leitung"])).unwrap_err().contains("lokaler Nutzer"));
        // Without a local administrator nobody could help if the directory is down.
        assert!(prepare(&f.0, "chef").unwrap_err().contains("notfall"));
    }

    #[test]
    fn capitals_in_names_of_groups() {
        let (_f, c) = folder("capitals");
        let text = "art: oidc\naussteller: https://firma.test\nseite: https://jssdb.firma.test\nanwendung: x\ngruppen: {Leitung: alles, leitung: nord}\n";
        let o = Company::parse("zugang".into(), text).unwrap();
        assert_eq!(o.roles(&["leitung".into()]), ["nord"]);
        assert_eq!(c.roles(&["jssdb leitung".into()]), ["alles"]);
    }

    #[test]
    fn a_directory_that_hangs_does_not_stop_everything() {
        let gate = Arc::new(Gate::default());
        let begin = Instant::now();
        // Nobody gets an answer from work that never ends, but only some wait for it.
        let all: Vec<_> = (0..MAX_WAITING + 20).map(|_| {
            let gate = gate.clone();
            std::thread::spawn(move || {
                let asked = gate.ask(|| { std::thread::sleep(DEADLINE * 2); Ok(()) });
                (asked, begin.elapsed())
            })
        }).collect();
        let all: Vec<_> = all.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(all.iter().filter(|(r, _)| matches!(r, Err(Failed::Down(_)))).count(), MAX_WAITING);
        assert_eq!(all.iter().filter(|(r, t)| matches!(r, Err(Failed::Unknown(_))) && *t < DEADLINE / 2).count(), 20);
        // Work that has not ended still counts.
        assert_eq!(gate.now().requests, MAX_WAITING);

        let gate = Arc::new(Gate::default());
        assert_eq!(gate.ask(|| Err::<(), _>(Failed::Unknown("nur bei dieser Person".into()))), Err(Failed::Unknown("nur bei dieser Person".into())));
        assert_eq!(gate.ask(|| Ok(1)), Ok(1));
        assert_eq!(gate.ask(|| Err::<(), _>(Failed::Down("weg".into()))), Err(Failed::Down("weg".into())));
        assert!(matches!(gate.ask(|| -> Result<(), _> { panic!("asked too soon") }), Err(Failed::Unknown(_))));
    }

    #[test]
    fn the_directory_is_asked_again() {
        let (_f, c) = folder("again");
        let long_ago = |s: u64| Instant::now().checked_sub(Duration::from_secs(s)).unwrap();
        let anna = found("anna", "1", &["JSSDB Vertrieb"]);
        c.admit(&anna).unwrap();
        let new = |minutes: u64| Checked { last: long_ago(minutes * 60), ..Checked::new(&c, anna.clone(), None) };
        let all = Some(vec!["nord".to_string(), "obst".to_string()]);
        let unknown = |_: &str| Err(Failed::Unknown("antwortet nicht".into()));

        assert_eq!(new(14).roles_with(&c, |_| panic!("asked too early")), all);
        let mut s = new(15);
        assert_eq!(s.roles_with(&c, |id| { assert_eq!(id, "1"); Ok(anna.clone()) }), all);
        assert_eq!(s.roles_with(&c, |_| panic!("asked twice")), all);
        // Another group, no group, disabled, another password, another name.
        assert_eq!(new(15).roles_with(&c, |_| Ok(found("anna", "1", &["JSSDB Leitung"]))), Some(vec!["alles".into()]));
        assert_eq!(new(15).roles_with(&c, |_| Ok(found("anna", "1", &["Kantine"]))), None);
        assert_eq!(new(15).roles_with(&c, |_| Err(Failed::Refused("gesperrt".into()))), None);
        assert_eq!(new(15).roles_with(&c, |_| Ok(Found { stamp: "2".into(), ..anna.clone() })), None);
        assert_eq!(new(15).roles_with(&c, |_| Ok(found("anne", "1", &["JSSDB Vertrieb"]))), None);
        // While the directory is down one can go on for an hour, and not every request waits for it.
        let mut s = new(59);
        assert_eq!(s.roles_with(&c, unknown), all);
        assert_eq!(s.roles_with(&c, |_| panic!("asked too soon")), all);
        assert_eq!(new(62).roles_with(&c, unknown), None);
        // Somebody else has the name.
        c.forget("chef", "anna").unwrap();
        assert_eq!(new(1).roles_with(&c, unknown), None);
        c.admit(&found("anna", "2", &["JSSDB Vertrieb"])).unwrap();
        assert_eq!(new(1).roles_with(&c, unknown), None);
        c.forget("chef", "anna").unwrap();
        c.admit(&anna).unwrap();
        // Another directory.
        let mut s = new(1);
        s.origin = "DC=andere".into();
        assert_eq!(s.roles_with(&c, unknown), None);
        // The file counts at once.
        let less = Company { groups: vec![("JSSDB Vertrieb".into(), vec!["nord".into()])], ..c.clone() };
        assert_eq!(new(1).roles_with(&less, unknown), Some(vec!["nord".into()]));
        assert_eq!(new(1).roles_with(&Company { groups: vec![], ..c }, unknown), None);
    }
}
