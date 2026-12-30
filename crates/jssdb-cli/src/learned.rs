//! The file behind `--learned`.

use crate::AnyResult;
use jssdb_engine::Engine;
use jssdb_optimizer::Loaded;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

/// How often a server saves. A killed one loses at most this much.
const INTERVAL: Duration = Duration::from_secs(60);

pub struct LearnedFile {
    path: String,
    /// What the file is known to say, or what need not be written.
    saved: String,
}

impl LearnedFile {
    /// Load the file into the engine if there is one. A file of another kind is an
    /// error, because saving would overwrite it.
    pub fn load(path: &str, engine: &Engine) -> AnyResult<LearnedFile> {
        match std::fs::read(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{path}: {e}").into()),
            Ok(bytes) => match engine.load_learned(&bytes).map_err(|e| format!("{path}: {e}"))? {
                Loaded::Used(r) if r.rejected > 0 => {
                    eprintln!("{path}: skipped {} damaged lines", r.rejected);
                }
                Loaded::Used(_) => {}
                Loaded::Foreign(_) => {
                    eprintln!("{path}: learned on another machine or by another build, starting anew");
                }
            },
        }
        Ok(LearnedFile { path: path.into(), saved: engine.save_learned() })
    }

    /// Replace the file if anything was learned. Failing to is no reason to withhold a
    /// result, so it is only reported.
    pub fn save(&mut self, engine: &Engine) {
        let text = engine.save_learned();
        if text == self.saved {
            return;
        }
        match self.replace(&text) {
            Ok(()) => self.saved = text,
            Err(e) => eprintln!("warning: {}: what was learned is not saved: {e}", self.path),
        }
    }

    /// Under its name there is always a complete file, the old or the new one.
    fn replace(&self, text: &str) -> std::io::Result<()> {
        let new = format!("{}.{}.tmp", self.path, std::process::id());
        let write = || {
            let mut f = File::create(&new)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&new, &self.path)
        };
        write().inspect_err(|_| _ = std::fs::remove_file(&new))
    }
}

/// Saves now and then, and once more at the end.
pub struct Saver {
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

impl Saver {
    pub fn start(mut file: LearnedFile, engine: Arc<Engine>) -> Saver {
        let (stop, stopped) = channel();
        let thread = std::thread::spawn(move || {
            loop {
                let end = stopped.recv_timeout(INTERVAL) != Err(RecvTimeoutError::Timeout);
                file.save(&engine);
                if end {
                    return;
                }
            }
        });
        Saver { stop, thread }
    }

    pub fn finish(self) {
        drop(self.stop);
        let _ = self.thread.join();
    }
}
