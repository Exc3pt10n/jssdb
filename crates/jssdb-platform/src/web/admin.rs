//! The administration in the browser: who may do what, how the server is, its backups, and which
//! models came here. All of it is only for people with the role `alles` who have signed in.
//!
//! Whoever takes over such a session gets no further with it: each change needs the password once
//! more. What could undo the protection of the server itself can be changed only on the server: who
//! may release models, certificates, the company sign-in, and restoring. For sources, messages and
//! updates see `settings`.

use super::{App, BACKUP_EVERY, Failure, Person, Tried, Web, damaged, forbidden, needed, wrong};
use crate::access::EVERYTHING;
use crate::backup::{backups, made};
use crate::command::in_package;
use crate::company::{self, Way};
use crate::http::{Request, list, text};
use crate::model::{Grant, Role, Selection};
use crate::newer::newer;
use crate::points;
use crate::protocol::note;
use crate::runs::{RUNS, SHIPPED, now, past, show_time};
use crate::ship;
use crate::tls::Tls;
use crate::transport::Transport;
use crate::users::{User, WRONG, guarded, user_name};
use crate::watch;
use jssdb_storage::Database;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// All addresses of the administration begin so.
pub const PATH: &str = "/api/verwaltung/";
/// How long the page waits for a folder with backups. One on another computer can hang.
const PATIENCE: Duration = Duration::from_secs(5);
/// So many shipped models and releases are shown.
const MOST: usize = 50;
/// A shipping is written down a little after its run began, but not hours later.
const SHIPS: i64 = 3 * 60 * 60 * 1_000_000;

/// What a check is called where it can also be fine.
fn name_of(key: &str) -> &str {
    match key {
        "sicherung" => "Tägliche Sicherung",
        "sicherung_laufend" => "Laufende Sicherung",
        "sicherung_zweite" => "Zweite Sicherung",
        "platte_zweite_sicherung" => "Platz auf dem zweiten Ziel",
        "datenbank" => "Dateien der Datenbank",
        "speichern" => "Speichern",
        "zertifikat" => "Zertifikat",
        "zertifikat_dringend" => "Zertifikat noch gültig",
        "zertifikat_neu" => "Erneuertes Zertifikat",
        "platte" => "Platz für das Projekt",
        "platte_sicherungen" => "Platz für Sicherungen",
        "platte_zwischenstaende" => "Platz für Zwischenstände",
        "protokoll" => "Protokoll beim anderen System",
        "loeschung" => "Löschen einer Person zu Ende",
        other => other,
    }
}

pub(super) fn texts<S: AsRef<str>>(all: impl IntoIterator<Item = S>) -> String {
    list(all.into_iter().map(|t| text(t.as_ref())))
}

pub(super) fn maybe(t: Option<String>) -> String {
    t.map_or("null".into(), |t| text(&t))
}

/// An error if somebody has lost their rights since they gave the password with the hash `own`.
pub(super) fn still(users: &BTreeMap<String, User>, name: &str, own: &str) -> Result<(), String> {
    match users.get(name).is_some_and(|u| u.hash == own && u.roles.iter().any(|r| r == EVERYTHING)) {
        true => Ok(()),
        false => Err("deine Rechte haben sich inzwischen geändert. Melde dich neu an".into()),
    }
}

/// When something was last done, and what went wrong since.
fn tried(t: &Tried) -> String {
    let at = t.as_ref().map(|t| t.0).filter(|at| *at > 0).map(show_time);
    list([maybe(at), maybe(t.as_ref().and_then(|t| t.1.clone().err()))])
}

/// What a role allows, in words.
fn allows(r: &Role) -> Vec<String> {
    let some = |s: &Selection| match s {
        Selection::All(_) => Some("alle".to_string()),
        Selection::Every(_, names) if names.is_empty() => None,
        Selection::Every(_, names) => Some(names.join(", ")),
        Selection::These(names) if names.is_empty() => None,
        Selection::These(names) => Some(names.iter().map(|n| n.0.as_str()).collect::<Vec<_>>().join(", ")),
    };
    let mut out: Vec<String> = [("Berichte", &r.reports), ("Planungen ändern", &r.plannings), ("Planungen ansehen", &r.views), ("Dateien hochladen", &r.uploads)]
        .into_iter().filter_map(|(what, s)| Some(format!("{what}: {}", some(s)?))).collect();
    for (of, grant) in &r.values {
        out.push(match grant {
            Grant::These(names) => format!("nur {of}: {}", names.iter().map(|n| n.0.as_str()).collect::<Vec<_>>().join(", ")),
            Grant::Table((table, _)) => format!("nur {of}: je Person, aus {table}"),
        });
    }
    if !r.hidden.is_empty() {
        out.push(format!("verborgen: {}", r.hidden.iter().map(|h| h.0.as_str()).collect::<Vec<_>>().join(", ")));
    }
    let more = [(r.load, "Daten laden"), (r.approve, "Planungen freigeben"), (r.lock, "Planungen sperren"), (r.test_data, "Testdaten holen")];
    out.extend(more.iter().filter(|m| m.0).map(|m| m.1.to_string()));
    out
}

/// The backups that lie in the folder for them.
struct Found {
    /// Name and time of each full copy, the newest first.
    copies: Vec<(String, i64)>,
    /// The folder with the points, and their times, the oldest first.
    points: (PathBuf, Vec<i64>),
}

/// True while somebody looks into the folder with backups. Others wait for their turn, so that a folder that
/// hangs keeps only one thread for good.
static LOOKING: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn look(root: PathBuf, into: PathBuf) -> Result<Found, String> {
    let busy = || "der Ordner für Sicherungen antwortet nicht".to_string();
    let until = Instant::now() + PATIENCE;
    let (looking, free) = &LOOKING;
    let (mut taken, _) = free.wait_timeout_while(looking.lock().unwrap_or_else(PoisonError::into_inner), PATIENCE, |taken| *taken)
        .unwrap_or_else(PoisonError::into_inner);
    if *taken {
        return Err(busy());
    }
    *taken = true;
    drop(taken);
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            *LOOKING.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
            LOOKING.1.notify_one();
        }
    }
    let done = Done;
    let (send, found) = mpsc::channel();
    let work = move || {
        let _done = done;
        let find = || {
            let mut copies: Vec<_> = backups(&root, &into)?.iter().filter_map(|b| Some((b.file_name()?.to_string_lossy().into_owned(), made(b)?))).collect();
            copies.reverse();
            Ok(Found { copies, points: points::times(&root, &into)? })
        };
        let _ = send.send(find());
    };
    std::thread::Builder::new().spawn(work).map_err(|e| e.to_string())?;
    found.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap_or_else(|_| Err(busy()))
}

impl Web {
    /// Answers everything below `PATH`.
    pub(super) fn administration(&self, r: &Request) -> Result<String, Failure> {
        let person = self.person(r)?;
        // Without users this would let every program here make itself one. The role is known without the
        // tables, so that the state can be seen also if they are damaged.
        if person.token.is_empty() || !person.roles.iter().any(|r| r == EVERYTHING) {
            return Err(forbidden("die Verwaltung sieht nur, wer sich anmeldet und die Rolle 'alles' hat"));
        }
        match (r.method.as_str(), &r.path[PATH.len()..]) {
            ("GET", "zustand") => Ok(self.condition()),
            ("GET", "nutzer") => self.list_users(&person),
            ("GET", "rechte") => self.explain_rights(r),
            ("POST", "nutzer") => self.manage_user(r, &person),
            ("GET", "sicherungen") => Ok(self.list_backups()),
            ("GET", "staende") => self.list_shipped(),
            ("GET", "quellen") => self.list_sources(&person),
            ("POST", "quellen") => self.manage_source(r, &person),
            ("GET", "nachrichten") => self.list_messages(&person),
            ("POST", "nachrichten") => self.manage_message(r, &person),
            ("POST", "update") => self.ask_for_update(r, &person),
            _ => Err(("404 Not Found", super::UNKNOWN.into())),
        }
    }

    /// Differs when the pages that show the server have something new to say, and every minute.
    pub(super) fn administration_state(&self) -> String {
        let now = now();
        let wrong: Vec<String> = self.watch.all(now).into_iter().map(|t| t.text).collect();
        let points = self.points.lock().unwrap_or_else(PoisonError::into_inner).clone();
        crate::build::checksum(format!("{} {wrong:?} {:?} {points:?} {}", now / 60_000_000, *self.backup(), self.show_update()).as_bytes())
    }

    /// How the server is. Asks nothing that waits for the tables, because they may be what hangs.
    fn condition(&self) -> String {
        let now = now();
        let mut wrong: Vec<String> = self.watch.all(now).iter().map(|t| list([text(t.title), text(&t.text)])).collect();
        if self.watch.hangs(now) {
            wrong.insert(0, texts(["Plattform hängt", "Seit über zwei Minuten kommt niemand an die Tabellen. Das Log der Plattform sagt vielleicht, warum."]));
        }
        let unknown = self.watch.unknown();
        let checks = self.watch.checks(now);
        let waiting = unknown.iter().filter(|u| !checks.iter().any(|c| c.0 == **u)).map(|k| list([text(name_of(k)), "null".into(), "null".into()]));
        let checks = checks.iter().map(|(key, fine, last)| list([text(name_of(key)), fine.to_string(), maybe(last.map(show_time))])).chain(waiting);
        let room = |(key, room): (&&str, &watch::Room)| list([text(name_of(key)), room.free.to_string(), room.total.to_string()]);
        let until = self.tls.as_ref().and_then(Tls::validity).map(|v| show_time(v.until));
        format!("{{\"zustand\":{},\"stand\":{},\"probleme\":{},\"pruefungen\":{},\"platten\":{},\"version\":{},\"neuer\":{},\"start\":{},\"verschluesselt\":{},\"zertifikat\":{},\"angemeldet\":{},\"nachrichten\":{},\"update\":{}}}",
            text(&self.administration_state()), text(self.watch.health(now).name()), list(wrong), list(checks), list(self.watch.rooms().iter().map(room)),
            text(env!("CARGO_PKG_VERSION")), newer().map_or("null".into(), |(n, page)| texts([n, page])), text(&show_time(self.start)),
            self.tls.is_some(), maybe(until), self.sessions.people(), list(self.told().iter().map(|(name, way, failed)| texts([name, way, failed]))), self.show_update())
    }

    fn list_users(&self, me: &Person) -> Result<String, Failure> {
        let users = self.users.read().map_err(wrong)?.unwrap_or_default();
        let transport = Transport::of(&self.root).releasers();
        let releases = |n: &str| transport.as_ref().is_ok_and(|(all, _)| all.iter().any(|r| r == n));
        let user = |(n, u): (&String, &User)| format!("{{\"name\":{},\"rollen\":{},\"ich\":{},\"gibt_frei\":{}}}", text(n), texts(&u.roles), *n == me.name, releases(n));
        let (p, _) = self.now();
        let roles = p.roles.iter().map(|(n, r)| list([text(n), texts(allows(r))])).chain([list([text(EVERYTHING), texts(["alles, auch diese Verwaltung und das Ausliefern"])])]);
        let company = match self.company() {
            Ok(None) => "null".into(),
            Err(e) => format!("{{\"fehler\":{}}}", text(&e)),
            Ok(Some(c)) => {
                let people = c.people().map_err(wrong)?;
                format!("{{\"art\":{},\"gruppen\":{},\"personen\":{}}}", text(match c.way { Way::Directory(_) => "Active Directory", Way::OpenId(_) => "Anbieter der Firma" }),
                    list(c.groups.iter().map(|(g, r)| list([text(g), texts(r)]))), list(people.iter().map(|(n, k)| list([text(n), texts(&k.roles)]))))
            }
        };
        Ok(format!("{{\"nutzer\":{},\"rollen\":{},\"firma\":{company},\"gesperrt\":{}}}", list(users.iter().map(user)), list(roles), maybe(self.may_not_manage(me))))
    }

    /// Why somebody cannot change users here, although they may see them.
    pub(super) fn may_not_manage(&self, me: &Person) -> Option<String> {
        if me.company {
            return Some("Ändern kann Nutzer hier nur, wer mit einem eigenen Passwort von JSSDB angemeldet ist, nicht mit dem Firmenkonto".into());
        }
        match Transport::of(&self.root).releasers() {
            Err(e) => Some(e),
            // With a second name they could release what they have shipped themselves.
            Ok((all, false)) if all.contains(&me.name) => Some(format!("Du darfst auf diesem Server Stände freigeben. Deshalb ändert Nutzer hier jemand anderes, oder du machst es auf dem Server mit '{}'", users_there())),
            Ok(_) => None,
        }
    }

    /// Whether it is still them who sits there. Returns the hash of their password, for `still`. `undone` is what does not happen otherwise.
    pub(super) fn confirmed(&self, r: &Request, me: &Person, undone: &str) -> Result<String, Failure> {
        let users = self.users.read().map_err(wrong)?.unwrap_or_default();
        self.sessions.confirm(&users, &me.name, needed(r, "passwort")?).map_err(|e| {
            if e != WRONG {
                return wrong(e);
            }
            // Somebody else may sit there now.
            let dir = self.root.join("zugang");
            let noted = guarded(&dir, || note(&dir, &me.name, "rechte", &format!("Falsches Passwort in der Verwaltung, {undone}")));
            noted.err().map_or(wrong("dein Passwort stimmt nicht".into()), wrong)
        })
    }

    /// Create, change or delete a user. Returns a new password if there is one.
    fn manage_user(&self, r: &Request, me: &Person) -> Result<String, Failure> {
        if let Some(why) = self.may_not_manage(me) {
            return Err(forbidden(&why));
        }
        let name = user_name(needed(r, "name")?).ok_or_else(|| wrong("ein Name besteht aus höchstens 60 Buchstaben, Ziffern und . - _ @".into()))?;
        let action = needed(r, "aktion")?;
        let all = |what: &str| r.values.iter().filter(|(n, _)| n == what).map(|(_, v)| v.clone()).collect::<Vec<_>>();
        let (mut roles, seen) = (all("rolle"), all("vorher"));
        roles.sort();
        roles.dedup();
        match action {
            "anlegen" | "rollen" => {
                if roles.is_empty() {
                    return Err(wrong("wähle mindestens eine Rolle".into()));
                }
                self.app().project.known_roles(&roles).map_err(wrong)?;
            }
            "passwort" | "loeschen" => {}
            _ => return Err(wrong(format!("die Aktion '{action}' gibt es nicht"))),
        }
        let own = self.confirmed(r, me, &format!("Nutzer '{name}' ist nicht geändert"))?;
        let made = if matches!(action, "anlegen" | "passwort") { Some(self.sessions.make_password().map_err(wrong)?) } else { None };
        // Everything is checked with the files locked, because others can change them at the same time, also on the server.
        self.users.change(&me.name, |users| {
            // Whoever changes something stays, so there is always an administrator left.
            still(users, &me.name, &own)?;
            if name == me.name {
                return Err("dich selbst kannst du hier nicht ändern. Das macht jemand anderes mit der Rolle 'alles'. Dein Passwort änderst du unter 'Passwort ändern'".into());
            }
            if let Some(why) = self.may_not_manage(me) {
                return Err(why);
            }
            // Whoever knows the password of a releaser can release, also under a name that is only going to be created.
            if made.is_some() && Transport::of(&self.root).releasers()?.0.contains(&name) {
                return Err(format!("'{name}' darf auf diesem Server Stände freigeben. Anlegen und ein neues Passwort vergeben geht dann nur auf dem Server: {}", users_there()));
            }
            let missing = || format!("den Nutzer '{name}' gibt es nicht mehr");
            match (action, &made) {
                ("anlegen", Some((_, hash))) => {
                    if users.contains_key(&name) {
                        return Err(format!("den Nutzer '{name}' gibt es schon"));
                    }
                    if company::is_taken(&self.root, &name)? {
                        return Err(format!("unter dem Namen '{name}' meldet sich schon jemand mit dem Firmenkonto an"));
                    }
                    users.insert(name.clone(), User { hash: hash.clone(), roles: roles.clone() });
                }
                ("passwort", Some((_, hash))) => users.get_mut(&name).ok_or_else(missing)?.hash.clone_from(hash),
                ("rollen", _) => {
                    let user = users.get_mut(&name).ok_or_else(missing)?;
                    if user.roles != seen {
                        return Err(format!("die Rollen von '{name}' hat inzwischen jemand geändert, auf: {}. Sieh sie dir noch einmal an", user.roles.join(", ")));
                    }
                    user.roles.clone_from(&roles);
                }
                _ => drop(users.remove(&name).ok_or_else(missing)?),
            }
            Ok(())
        }).map_err(wrong)?;
        Ok(format!("{{\"name\":{},\"passwort\":{}}}", text(&name), maybe(made.map(|m| m.0))))
    }

    fn list_backups(&self) -> String {
        let daily = self.backup().clone();
        let [near, far] = self.points.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let next = daily.as_ref().filter(|d| d.1.is_ok()).map(|d| show_time(d.0 + BACKUP_EVERY));
        let found = self.backups.clone().map(|into| look(self.root.clone(), into));
        let (found, failed) = match found {
            Some(Ok(f)) => (Some(f), None),
            Some(Err(e)) => (None, Some(e)),
            None => (None, None),
        };
        let shown = |p: &Option<PathBuf>| maybe(p.as_deref().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.into()).display().to_string()));
        let (copies, series) = found.map_or((Vec::new(), None), |f| (f.copies, Some(f.points)));
        let times = series.as_ref().map_or(&[][..], |s| &s.1);
        format!("{{\"zustand\":{},\"ordner\":{},\"zweiter\":{},\"fehler\":{},\"projekt\":{},\"taeglich\":{},\"naechste\":{},\"kopien\":{},\"laufend\":{},\"zweite\":{},\"reihe\":{},\"zeitpunkte\":{},\"von\":{},\"bis\":{}}}",
            text(&self.administration_state()), shown(&self.backups), shown(&self.second_backup), maybe(failed), text(&project_name(&self.root)), tried(&daily), maybe(next),
            list(copies.iter().map(|(n, at)| texts([n.clone(), show_time(*at)]))), tried(&near), tried(&far),
            maybe(series.as_ref().and_then(|s| Some(s.0.file_name()?.to_string_lossy().into_owned()))), times.len(),
            maybe(times.first().map(|t| show_time(*t))), maybe(times.last().map(|t| show_time(*t))))
    }

    /// Which models were shipped here, with what release, and which were released here.
    fn list_shipped(&self) -> Result<String, Failure> {
        let db: Database = {
            let app: &App = &self.app();
            app.store.database().clone()
        };
        if let Some(t) = db.table(RUNS) {
            t.load().map_err(|e| ("500 Internal Server Error", damaged(&e.to_string())))?;
        }
        let transport = Transport::of(&self.root);
        let (known, releases) = transport.history().map_err(wrong)?;
        let runs = past(&db).filter_map(|l| Some((l.reason.strip_prefix(SHIPPED)?.to_string(), l))).take(MOST);
        let shipped = runs.map(|(version, l)| {
            let own = known.iter().find(|k| k.version == version && k.user == l.user && (l.begin..l.begin + SHIPS).contains(&k.time));
            list([text(&show_time(l.begin)), text(&version), text(&l.user), text(&l.result), text(&l.message),
                maybe(own.map(|k| k.area.clone().unwrap_or_else(|| "alles".into()))), maybe(own.and_then(|k| k.released).map(show_time))])
        });
        let given = releases.iter().take(MOST).map(|r| list([text(&show_time(r.time)), text(&r.version), text(&r.user), maybe(r.area.clone())]));
        let way = ship::files(&self.root).and_then(|files| transport.show(&files));
        Ok(format!("{{\"zustand\":{},\"ausgeliefert\":{},\"freigaben\":{},\"weg\":{},\"gibt_frei\":{}}}", text(&self.administration_state()), list(shipped), list(given),
            text(&way.unwrap_or_else(|e| e)), transport.releases()))
    }
}

/// The command for users on the server itself.
fn users_there() -> &'static str {
    if in_package() { "jssdb-server app nutzer" } else { "jssdb app nutzer" }
}

/// What the folder of the project is called.
pub(super) fn project_name(root: &Path) -> String {
    let whole = root.canonicalize().unwrap_or_else(|_| root.into());
    whole.file_name().map_or("PROJEKT".into(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_check_has_a_name() {
        for c in watch::ALL {
            assert_ne!(name_of(c.key), c.key);
        }
    }
}
