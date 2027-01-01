//! What to tell people when files cannot be written.

use jssdb_persist::Error;
use std::io::{self, ErrorKind};

const FULL: &str = "Die Festplatte ist voll. Schaffe Platz und versuche es noch einmal";

/// A reason in words for people who do not know the operating system.
pub trait Reason {
    fn reason(&self) -> String;
}

impl Reason for io::Error {
    fn reason(&self) -> String {
        match self.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => FULL.into(),
            _ => self.to_string(),
        }
    }
}

impl Reason for Error {
    fn reason(&self) -> String {
        match self {
            Error::Full(_) => FULL.into(),
            Error::Failed => "Ein früheres Speichern ist gescheitert und ließ sich noch nicht zurücknehmen. Ist die Festplatte voll, \
                 schaffe Platz und versuche es noch einmal. Sonst starte die Plattform neu"
                .into(),
            e => e.to_string(),
        }
    }
}

impl Reason for &str {
    fn reason(&self) -> String {
        (*self).into()
    }
}

/// Why the database has not taken something.
pub fn not_stored(e: Error) -> String {
    format!("nicht gespeichert: {}", e.reason())
}
