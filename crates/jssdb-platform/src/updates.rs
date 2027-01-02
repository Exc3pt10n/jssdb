//! Asking for a new version of the program from the browser, on a server with the Linux package.
//!
//! The platform has no right to change its own program, and gets none here. It can only leave a note. A service of
//! root sees the note and fetches the newest published version by itself, see `jssdb-server update`. So whoever takes
//! over the platform can at most have a real version installed that is newer, and only if root has allowed this way.

use crate::runs::show_time;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// The unit of the service names the folder in this variable.
pub const VARIABLE: &str = "JSSDB_UPDATE";
/// There once root has allowed it. This and `STATE` are files of root.
const ALLOWED: &str = "erlaubt";
/// How the last update went: one word, the seconds since 1970, and what to tell people.
const STATE: &str = "stand";
/// The only place where the platform can write. What the note says does not matter.
const NOTE: &str = "anfrage/neu";
/// Whoever still works after that was interrupted.
const LONGEST: Duration = Duration::from_secs(2 * 60 * 60);
const MAX_STATE: u64 = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Asked,
    Running(String),
    Done(String, String),
    Failed(String, String),
}

pub struct Updates(PathBuf);

impl Updates {
    pub fn of(folder: &Path) -> Updates {
        Updates(folder.into())
    }

    pub fn allowed(&self) -> bool {
        self.0.join(ALLOWED).exists()
    }

    pub fn state(&self) -> Option<State> {
        if self.0.join(NOTE).exists() {
            return Some(State::Asked);
        }
        let mut text = String::new();
        fs::File::open(self.0.join(STATE)).ok()?.take(MAX_STATE).read_to_string(&mut text).ok()?;
        let mut lines = text.splitn(3, '\n');
        let (word, seconds, said) = (lines.next()?, lines.next()?.parse::<u32>().ok()?, lines.next().unwrap_or("").trim().to_string());
        let at = show_time(i64::from(seconds) * 1_000_000);
        Some(match word {
            "laeuft" if (UNIX_EPOCH + Duration::from_secs(seconds.into())).elapsed().is_ok_and(|e| e > LONGEST) =>
                State::Failed(at, "Das Update wurde unterbrochen. Auf dem Server zeigt 'jssdb-server stand', was zu tun ist.".into()),
            "laeuft" => State::Running(at),
            "fertig" => State::Done(at, said),
            _ => State::Failed(at, said),
        })
    }

    /// Whether one can be asked for now.
    pub fn check(&self) -> Result<(), String> {
        if !self.allowed() {
            return Err("auf diesem Server sind Updates aus dem Browser nicht erlaubt. Erlauben kann sie root mit: jssdb-server update-im-browser an".into());
        }
        match self.state() {
            Some(State::Asked | State::Running(_)) => Err("ein Update läuft schon".into()),
            _ => Ok(()),
        }
    }

    pub fn ask(&self) -> Result<(), String> {
        self.check()?;
        match OpenOptions::new().write(true).create_new(true).open(self.0.join(NOTE)) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Err("ein Update läuft schon".into()),
            Err(e) => Err(format!("das Update lässt sich nicht anfordern: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_root_allows_can_be_asked_for() {
        let dir = std::env::temp_dir().join(format!("jssdb-updates-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("anfrage")).unwrap();
        let u = Updates::of(&dir);
        assert!(u.ask().unwrap_err().contains("update-im-browser") && u.state().is_none());
        fs::write(dir.join(ALLOWED), "").unwrap();
        u.ask().unwrap();
        assert_eq!(u.state(), Some(State::Asked));
        assert!(u.ask().unwrap_err().contains("läuft schon"));
        fs::remove_file(dir.join(NOTE)).unwrap();
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        fs::write(dir.join(STATE), format!("laeuft\n{now}\n")).unwrap();
        assert!(matches!(u.state(), Some(State::Running(_))) && u.ask().is_err());
        // The machine lost its power meanwhile.
        fs::write(dir.join(STATE), format!("laeuft\n{}\n", now - 3 * 3600)).unwrap();
        assert!(matches!(u.state(), Some(State::Failed(_, t)) if t.contains("unterbrochen")));
        fs::write(dir.join(STATE), format!("fehler\n{now}\nFehler: a\nb\n")).unwrap();
        assert!(matches!(u.state(), Some(State::Failed(_, t)) if t == "Fehler: a\nb"));
        for broken in ["", "fertig", "fertig\nx\n"] {
            fs::write(dir.join(STATE), broken).unwrap();
            assert_eq!(u.state(), None);
        }
        u.ask().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
