//! `jssdb app`: what a person or an assistant does with a project.

use crate::backup::{DATABASE, back_up, copy};
use crate::build::{Change, MAX_LOG, compute};
use crate::check::check;
use crate::model::Project;
use crate::access::{EVERYTHING, Reach};
use crate::assistant::Assistant;
use crate::report::report;
use crate::tls::Tls;
use crate::users::{User, Users, hash, new_password, user_name};
use crate::runs::{Run, now, user};
use crate::ship;
use crate::suggest::{name_of, suggest};
use crate::web::{Options, serve};
use jssdb_persist::Store;
use jssdb_storage::Database;
use std::fs;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
jssdb app - Anwendungen aus Textdateien

  jssdb app vorschlag  PROJEKT DATEI [--name NAME] Modell für eine Datei vorschlagen und anlegen
                                                  (CSV, Excel mit --blatt NAME, oder Parquet)
  jssdb app anleitung  PROJEKT                    die Anleitung für AICA und andere KI-Assistenten
                                                  in das Projekt schreiben oder erneuern
  jssdb app mcp        PROJEKT [--rollen A,B]     lesender Zugang für KI-Assistenten (MCP), den sie selbst
                                                  starten. Ohne --rollen sehen sie nur das Modell, sonst
                                                  auch die Daten, die diese Rollen sehen dürfen
  jssdb app pruefen    PROJEKT                    alle Dateien des Modells prüfen
  jssdb app vorschau   PROJEKT                    zeigen, was 'ausfuehren' ändern würde
  jssdb app ausfuehren PROJEKT                    neue Lieferungen laden und Tabellen berechnen;
                                                  bei beiden: --neu rechnet alles aus allen Lieferungen
  jssdb app bericht    PROJEKT NAME               einen Bericht zeigen
  jssdb app starten    PROJEKT [--port N]         Berichte und Planung im Browser, nur auf diesem
                                                  Rechner, bis Strg+C (sonst Port 4080)
           [--adresse IP --zertifikat DATEI --schluessel DATEI]
                                                  verschlüsselt und auch für andere Rechner; dafür
                                                  muss es Nutzer geben. 0.0.0.0 steht für alle Adressen
           [--sicherungen ORDNER]                 jeden Tag dort sichern, die letzten 14 bleiben
  jssdb app sichern    PROJEKT ORDNER             jetzt eine Sicherung in diesem Ordner anlegen
  jssdb app wiederherstellen SICHERUNG PROJEKT    aus einer Sicherung ein neues Projekt machen
  jssdb app nutzer     PROJEKT                    zeigen, wer sich anmelden darf
  jssdb app nutzer     PROJEKT NAME [--rollen A,B] [--neues-passwort | --loeschen]
                                                  anlegen oder ändern. Sobald es Nutzer gibt, verlangt
                                                  die Seite eine Anmeldung. Die Rolle 'alles' gibt es immer
  jssdb app ausliefern PROJEKT https://SERVER:PORT --nutzer NAME [--ca DATEI] [--ja STAND]
                                                  zeigen, was dieser Stand aus Git auf dem Server ändern
                                                  würde, und mit --ja und dem gezeigten STAND ändern.
                                                  Das Passwort steht in JSSDB_PASSWORT, oder er fragt danach

PROJEKT ist ein Ordner. Die Datenbank liegt darin unter 'datenbank', oder mit --data DIR woanders.
Ohne Modell legt 'vorschlag' den Ordner an. Das Format steht in docs/platform.md.";

/// Kept out of Git, because a project is shared and its data often must not be.
const IGNORED: &str = "/daten/\n/datenbank/\n";

/// Tells an assistant how to work on a project. It matches this version of the program.
const SKILL: (&str, &str) = (".agents/skills/jssdb-modell/SKILL.md", include_str!("skill.md"));

/// Lets assistants that know MCP offer the access to the model. Data takes a role, which only the
/// user should add.
const ACCESS: (&str, &str) = (
    ".mcp.json",
    "{\n  \"mcpServers\": {\n    \"jssdb\": {\"command\": \"jssdb\", \"args\": [\"app\", \"mcp\", \".\"]}\n  }\n}\n",
);

type Done = Result<(), String>;

/// Run one command. Results go to `out`, the error is for the user.
pub fn run(args: &[String], out: &mut dyn Write) -> Done {
    let (mut positional, mut data, mut name) = (Vec::new(), None, None);
    let mut sheet = None;
    let mut port = None;
    let (mut anew, mut renew, mut delete) = (false, false, false);
    let (mut into, mut login, mut authority, mut agreed) = (None, None, None, None);
    let (mut roles, mut address, mut certificate, mut key) = (None, None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--data" => &mut data,
            "--name" => &mut name,
            "--blatt" => &mut sheet,
            "--port" => &mut port,
            "--rollen" => &mut roles,
            "--nutzer" => &mut login,
            "--ca" => &mut authority,
            "--ja" => &mut agreed,
            "--sicherungen" => &mut into,
            "--adresse" => &mut address,
            "--zertifikat" => &mut certificate,
            "--schluessel" => &mut key,
            "--neues-passwort" => {
                renew = true;
                continue;
            }
            "--loeschen" => {
                delete = true;
                continue;
            }
            "--neu" => {
                anew = true;
                continue;
            }
            "--help" | "-h" => return say(out, USAGE),
            a if a.starts_with("--") => return Err(format!("unbekannte Angabe {a}\n\n{USAGE}")),
            _ => {
                positional.push(a.as_str());
                continue;
            }
        };
        *slot = Some(it.next().ok_or(format!("{a} braucht einen Wert"))?.clone());
    }
    let database = |project: &str| data.clone().map_or(Path::new(project).join("datenbank"), PathBuf::from);
    if (name.is_some() || sheet.is_some()) && positional.first() != Some(&"vorschlag") {
        return Err("--name und --blatt gehören nur zu 'vorschlag'".into());
    }
    if anew && !matches!(positional.first(), Some(&"vorschau" | &"ausfuehren")) {
        return Err("--neu gehört nur zu 'vorschau' und 'ausfuehren'".into());
    }
    if [&port, &address, &certificate, &key, &into].iter().any(|o| o.is_some()) && positional.first() != Some(&"starten") {
        return Err("--port, --adresse, --zertifikat, --schluessel und --sicherungen gehören nur zu 'starten'".into());
    }
    if roles.is_some() && !matches!(positional[..], ["nutzer", _, _] | ["mcp", _]) {
        return Err("--rollen gehört nur zu 'nutzer PROJEKT NAME' und 'mcp PROJEKT'".into());
    }
    if (renew || delete) && !matches!(positional[..], ["nutzer", _, _]) {
        return Err("--neues-passwort und --loeschen gehören nur zu 'nutzer PROJEKT NAME'".into());
    }
    if [&login, &authority, &agreed].iter().any(|o| o.is_some()) && positional.first() != Some(&"ausliefern") {
        return Err("--nutzer, --ca und --ja gehören nur zu 'ausliefern'".into());
    }
    match positional[..] {
        [] => say(out, USAGE),
        ["vorschlag", project, csv] => propose(Path::new(project), Path::new(csv), name, sheet, out),
        ["anleitung", project] => {
            let root = Path::new(project);
            if !root.is_dir() {
                return Err(format!("den Ordner {project} gibt es nicht"));
            }
            write_all(&[(root.join(SKILL.0), SKILL.1.as_bytes())])?;
            say(out, &format!("Geschrieben: {}\nAICA fragt einmal, ob die Anleitung gelten soll.", SKILL.0))?;
            // It may name servers of others too.
            if root.join(ACCESS.0).exists() {
                return Ok(());
            }
            write_all(&[(root.join(ACCESS.0), ACCESS.1.as_bytes())])?;
            say(out, &format!("Geschrieben: {}\nDamit lässt sich in AICA der lesende Zugang zum Modell übernehmen.", ACCESS.0))
        }
        ["mcp", project] => {
            let roles = roles.map_or(Vec::new(), |r| role_names(&r));
            Assistant::new(Path::new(project), Some(&database(project)), roles)?.serve(std::io::stdin().lock(), out)
        }
        ["pruefen", project] => {
            let p = checked(project)?;
            let raw = p.tables.values().filter(|t| t.kind == crate::model::Kind::Raw).count();
            say(out, &format!(
                "In Ordnung: {} Merkmale, {} Rohdaten, {} Tabellen, {} Sichten, {} Berichte, {} Übersichten, {} Planungen",
                p.traits.len(), raw, p.tables.len() - raw, p.views.len(), p.reports.len(), p.overviews.len(), p.plannings.len()))
        }
        ["vorschau", project] => {
            let p = checked(project)?;
            let dir = database(project);
            // Opening a database would create it.
            let db = if dir.is_dir() { open(&dir)?.database().clone() } else { Database::default() };
            show(&compute(&p, &db, anew)?, out)?;
            say(out, "Das ist nur eine Vorschau, es wurde nichts geändert.")
        }
        ["ausfuehren", project] => {
            let p = checked(project)?;
            let mut s = open(&database(project))?;
            let user = user();
            let run = Run { begin: now(), reason: "Befehl", user: &user };
            run.alone(&p, &mut s, anew, &mut |changes| {
                // Whoever closed the output still wants the run.
                let _ = show(changes, out);
            })?;
            say(out, "Gespeichert.")
        }
        ["bericht", project, name] => {
            let p = checked(project)?;
            let dir = database(project);
            if !dir.is_dir() {
                return Err(format!("es gibt noch keine Daten. Zuerst: jssdb app ausfuehren {project}"));
            }
            say(out, report(&p, name, &Reach::All, open(&dir)?.database())?.to_text().trim_end())
        }
        ["nutzer", project] => {
            let Some(users) = Users::of(Path::new(project)).read()? else {
                return say(out, "Es gibt keine Nutzer. Wer diesen Rechner benutzt, darf alles");
            };
            for (name, u) in &users {
                say(out, &format!("{name}: {}", u.roles.join(", ")))?;
            }
            Ok(())
        }
        ["nutzer", project, name] => change_user(project, name, roles, renew, delete, out),
        ["ausliefern", project, url] => {
            checked(project)?;
            let root = Path::new(project);
            let mut client = ship::Client::new(url, authority.as_deref().map(Path::new))?;
            let (version, files) = (ship::version(root)?, ship::files(root)?);
            let login = login.ok_or("es fehlt --nutzer NAME, jemand mit der Rolle 'alles' auf dem Server")?;
            let password = match std::env::var("JSSDB_PASSWORT") {
                Ok(p) => p,
                Err(_) => rpassword::prompt_password(format!("Passwort von {login}: "))
                    .map_err(|e| format!("kein Passwort: {e}. Es kann auch in der Umgebungsvariable JSSDB_PASSWORT stehen"))?,
            };
            say(out, client.ship(&login, &password, &version, &files, agreed.as_deref())?.trim_end())
        }
        ["sichern", project, into] => {
            let dir = existing(&database(project))?;
            let made = back_up(Path::new(project), open(&dir)?.database(), Path::new(into))?;
            say(out, &format!("Gesichert und geprüft: {}", made.display()))
        }
        ["wiederherstellen", from, to] => {
            let dir = existing(&Path::new(from).join(DATABASE))?;
            copy(Path::new(from), open(&dir)?.database(), None, Path::new(to))?;
            say(out, &format!("Wiederhergestellt und geprüft: {to}\nWeiter mit: jssdb app starten {to}"))
        }
        ["starten", project] => {
            if ship::whole(Path::new(project)).is_err() {
                // Fails while a server has the database, which may be replacing the files right now.
                let _alone = open(&existing(&database(project))?)?;
                ship::undo(Path::new(project))?;
            }
            let p = checked(project)?;
            let port: u16 = port.map_or(Ok(4080), |p| p.parse().map_err(|_| format!("'{p}' ist kein Port")))?;
            let ip: IpAddr = address.map_or(Ok(Ipv4Addr::LOCALHOST.into()), |a| a.parse().map_err(|_| format!("'{a}' ist keine IP-Adresse")))?;
            let tls = match (certificate, key) {
                (None, None) => None,
                (Some(c), Some(k)) => Some(Tls::read(Path::new(&c), Path::new(&k))?),
                _ => return Err("--zertifikat und --schluessel gehören zusammen".into()),
            };
            let mut s = open(&database(project))?;
            // Each start makes room for the entries to come.
            if s.log_bytes() > MAX_LOG {
                s.checkpoint().map_err(|e| e.to_string())?;
            }
            let listener = TcpListener::bind((ip, port)).map_err(|e| format!("{ip}, Port {port}: {e}"))?;
            let at = listener.local_addr().map_err(|e| e.to_string())?;
            say(out, &format!("Läuft auf {}://{at} bis Strg+C", if tls.is_some() { "https" } else { "http" }))?;
            out.flush().map_err(|e| e.to_string())?;
            serve(&listener, p, s, Options { tls, backups: into.map(PathBuf::from) }).map_err(|e| e.to_string())
        }
        _ => Err(format!("so geht der Befehl nicht\n\n{USAGE}")),
    }
}

fn say(out: &mut dyn Write, text: &str) -> Done {
    writeln!(out, "{text}").map_err(|e| e.to_string())
}

/// Opening would create a database that is not there.
fn existing(dir: &Path) -> Result<PathBuf, String> {
    if dir.is_dir() { Ok(dir.into()) } else { Err(format!("{} gibt es nicht", dir.display())) }
}

fn open(dir: &Path) -> Result<Store, String> {
    let store = Store::open(dir).map_err(|e| format!("Datenbank {}: {e}", dir.display()))?;
    // Tools that go back to an earlier state of a project, such as the undo of AICA, leave out what
    // Git ignores. Otherwise they would take entries out of the database, or damage it.
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n").map_err(|e| format!("{}: {e}", ignore.display()))?;
    }
    Ok(store)
}

pub fn read(project: &Path) -> Result<Project, String> {
    ship::whole(project)?;
    let (p, problems) = Project::read(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let problems = check(&p, problems);
    if problems.is_empty() {
        return Ok(p);
    }
    let lines: Vec<_> = problems.iter().map(ToString::to_string).collect();
    Err(format!("{} Fehler im Modell\n{}", lines.len(), lines.join("\n")))
}

fn checked(project: &str) -> Result<Project, String> {
    let p = read(Path::new(project))?;
    if p.tables.is_empty() {
        return Err(format!("in {project} gibt es noch kein Modell. Einen Anfang macht: jssdb app vorschlag {project} DATEI.csv"));
    }
    Ok(p)
}

pub fn show(changes: &[Change], out: &mut dyn Write) -> Done {
    for c in changes {
        let before = c.before.map_or("neu".into(), |b| format!("vorher {b}"));
        say(out, &format!("{}: {} Zeilen ({before}), {}", c.table, c.after, c.note))?;
        for w in &c.warnings {
            say(out, &format!("  Achtung: {w}"))?;
        }
    }
    Ok(())
}

fn role_names(list: &str) -> Vec<String> {
    list.split(',').map(|r| r.trim().to_string()).collect()
}

fn change_user(project: &str, name: &str, roles: Option<String>, renew: bool, delete: bool, out: &mut dyn Write) -> Done {
    let p = checked(project)?;
    let name = user_name(name).ok_or("ein Name besteht aus Buchstaben, Ziffern und . - _ @".to_string())?;
    if delete && (renew || roles.is_some()) {
        return Err("--loeschen geht nur allein".into());
    }
    let roles = roles.map(|r| role_names(&r));
    p.known_roles(roles.as_deref().unwrap_or_default())?;
    let password = new_password()?;
    let new = hash(&password)?;
    let (message, told) = Users::of(Path::new(project)).change(|users| {
        if delete {
            users.remove(&name).ok_or(format!("den Nutzer '{name}' gibt es nicht"))?;
            return Ok((format!("'{name}' ist gelöscht"), false));
        }
        if let Some(u) = users.get_mut(&name) {
            if roles.is_none() && !renew {
                return Err(format!("den Nutzer '{name}' gibt es schon. Ändern lässt er sich mit --rollen oder --neues-passwort"));
            }
            if let Some(r) = roles {
                u.roles = r;
            }
            if renew {
                u.hash = new;
            }
            return Ok((format!("'{name}' ist geändert, Rollen: {}", u.roles.join(", ")), renew));
        }
        let roles = roles.ok_or(format!("den Nutzer '{name}' gibt es noch nicht. Zum Anlegen fehlt --rollen, etwa --rollen {EVERYTHING}"))?;
        let message = format!("'{name}' ist angelegt, Rollen: {}", roles.join(", "));
        users.insert(name, User { hash: new, roles });
        Ok((message, true))
    })?;
    say(out, &message)?;
    if told {
        say(out, &format!("Passwort: {password}\nEs wird nur jetzt gezeigt und lässt sich auf der Seite ändern."))?;
    }
    Ok(())
}

fn write_all(files: &[(PathBuf, &[u8])]) -> Done {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    for (path, content) in files {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| failed(dir, e))?;
        }
        fs::write(path, content).map_err(|e| failed(path, e))?;
    }
    Ok(())
}

fn propose(project: &Path, csv: &Path, name: Option<String>, sheet: Option<String>, out: &mut dyn Write) -> Done {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let bytes = fs::read(csv).map_err(|e| failed(csv, e))?;
    let p = if project.exists() { read(project)? } else { Project { root: project.into(), ..Project::default() } };
    let name = name.unwrap_or_else(|| name_of(&csv.file_stem().unwrap_or_default().to_string_lossy()));

    // A file within the project stays where it is, any other one is copied into it.
    let inside = |root: PathBuf| Some(csv.canonicalize().ok()?.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/"));
    let within = project.canonicalize().ok().and_then(inside);
    let file = within.clone().unwrap_or_else(|| {
        let end = csv.extension().map_or("csv".into(), |e| e.to_string_lossy().to_lowercase());
        format!("daten/{name}.{end}")
    });
    let s = suggest(&p, &name, &file, sheet, &bytes).map_err(|e| format!("{}: {e}", csv.display()))?;

    let mut files: Vec<(PathBuf, &[u8])> = s.files.iter().map(|(f, text)| (project.join(f), text.as_bytes())).collect();
    if within.is_none() {
        files.push((project.join(&file), &bytes));
    }
    if let Some((path, _)) = files.iter().find(|(f, _)| f.exists()) {
        return Err(format!("{} gibt es schon, deshalb wurde nichts angelegt. Gib mit --name einen anderen Namen an", path.display()));
    }
    let ignore = project.join(".gitignore");
    if !ignore.exists() {
        files.push((ignore, IGNORED.as_bytes()));
    }
    let skill = project.join(SKILL.0);
    if !skill.exists() {
        files.push((skill, SKILL.1.as_bytes()));
    }
    let access = project.join(ACCESS.0);
    if !access.exists() {
        files.push((access, ACCESS.1.as_bytes()));
    }
    write_all(&files)?;
    read(project)?;
    say(out, "Angelegt:")?;
    for (f, _) in &s.files {
        say(out, &format!("  {f}"))?;
    }
    say(out, "\nBitte klären, bevor Daten geladen werden:")?;
    for (i, q) in s.questions.iter().enumerate() {
        say(out, &format!("  {}. {q}", i + 1))?;
    }
    say(out, &format!("\nWeiter mit: jssdb app vorschau {}", project.display()))
}
