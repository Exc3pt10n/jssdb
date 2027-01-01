//! A model on its way to a server: which files belong to it, putting them in place there so
//! that a crash leaves either the old or the new ones, and the client that sends them.

use crate::disk::Reason;
use crate::tls::client;
use crate::upload::PIECE;
use crate::web::{RELEASE, SHIP, TAKE, TESTS, UNKNOWN, UPLOAD};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use aws_lc_rs::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Path relative to the project, with `/`, and content.
pub type Files = BTreeMap<String, String>;

/// The old files while new ones take their place.
const OLD: &str = ".alt";
/// In `OLD`, once all of them are there.
const COMPLETE: &str = "vollstaendig";
/// Belong to one computer, not to the model.
const LOCAL: [&str; 3] = ["daten", "datenbank", "zugang"];
/// To compute what a new model changes can take long.
const PATIENCE: Duration = Duration::from_secs(60 * 60);

fn failed(path: &Path, e: &std::io::Error) -> String {
    format!("{}: {}", path.display(), e.reason())
}

/// Whether a path names a file of a model, and nothing outside of it on any system.
fn belongs(path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    let plain = |p: &&str| {
        let stem = p.split('.').next().unwrap_or("").to_ascii_lowercase();
        let device = ["con", "prn", "aux", "nul"].contains(&stem.as_str()) || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")));
        !p.is_empty() && !p.starts_with('.') && !p.ends_with('.') && !device
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    };
    parts.len() <= 5
        && parts.iter().all(plain)
        && !LOCAL.contains(&parts[0].to_ascii_lowercase().as_str())
        && (path.ends_with(".yaml") || path.ends_with(".sql"))
}

/// All files of the model in a project.
pub fn files(root: &Path) -> Result<Files, String> {
    fn visit(dir: &Path, prefix: &str, out: &mut Files) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| failed(dir, &e))? {
            let entry = entry.map_err(|e| failed(dir, &e))?;
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type().map_err(|e| failed(&entry.path(), &e))?;
            if kind.is_dir() {
                // As if there were a model file in it.
                if belongs(&format!("{name}/x.sql")) {
                    visit(&entry.path(), &format!("{name}/"), out)?;
                }
            } else if belongs(&name) {
                let text = fs::read_to_string(entry.path()).map_err(|e| failed(&entry.path(), &e))?;
                out.insert(name, text);
            } else if !name.starts_with('.') && (name.ends_with(".yaml") || name.ends_with(".sql")) {
                // Left out silently, the model would be another one on the server.
                return Err(format!("'{name}': Namen von Modelldateien bestehen hier aus Buchstaben ohne Umlaute, Ziffern und . - _"));
            }
        }
        Ok(())
    }
    let mut out = Files::new();
    visit(root, "", &mut out)?;
    Ok(out)
}

/// Check what somebody sent.
pub fn received(sent: Vec<(String, String)>) -> Result<Files, String> {
    let mut out = Files::new();
    for (path, text) in sent {
        if !belongs(&path) {
            return Err(format!("'{path}' kann keine Datei eines Modells sein"));
        }
        // The same file where capitals make no difference.
        if out.keys().any(|k| k.eq_ignore_ascii_case(&path)) {
            return Err(format!("'{path}' kommt doppelt vor"));
        }
        out.insert(path, text);
    }
    Ok(out)
}

fn write(root: &Path, files: &Files) -> Result<(), String> {
    for (name, text) in files {
        let path = root.join(name);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| failed(dir, &e))?;
        }
        // On a full disk the files that stay as they are must not be lost.
        let is_there = fs::read(&path).is_ok_and(|t| t == text.as_bytes());
        let done = if is_there {
            File::options().write(true).open(&path).and_then(|f| f.sync_all())
        } else {
            File::create(&path).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        };
        done.map_err(|e| failed(&path, &e))?;
    }
    Ok(())
}

/// Write files to a new folder.
pub fn write_new(dir: &Path, files: &Files) -> Result<(), String> {
    if dir.exists() {
        fs::remove_dir_all(dir).map_err(|e| failed(dir, &e))?;
    }
    fs::create_dir_all(dir).map_err(|e| failed(dir, &e))?;
    write(dir, files)
}

fn put(root: &Path, new: &Files) -> Result<(), String> {
    for name in files(root)?.keys().filter(|n| !new.contains_key(*n)) {
        let path = root.join(name);
        fs::remove_file(&path).map_err(|e| failed(&path, &e))?;
    }
    write(root, new)
}

/// Put new files in the place of the old ones, which are kept until `keep` or `undo`.
pub fn replace(root: &Path, new: &Files) -> Result<(), String> {
    let old = root.join(OLD);
    write_new(&old, &files(root)?)?;
    let mark = old.join(COMPLETE);
    File::create(&mark).and_then(|f| f.sync_all()).map_err(|e| failed(&mark, &e))?;
    put(root, new)
}

/// The new files stay.
pub fn keep(root: &Path) -> Result<(), String> {
    let old = root.join(OLD);
    let mark = old.join(COMPLETE);
    fs::remove_file(&mark).map_err(|e| failed(&mark, &e))?;
    // What is left has no meaning without the mark.
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// The old files come back, also after a crash. Does nothing if none were being replaced.
pub fn undo(root: &Path) -> Result<(), String> {
    let old = root.join(OLD);
    if old.join(COMPLETE).exists() {
        put(root, &files(&old)?)?;
        return keep(root);
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// Refuse a mix of old and new files.
pub fn whole(root: &Path) -> Result<(), String> {
    if !root.join(OLD).join(COMPLETE).exists() {
        return Ok(());
    }
    Err(format!("{}: hier wird gerade ein Modell ausgeliefert, oder das wurde unterbrochen. Läuft kein Server mehr darauf, \
                 holt 'jssdb app starten' das alte Modell zurück", root.display()))
}

/// The files that differ, one per line.
pub fn differences(old: &Files, new: &Files) -> String {
    let mut out = String::new();
    for name in old.keys().chain(new.keys().filter(|n| !old.contains_key(*n))) {
        let what = match (old.get(name), new.get(name)) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(_), Some(_)) => "geändert",
            (None, _) => "neu",
            (_, None) => "gelöscht",
        };
        let _ = writeln!(out, "  {name}: {what}");
    }
    if out.is_empty() { "  keine Datei ist anders\n".into() } else { out }
}

/// Tells whether the same files would replace the same files. Not a protection against forgery.
pub fn fingerprint(old: &Files, new: &Files) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for files in [old, new] {
        for part in files.iter().flat_map(|(n, t)| [n, t]) {
            for b in (part.len() as u64).to_le_bytes().iter().chain(part.as_bytes()) {
                hash = (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        hash = hash.rotate_left(7).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// How Git calls this content, as it is and with the line ends of Unix. Git may have changed them.
fn blobs(text: &str) -> [String; 2] {
    let name = |t: &str| {
        let mut c = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
        c.update(format!("blob {}\0", t.len()).as_bytes());
        c.update(t.as_bytes());
        c.finish().as_ref().iter().fold(String::new(), |s, b| s + &format!("{b:02x}"))
    };
    [name(text), name(&text.replace("\r\n", "\n"))]
}

/// Behind the text of a preview, before the list of `present`.
const PRESENT: &str = "\n\0";

/// The files of a server that a new model changes or deletes, for a client that can look them up in Git.
pub fn present(old: &Files, new: &Files) -> String {
    let changed = old.iter().filter(|(name, text)| new.get(*name) != Some(text));
    changed.fold(PRESENT.into(), |s, (name, text)| s + &format!("{name} {}\n", blobs(text).join(" ")))
}

/// Files of the server whose content was never part of the commit here or of those before it.
/// Somebody else has shipped them, or this is a way back.
fn foreign(project: &Path, present: &str) -> Vec<String> {
    let mut files: BTreeMap<&str, Vec<&str>> = present.lines().filter_map(|l| {
        let mut parts = l.split(' ');
        Some((parts.next()?, parts.collect()))
    }).collect();
    if files.is_empty() {
        return Vec::new();
    }
    // Each line: modes, the content before and after, and the file. With -m also for merges.
    let args = ["log", "-m", "--raw", "--no-abbrev", "--no-renames", "--format=", "HEAD", "--", "."];
    let Ok(done) = git(project, &args) else { return Vec::new() };
    let known: HashSet<&str> = done.split_whitespace().filter(|w| w.len() == 40).collect();
    files.retain(|_, names| !names.iter().any(|n| known.contains(n)));
    files.into_keys().map(String::from).collect()
}

fn git(project: &Path, args: &[&str]) -> Result<String, std::io::Error> {
    let done = std::process::Command::new("git").arg("-C").arg(project).args(args).output()?;
    if done.status.success() { Ok(String::from_utf8_lossy(&done.stdout).trim().into()) } else { Err(std::io::Error::other("git")) }
}

/// The commit that a project stands at. Changes that are not committed are refused, because
/// nobody could say later what was shipped.
pub fn version(project: &Path) -> Result<String, String> {
    let commit = git(project, &["rev-parse", "--short", "HEAD"]).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            return "ausgeliefert wird nur ein Stand aus Git, und der Befehl 'git' fehlt auf diesem Rechner. Installiere Git, zum Beispiel von https://git-scm.com".to_string();
        }
        "ausgeliefert wird nur ein Stand aus Git. Schreib im Ordner des Projekts eine Zeile 'daten/' in die Datei .gitignore, \
         denn echte Daten gehören nicht in Git. Dann:\n  git init\n  git add .\n  git commit -m \"Erster Stand\"".into()
    })?;
    let git = |args: &[&str]| git(project, args).ok();
    match git(&["status", "--porcelain", "--", "."]) {
        Some(open) if open.is_empty() => {}
        Some(open) => return Err(format!("diese Änderungen sind noch nicht in Git:\n{open}")),
        None => return Err("git status geht nicht".into()),
    }
    let known = git(&["ls-files", "--", "."]).ok_or("git ls-files geht nicht")?;
    match files(project)?.keys().find(|f| !known.lines().any(|k| k == *f)) {
        Some(ignored) => Err(format!("'{ignored}' ist nicht in Git, vermutlich wegen .gitignore")),
        None => Ok(commit),
    }
}

/// The address of a server, taken apart.
struct Server {
    encrypted: bool,
    /// As the browser would send it.
    host: String,
    name: String,
    port: u16,
}

fn server(url: &str) -> Result<Server, String> {
    let wrong = || format!("'{url}' ist keine Adresse wie https://server.firma.de:4080");
    let (encrypted, rest) = match url.split_once("://").ok_or_else(wrong)? {
        ("https", r) => (true, r),
        ("http", r) => (false, r),
        _ => return Err(wrong()),
    };
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
    if host.is_empty() || !host.chars().all(fits) {
        return Err(wrong());
    }
    let (name, port) = match host.split_once(':') {
        Some((n, p)) => (n, p.parse().map_err(|_| wrong())?),
        None => (host, if encrypted { 443 } else { 80 }),
    };
    if !encrypted && !["127.0.0.1", "localhost"].contains(&name) {
        return Err("ohne Verschlüsselung (https) geht es nur auf dem eigenen Rechner, sonst könnte jemand das Passwort mitlesen".into());
    }
    Ok(Server { encrypted, host: host.into(), name: name.into(), port })
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 4);
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' => out.push(char::from(b)),
            b => drop(write!(out, "%{b:02X}")),
        }
    }
    out
}

/// A client for the few requests that shipping needs.
pub struct Client {
    server: Server,
    tls: Option<Arc<ClientConfig>>,
    cookie: String,
    /// The release that a server may want for a model.
    release: Option<String>,
}

impl Client {
    /// `authority` is a certificate to trust besides those that the system does.
    pub fn new(url: &str, authority: Option<&Path>) -> Result<Client, String> {
        let server = server(url)?;
        let config = match authority {
            _ if !server.encrypted => None,
            None => Some(client(None)?),
            Some(path) => {
                let pem = fs::read(path).map_err(|e| failed(path, &e))?;
                Some(client(Some(&pem)).map_err(|e| format!("{}: {e}", path.display()))?)
            }
        };
        Ok(Client { server, tls: config.map(Arc::new), cookie: String::new(), release: None })
    }

    /// The answer of the server, which may be a refusal, or why there is none.
    fn post(&mut self, path: &str, values: &[(&str, &str)]) -> Result<Result<String, String>, String> {
        let body: Vec<_> = values.iter().map(|(n, v)| format!("{n}={}", encode(v))).collect();
        self.send(path, body.join("&").as_bytes())
    }

    fn send(&mut self, path: &str, body: &[u8]) -> Result<Result<String, String>, String> {
        let at = format!("{}:{}", self.server.name, self.server.port);
        let lost = |e: std::io::Error| {
            let e = e.to_string();
            let hint = if e.contains("UnknownIssuer") {
                ". Dieser Rechner kennt nicht, wer das Zertifikat des Servers ausgestellt hat. Hat eure Firma eine eigene Zertifizierungsstelle, \
                 gib deren Zertifikat als PEM-Datei an: --ca DATEI"
            } else {
                ""
            };
            format!("{at}: {e}{hint}")
        };
        let stream = TcpStream::connect(&at).map_err(lost)?;
        stream.set_read_timeout(Some(PATIENCE)).map_err(lost)?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\nX-JSSDB: 1\r\nAccept: text/plain\r\nCookie: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.server.host, self.cookie, body.len());
        let request = [head.as_bytes(), body].concat();
        let answer = match &self.tls {
            None => exchange(stream, &request),
            Some(config) => {
                let name = ServerName::try_from(self.server.name.clone()).map_err(|e| e.to_string())?;
                let connection = ClientConnection::new(config.clone(), name).map_err(|e| e.to_string())?;
                exchange(StreamOwned::new(connection, stream), &request)
            }
        }.map_err(lost)?;
        let (head, body) = answer.split_once("\r\n\r\n").ok_or(format!("{at}: keine verständliche Antwort"))?;
        if let Some(cookie) = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")) {
            self.cookie = cookie.split(';').next().unwrap_or("").into();
        }
        Ok(if head.starts_with("HTTP/1.1 200 ") { Ok(body.into()) } else { Err(body.into()) })
    }

    /// Ship with this release, the content of its file.
    pub fn with_release(self, release: Option<String>) -> Client {
        Client { release, ..self }
    }

    /// What can be released on a server, or with the code from that answer release it. The text for
    /// the terminal, and the release with a name for its file.
    pub fn release(&mut self, (user, password): (&str, &str), area: Option<&str>, agreed: Option<&str>) -> Result<(String, Option<(String, String)>), String> {
        self.post("/api/anmelden", &[("name", user), ("passwort", password)])??;
        let values: Vec<_> = area.map(|a| ("bereich", a)).into_iter().chain(agreed.map(|a| ("zustimmung", a))).collect();
        let done = self.post(RELEASE, &values);
        let _ = self.post("/api/abmelden", &[]);
        let answer = done?.map_err(|e| if e == UNKNOWN { "der Server kennt noch keine Freigaben. Dort läuft eine ältere Version von JSSDB".into() } else { e })?;
        let v = json(&answer)?;
        let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
        let only = v["bereich"].as_str().map_or(String::new(), |a| format!(" im Bereich {a}"));
        let mut out = format!("Auf dem Server läuft{only} Stand {0}, ausgeliefert von {1} am {2}. Den Namen des Stands hat {1} angegeben.\n", text(&v["stand"]), text(&v["von"]), text(&v["am"]));
        let changed = text(&v["unterschied"]);
        out.push_str(if v["erste"] == true { "Bisher wurde hier noch nichts davon freigegeben. Alles darin:\n" } else { "Seit der letzten Freigabe geändert:\n" });
        out.push_str(if changed.is_empty() { "  nichts\n" } else { &changed });
        let file = &v["freigabe"];
        if let Some(name) = file["name"].as_str() {
            let _ = write!(out, "Freigegeben von {} am {}.", text(&file["von"]), text(&file["am"]));
            return Ok((out, Some((name.into(), text(&file["datei"])))));
        }
        out.push_str(&v["gehtnicht"].as_str().map_or_else(|| format!("Noch nicht freigegeben. Zum Freigeben denselben Befehl mit: --ja {}", text(&v["kennung"])), |why| format!("Noch nicht freigegeben. {why}")));
        Ok((out, None))
    }

    /// Ask what test data would contain, or for the data with the code from that answer.
    pub fn test_data(&mut self, user: &str, password: &str, agreed: Option<&str>) -> Result<String, String> {
        self.post("/api/anmelden", &[("name", user), ("passwort", password)])??;
        let done = self.post(TESTS, &agreed.map(|a| ("zustimmung", a)).into_iter().collect::<Vec<_>>());
        let _ = self.post("/api/abmelden", &[]);
        done?.map_err(|e| if e == UNKNOWN { "der Server kennt noch keine Testdaten. Dort läuft eine ältere Version von JSSDB".into() } else { e })
    }

    /// Ask about a person, or delete them with the code from an answer. See `web::PERSON` for the values.
    pub fn person(&mut self, user: &str, password: &str, values: &[(&str, &str)]) -> Result<String, String> {
        // Deleting wants it once more.
        let mut values = values.to_vec();
        values.extend(values.iter().any(|v| v.0 == "zustimmung").then_some(("passwort", password)));
        self.post("/api/anmelden", &[("name", user), ("passwort", password)])??;
        let done = self.post(crate::web::PERSON, &values);
        let _ = self.post("/api/abmelden", &[]);
        done?.map_err(|e| if e == UNKNOWN { "der Server kann noch keine Personen suchen. Dort läuft eine ältere Version von JSSDB".into() } else { e })
    }

    /// Send a file in pieces. `to` says what it is for. Returns the name it waits under.
    fn upload(&mut self, file: &Path, to: &[(&str, &str)]) -> Result<String, String> {
        let wrong = |e: std::io::Error| failed(file, &e);
        let mut from = File::open(file).map_err(wrong)?;
        let size = from.metadata().map_err(wrong)?.len().to_string();
        let mut begin = vec![("groesse", size.as_str())];
        begin.extend(to);
        let begin: Vec<_> = begin.iter().map(|(n, v)| format!("{n}={}", encode(v))).collect();
        let answer = self.send(&format!("{UPLOAD}?{}", begin.join("&")), b"")?
            .map_err(|e| if e == UNKNOWN { "der Server nimmt noch keine Dateien an. Dort läuft eine ältere Version von JSSDB".into() } else { format!("{}: {e}", file.display()) })?;
        let id = json(&answer)?["lieferung"].as_str().unwrap_or("").to_string();
        let mut at = 0;
        loop {
            let mut piece = Vec::new();
            Read::by_ref(&mut from).take(PIECE as u64).read_to_end(&mut piece).map_err(wrong)?;
            if piece.is_empty() {
                return Ok(id);
            }
            self.send(&format!("{UPLOAD}?lieferung={id}&ab={at}"), &piece)??;
            at += piece.len();
        }
    }

    /// Send a file for a table. Without `agreed` the server only says what would change.
    pub fn deliver(&mut self, (user, password): (&str, &str), table: &str, file: &Path, agreed: Option<&str>) -> Result<String, String> {
        let name = file.file_name().ok_or_else(|| format!("{}: das ist keine Datei", file.display()))?.to_string_lossy().into_owned();
        self.post("/api/anmelden", &[("name", user), ("passwort", password)])??;
        let done = (|| {
            let id = self.upload(file, &[("tabelle", table), ("name", &name)])?;
            let mut values = vec![("lieferung", id.as_str())];
            values.extend(agreed.map(|a| ("zustimmung", a)));
            let answer = self.post(TAKE, &values).map_err(|e| match agreed {
                Some(_) => format!("die Verbindung ist abgebrochen ({e}). Der Server kann die Datei trotzdem übernommen haben. Sieh auf der Seite unter Ladeläufe nach"),
                None => e,
            })??;
            if agreed.is_none() {
                // It comes again with the agreement.
                let _ = self.post(TAKE, &[("lieferung", &id), ("verwerfen", "ja")]);
            }
            Ok::<_, String>(answer)
        })();
        let _ = self.post("/api/abmelden", &[]);
        described(&json(&done?)?)
    }

    /// Send the model. Without `agreed` the server only says what would change.
    pub fn ship(&mut self, project: &Path, (user, password): (&str, &str), version: &str, (files, area): (&Files, Option<&str>), agreed: Option<&str>, deliveries: &[String]) -> Result<String, String> {
        self.post("/api/anmelden", &[("name", user), ("passwort", password)])??;
        let sent = deliveries.iter().map(|d| self.upload(&project.join(d), &[("ziel", d)])).collect::<Result<Vec<_>, _>>();
        let sent = match sent {
            Ok(ids) => ids,
            Err(e) => {
                let _ = self.post("/api/abmelden", &[]);
                return Err(e);
            }
        };
        let release = self.release.clone();
        let mut values = vec![("version", version), ("vorhanden", "ja")];
        values.extend(release.as_deref().map(|f| ("freigabe", f)));
        values.extend(agreed.map(|a| ("zustimmung", a)));
        values.extend(area.map(|a| ("bereich", a)));
        values.extend(sent.iter().map(|id| ("lieferung", id.as_str())));
        for (name, text) in files {
            values.extend([("datei", name.as_str()), ("inhalt", text)]);
        }
        let done = self.post(SHIP, &values);
        // The session would end by itself, only later.
        let _ = self.post("/api/abmelden", &[]);
        done.map_err(|e| match agreed {
            Some(_) => format!("die Verbindung ist abgebrochen ({e}). Der Server kann trotzdem fertig geworden sein. \
                                Derselbe Befehl ohne --ja zeigt, ob noch etwas zu ändern ist"),
            None => e,
        })?.map(|answer| {
            // Older servers do not send the list.
            let Some((text, present)) = answer.split_once(PRESENT) else { return answer };
            let foreign = foreign(project, present);
            if foreign.is_empty() {
                return text.into();
            }
            // Before the last line, which says how to go on.
            let (text, last) = text.rsplit_once('\n').unwrap_or(("", text));
            format!("{text}\nAchtung: Auf dem Server steht etwas, das dein Stand in Git nicht enthält. Mit dem Ausliefern geht es dort verloren: {}.\n\
                     Hat das jemand anderes ausgeliefert, hole dir erst dessen Stand, zum Beispiel mit git pull. Willst du zu einem früheren Stand zurück, \
                     ist es richtig so.\n{last}", foreign.join(", "))
        })
    }
}

fn json(text: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(text).map_err(|_| "der Server antwortet unverständlich".into())
}

/// What the server says about a file, for the terminal.
fn described(v: &serde_json::Value) -> Result<String, String> {
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    let list = |v: &serde_json::Value| v.as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    let Some(print) = v["stand"].as_str() else {
        let _ = writeln!(out, "Übernommen und geladen: {}", text(&v["datei"]));
        for w in list(&v["hinweise"]) {
            let _ = writeln!(out, "  Achtung: {}", text(&w));
        }
        return Ok(out);
    };
    let _ = writeln!(out, "Noch ist nichts geändert.\nDatei auf dem Server: {}, {}", text(&v["datei"]), text(&v["groesse"]));
    if let Some(size) = v["ersetzt"].as_str() {
        let _ = writeln!(out, "  Sie ersetzt die Datei dort mit {size}, die schon geladen ist");
    }
    out.push_str("Daten:\n");
    for t in list(&v["tabellen"]) {
        let before = t[1].as_u64().map_or("neu".into(), |n| format!("vorher {n}"));
        let _ = writeln!(out, "{}: {} Zeilen ({before}), {}", text(&t[0]), t[2], text(&t[3]));
        for w in list(&t[4]) {
            let _ = writeln!(out, "  Achtung: {}", text(&w));
        }
    }
    let _ = write!(out, "Zum Übernehmen denselben Befehl mit: --ja {print}");
    Ok(out)
}

fn exchange(mut stream: impl Read + Write, request: &[u8]) -> std::io::Result<String> {
    stream.write_all(request)?;
    stream.flush()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer)
}

/// Where the server puts a sent model to check it.
pub fn stage(root: &Path) -> PathBuf {
    root.join(".neu")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_a_model_are_taken() {
        for good in ["zeitplan.yaml", "merkmale/a.yaml", "umrechnungen/teil/x-1.sql"] {
            assert!(belongs(good), "{good}");
        }
        for bad in ["", "a.txt", "../a.yaml", "/a.yaml", "a//b.yaml", "a/../b.yaml", "c:/a.yaml", "a\\b.yaml", ".git/a.yaml", ".alt/a.yaml",
            "zugang/nutzer.yaml", "Zugang/nutzer.yaml", "datenbank/x.sql", "daten/x.yaml", "nul.yaml", "merkmale/COM1.yaml", "a./b.yaml", "a/ä.yaml"] {
            assert!(!belongs(bad), "{bad}");
        }
        let two = |a: &str, b: &str| received(vec![(a.into(), "1".into()), (b.into(), "2".into())]);
        assert!(two("a.yaml", "A.yaml").is_err() && two("a.yaml", "b.yaml").is_ok());
    }

    #[test]
    fn a_crash_leaves_the_old_or_the_new_files() {
        let root = std::env::temp_dir().join(format!("jssdb-ship-{}", std::process::id()));
        let of = |list: &[(&str, &str)]| list.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect::<Files>();
        let (old, new) = (of(&[("a/x.yaml", "1"), ("a/y.yaml", "1")]), of(&[("a/x.yaml", "2"), ("b/z.sql", "2")]));
        write_new(&root, &old).unwrap();
        undo(&root).unwrap();
        assert_eq!(files(&root).unwrap(), old);
        replace(&root, &new).unwrap();
        assert_eq!(files(&root).unwrap(), new);
        // Cut off in the middle of it.
        fs::remove_file(root.join("a/x.yaml")).unwrap();
        assert!(whole(&root).is_err());
        undo(&root).unwrap();
        assert!(whole(&root).is_ok());
        assert_eq!(files(&root).unwrap(), old);
        replace(&root, &new).unwrap();
        keep(&root).unwrap();
        undo(&root).unwrap();
        assert_eq!(files(&root).unwrap(), new);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn passwords_go_only_to_encrypted_servers() {
        assert!(server("http://server.firma.de").is_err() && server("ftp://x").is_err() && server("https://a b").is_err());
        let s = server("https://server.firma.de/").unwrap();
        assert_eq!((s.host.as_str(), s.port, s.encrypted), ("server.firma.de", 443, true));
        assert!(server("http://localhost:4080").is_ok());
    }
}
