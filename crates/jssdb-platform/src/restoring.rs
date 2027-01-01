//! Getting a project back from a backup of either kind, for good or only to see whether it works.

use crate::access::Reach;
use crate::backup::{DATABASE, copy, failed, fresh};
use crate::command::{open, read};
use crate::database::{ident, query};
use crate::model::{Journal, Project};
use crate::report::as_text;
use crate::runs::show_time;
use crate::users::{create_private_dir, guarded, random_text};
use crate::{points, protocol, ship};
use jssdb_storage::Database;
use jssdb_types::Value;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Make a new project of a backup, and say of which state.
pub fn restore(from: &Path, moment: Option<&str>, to: &Path, who: &str) -> Result<String, String> {
    let moment = moment.map(points::moment).transpose()?;
    let state = if points::is_series(from) {
        let mut time = 0;
        fresh(to, |new| {
            time = points::restore(from, moment, new)?;
            // Saved while a model was shipped. Nobody is at work here, so the old one counts.
            ship::undo(new)?;
            // Who was deleted since. The list in the point is as old as the point.
            let access = new.join("zugang");
            if from.join(crate::person::LIST).exists() {
                guarded(&access, || crate::person::copy_list_from(from, &access))?;
            }
            Ok(())
        })?;
        format!("Stand vom {}", show_time(time))
    } else {
        let dir = from.join(DATABASE);
        if !dir.is_dir() {
            return Err(no_backup(from));
        }
        if moment.is_some() {
            return Err(failed(from, &"ist die Sicherung eines einzigen Zeitpunkts. --zeitpunkt geht mit einem Ordner, dessen Name mit -laufend endet"));
        }
        copy(from, open(&dir)?.database(), None, to)?;
        format!("Sicherung {}", from.display())
    };
    let state = match forget_again(to, who) {
        Ok(0) => state,
        Ok(n) => format!("{state}. Darin standen noch gelöschte Personen, die jetzt auch hier fehlen, geänderte und gelöschte Zeilen: {n}"),
        // Nobody should work with it, but it may be all that is left.
        Err(e) => format!("{state}. ACHTUNG: Darin können Personen stehen, die später gelöscht wurden, und sie ließen sich nicht wieder löschen: {e}"),
    };
    let access = to.join("zugang");
    guarded(&access, || protocol::note(&access, who, "daten", &format!("Wiederhergestellt aus {}: {state}", from.display())))?;
    Ok(state)
}

/// Delete those whose data were deleted after the backup was made.
fn forget_again(to: &Path, who: &str) -> Result<usize, String> {
    if !to.join("zugang").join(crate::person::LIST).exists() {
        return Ok(0);
    }
    let dir = to.join(DATABASE);
    crate::person::again(&read(to)?, &dir, &mut open(&dir)?, who)
}

/// Somebody in a hurry may have named the folder of all backups.
pub fn no_backup(from: &Path) -> String {
    let listed = fs::read_dir(from);
    // After a move, the account of the service often has another number than on the old computer.
    if listed.as_ref().is_err_and(|e| e.kind() == ErrorKind::PermissionDenied) {
        return failed(from, &"darf dieses Konto nicht lesen. Die Sicherung kann trotzdem in Ordnung sein. Gehört der Ordner nach einem Umzug noch dem \
                              Konto des alten Rechners, gib ihn als Administrator dem neuen, mit dem Linux-Paket so: chown -R jssdb:jssdb ORDNER");
    }
    let inside = listed.into_iter().flatten().filter_map(|e| Some(e.ok()?.path()));
    let mut inside: Vec<_> = inside.filter(|p| points::is_series(p) || p.join(DATABASE).is_dir()).map(|p| format!("\n  {}", p.display())).collect();
    inside.sort();
    if inside.is_empty() {
        return failed(from, &if from.is_dir() { "ist keine Sicherung" } else { "gibt es nicht" });
    }
    failed(from, &&*format!("ist selbst keine Sicherung, aber darin liegen:{}", inside.concat()))
}

/// Takes it away again, whatever happens.
struct Gone(PathBuf);
impl Drop for Gone {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Restore a backup into a folder in `room` that is deleted afterwards, and use it: open the database, read the model and
/// compute every report.
pub fn rehearse(from: &Path, moment: Option<&str>, room: &Path, out: &mut dyn Write) -> Result<(), String> {
    let mut say = |text: String| writeln!(out, "{text}").map_err(|e| e.to_string());
    if !room.is_dir() {
        return Err(failed(room, &"gibt es nicht"));
    }
    let place = Gone(room.join(format!("jssdb-probe-{}", &random_text()?[..12])));
    create_private_dir(&place.0).map_err(|e| failed(&place.0, &e))?;
    let root = place.0.join("projekt");
    let begin = Instant::now();
    let state = restore(from, moment, &root, "probe")?;
    say(format!("{state}: zurückgeholt und jede Datei geprüft in {}", lasted(begin)))?;
    let project = read(&root)?;
    let store = open(&root.join(DATABASE))?;
    let db = store.database();
    let rows: usize = db.tables().map(|(_, t)| t.rows()).sum();
    say(format!("Die Datenbank öffnet sich: {} Tabellen mit {rows} Zeilen", db.tables().count()))?;
    if let Some(last) = last_entry(&project, db)? {
        say(format!("Letzte Eingabe in einer Planung: {}", show_time(last)))?;
    }
    let begin = Instant::now();
    let wrong: Vec<String> = project.reports.keys().filter_map(|name| {
        as_text(&project, name, None, &Reach::All, db).err().map(|e| format!("  {name}: {e}"))
    }).collect();
    if !wrong.is_empty() {
        return Err(format!("{} von {} Berichten lassen sich nicht rechnen:\n{}", wrong.len(), project.reports.len(), wrong.join("\n")));
    }
    let which = match project.reports.len() {
        0 => "Das Projekt hat keine Berichte".into(),
        1 => format!("Der einzige Bericht lässt sich rechnen, in {}", lasted(begin)),
        n => format!("Alle {n} Berichte lassen sich rechnen, in {}", lasted(begin)),
    };
    say(which)?;
    say("Die Probe ist gelungen. Der Ordner dafür ist wieder gelöscht, am Projekt und an der Sicherung ist nichts geändert".into())
}

fn lasted(begin: Instant) -> String {
    let seconds = begin.elapsed().as_secs();
    if seconds < 120 { format!("{seconds} Sekunden") } else { format!("{} Minuten", seconds.div_ceil(60)) }
}

/// When somebody last entered something in a planning.
fn last_entry(p: &Project, db: &Database) -> Result<Option<i64>, String> {
    let mut last = None;
    for table in p.plannings.keys().map(|n| Journal::table(n)).filter(|t| db.table(t).is_some()) {
        let found = query(&format!("SELECT MAX({}) AS zuletzt FROM {}", Journal::TIME, ident(&table)), db)?;
        if let Some(Value::Int64(n)) = found.rows.first().map(|r| &r[0]) {
            last = last.max(Some(*n));
        }
    }
    Ok(last)
}
