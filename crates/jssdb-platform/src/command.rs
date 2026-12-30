//! `jssdb app`: what a person or an assistant does with a project.

use crate::build::{Change, MAX_LOG, compute};
use crate::check::check;
use crate::model::Project;
use crate::report::report;
use crate::runs::{Run, now, user};
use crate::suggest::{name_of, suggest};
use crate::web::serve;
use jssdb_persist::Store;
use jssdb_storage::Database;
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
jssdb app - Anwendungen aus Textdateien

  jssdb app vorschlag  PROJEKT DATEI [--name NAME] Modell für eine Datei vorschlagen und anlegen
                                                  (CSV, Excel mit --blatt NAME, oder Parquet)
  jssdb app anleitung  PROJEKT                    die Anleitung für AICA und andere KI-Assistenten
                                                  in das Projekt schreiben oder erneuern
  jssdb app pruefen    PROJEKT                    alle Dateien des Modells prüfen
  jssdb app vorschau   PROJEKT                    zeigen, was 'ausfuehren' ändern würde
  jssdb app ausfuehren PROJEKT                    neue Lieferungen laden und Tabellen berechnen;
                                                  bei beiden: --neu rechnet alles aus allen Lieferungen
  jssdb app bericht    PROJEKT NAME               einen Bericht zeigen
  jssdb app starten    PROJEKT [--port N]         Berichte und Planung im Browser, nur auf diesem
                                                  Rechner, bis Strg+C (sonst Port 4080)

PROJEKT ist ein Ordner. Die Datenbank liegt darin unter 'datenbank', oder mit --data DIR woanders.
Ohne Modell legt 'vorschlag' den Ordner an. Das Format steht in docs/platform.md.";

/// Kept out of Git, because a project is shared and its data often must not be.
const IGNORED: &str = "/daten/\n/datenbank/\n";

/// Tells an assistant how to work on a project. It matches this version of the program.
const SKILL: (&str, &str) = (".agents/skills/jssdb-modell/SKILL.md", include_str!("skill.md"));

type Done = Result<(), String>;

/// Run one command. Results go to `out`, the error is for the user.
pub fn run(args: &[String], out: &mut dyn Write) -> Done {
    let (mut positional, mut data, mut name) = (Vec::new(), None, None);
    let mut sheet = None;
    let mut port = None;
    let mut anew = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--data" => &mut data,
            "--name" => &mut name,
            "--blatt" => &mut sheet,
            "--port" => &mut port,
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
    if port.is_some() && positional.first() != Some(&"starten") {
        return Err("--port gehört nur zu 'starten'".into());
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
            say(out, &format!("Geschrieben: {}\nAICA fragt einmal, ob die Anleitung gelten soll.", SKILL.0))
        }
        ["pruefen", project] => {
            let p = checked(project)?;
            let raw = p.tables.values().filter(|t| t.kind == crate::model::Kind::Raw).count();
            say(out, &format!(
                "In Ordnung: {} Merkmale, {} Rohdaten, {} Tabellen, {} Sichten, {} Berichte, {} Planungen",
                p.traits.len(), raw, p.tables.len() - raw, p.views.len(), p.reports.len(), p.plannings.len()))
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
            say(out, report(&p, name, open(&dir)?.database())?.to_text().trim_end())
        }
        ["starten", project] => {
            let p = checked(project)?;
            let port: u16 = port.map_or(Ok(4080), |p| p.parse().map_err(|_| format!("'{p}' ist kein Port")))?;
            let mut s = open(&database(project))?;
            // Each start makes room for the entries to come.
            if s.log_bytes() > MAX_LOG {
                s.checkpoint().map_err(|e| e.to_string())?;
            }
            let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("Port {port}: {e}"))?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            say(out, &format!("Läuft auf http://127.0.0.1:{port} bis Strg+C"))?;
            out.flush().map_err(|e| e.to_string())?;
            serve(&listener, p, s).map_err(|e| e.to_string())
        }
        _ => Err(format!("so geht der Befehl nicht\n\n{USAGE}")),
    }
}

fn say(out: &mut dyn Write, text: &str) -> Done {
    writeln!(out, "{text}").map_err(|e| e.to_string())
}

fn open(dir: &Path) -> Result<Store, String> {
    Store::open(dir).map_err(|e| format!("Datenbank {}: {e}", dir.display()))
}

pub fn read(project: &Path) -> Result<Project, String> {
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

fn show(changes: &[Change], out: &mut dyn Write) -> Done {
    for c in changes {
        let before = c.before.map_or("neu".into(), |b| format!("vorher {b}"));
        say(out, &format!("{}: {} Zeilen ({before}), {}", c.table, c.after, c.note))?;
        for w in &c.warnings {
            say(out, &format!("  Achtung: {w}"))?;
        }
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
