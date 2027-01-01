//! The way of a model over several servers: development, quality assurance, production. On one server
//! people release the state that runs there, and the server signs that. Another one takes only states
//! with such a signature, and so needs neither a connection to the first nor the word of whoever ships.
//! Without these settings everybody who may ship does so directly.

use crate::area::{SHARED, part};
use crate::model::Project;
use crate::protocol::{compared, note};
use crate::runs::{now, show_time};
use crate::ship::Files;
use crate::users::{append_private, guarded, random, user_name, write_private};
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const FILE: &str = "transport.json";
/// Left out of backups: whoever has it can release whatever they like.
pub const KEY: &str = "transport.schluessel";
/// What was shipped to this server and released on it, one line each.
const PAST: &str = "transport.jsonl";
/// For each area, and under no name for everything, the files that were released last.
const RELEASED: &str = "transport-stand.json";
/// In front of what is signed, so that a signature never fits anything else.
const SIGNED: &str = "JSSDB-Freigabe-1\n";
/// How long an emergency lets its state through.
const EMERGENCY: i64 = 4 * 60 * 60 * 1_000_000;
/// Enough of a checksum that nobody finds two states with the same.
const SHORT: usize = 32;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |s, b| s + &format!("{b:02x}"))
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let hex = hex.trim();
    (hex.len().is_multiple_of(2) && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| (0..hex.len()).step_by(2).filter_map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect())
}

/// Of a model, or with its name of one area. Git may have changed the line ends.
fn sum(area: Option<&str>, files: &Files) -> String {
    let mut all = Vec::new();
    for part in [SIGNED, area.unwrap_or("")].into_iter().map(String::from).chain(files.iter().flat_map(|(n, t)| [n.clone(), t.replace("\r\n", "\n")])) {
        all.extend((part.len() as u64).to_le_bytes());
        all.extend(part.into_bytes());
    }
    hex(digest(&SHA256, &all).as_ref())
}

fn sum_of(area: Option<&str>, p: &Project, files: &Files) -> String {
    area.map_or_else(|| sum(None, files), |a| sum(area, &part(a, p, files)))
}

/// Somebody at the server lets one state through without a release.
#[derive(Clone, Debug, PartialEq)]
struct Emergency {
    state: String,
    reason: String,
    by: String,
    until: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Settings {
    /// Who may release what runs here. Nobody: this server gives no releases.
    releasers: Vec<String>,
    /// Also what they have shipped here themselves.
    own: bool,
    /// The public key of the server whose releases are needed here.
    only: Option<String>,
    emergency: Option<Emergency>,
}

pub struct Transport {
    dir: PathBuf,
}

/// What ran here or was released here.
struct Past {
    lines: Vec<Value>,
}

/// A model that was shipped here or released here.
pub struct Event {
    pub time: i64,
    pub user: String,
    pub version: String,
    /// Only this one.
    pub area: Option<String>,
    /// When a shipped one was released on the server before.
    pub released: Option<i64>,
}

/// Why a model may be shipped to this server.
pub struct Admitted {
    /// For the preview and the protocol.
    pub text: String,
    /// When the release was given.
    given: Option<i64>,
    emergency: bool,
}

pub enum Entrance {
    /// This server takes everything.
    Free,
    Admitted(Admitted),
    /// Why not, and what helps.
    Refused(String),
}

fn text<'a>(v: &'a Value, name: &str) -> &'a str {
    v[name].as_str().unwrap_or("")
}

fn time(v: &Value, name: &str) -> i64 {
    v[name].as_i64().unwrap_or(0)
}

fn area(v: &Value) -> Option<&str> {
    v["bereich"].as_str()
}

/// A text as somebody has to judge it: no sign may hide or overwrite others, in a terminal either.
fn visible(text: &str) -> String {
    let hides = |c: &char| c.is_control() && !matches!(c, '\n' | '\t') || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
    text.chars().map(|c| if hides(&c) { c.escape_unicode().to_string() } else { c.to_string() }).collect()
}

fn plain(files: &Files) -> Files {
    files.iter().map(|(n, t)| (n.clone(), t.replace("\r\n", "\n"))).collect()
}

fn named(area: Option<&str>) -> String {
    area.map_or(String::new(), |a| format!(", nur Bereich {a}"))
}

impl Past {
    /// Whoever shipped here since the last release of this area, or of everything.
    fn shippers(&self, of: Option<&str>) -> BTreeSet<&str> {
        let mut out = BTreeSet::new();
        for l in &self.lines {
            let all = area(l).is_none();
            match text(l, "art") {
                "freigabe" if all || area(l) == of => out.clear(),
                "lieferung" if all || l["luecke"] == true || of.is_none() || l["beruehrt"].as_array().is_some_and(|b| b.iter().any(|a| a.as_str() == of)) => {
                    out.insert(text(l, "nutzer"));
                    out.extend(l["vorher"].as_array().into_iter().flatten().filter_map(|n| n.as_str()));
                }
                _ => {}
            }
        }
        out
    }

    /// Whether it is known for all parts who brought them: everything was shipped once, and nothing
    /// that nobody wrote down came between the shippings since.
    fn is_whole(&self) -> bool {
        self.lines.iter().filter(|l| text(l, "art") == "lieferung").fold(false, |known, l| area(l).is_none() || known && l["luecke"] != true)
    }

    fn last(&self, kind: &str) -> Option<&Value> {
        self.lines.iter().rev().find(|l| text(l, "art") == kind)
    }

    fn releases(&self, of: Option<&str>) -> impl Iterator<Item = &Value> {
        self.lines.iter().rev().filter(move |l| text(l, "art") == "freigabe" && (area(l).is_none() || area(l) == of))
    }
}

/// What a release says, if this key has signed it.
fn verified(file: &str, key: &str) -> Result<Value, String> {
    let broken = || "das ist keine Freigabe, oder die Datei ist beschädigt".to_string();
    let v: Value = serde_json::from_str(file).map_err(|_| broken())?;
    let said = v["freigabe"].as_str().ok_or_else(broken)?;
    let signature = v["unterschrift"].as_str().and_then(bytes).ok_or_else(broken)?;
    let key = bytes(key).ok_or("der Schlüssel in den Einstellungen ist beschädigt")?;
    UnparsedPublicKey::new(&ED25519, key).verify(format!("{SIGNED}{said}").as_bytes(), &signature)
        .map_err(|_| "die Freigabe stammt nicht von dem Server, dessen Freigaben hier gelten, oder jemand hat sie verändert")?;
    serde_json::from_str(said).map_err(|_| broken())
}

impl Transport {
    pub fn of(project: &Path) -> Transport {
        Transport { dir: project.join("zugang") }
    }

    fn there(&self, name: &str) -> Result<Option<String>, String> {
        match std::fs::read_to_string(self.dir.join(name)) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("zugang/{name}: {e}")),
        }
    }

    /// Settings that cannot be understood are an error, so that nobody gets past them by breaking them.
    fn settings(&self) -> Result<Settings, String> {
        let Some(t) = self.there(FILE)? else { return Ok(Settings::default()) };
        let read = || {
            let v: Value = serde_json::from_str(&t).ok()?;
            let e = &v["notfall"];
            Some(Settings {
                releasers: v["freigeber"].as_array()?.iter().map(|n| n.as_str().map(String::from)).collect::<Option<_>>()?,
                own: v["auch_eigene"].as_bool()?,
                only: if v["nur_freigegeben"].is_null() { v.get("nur_freigegeben")?; None } else { Some(v["nur_freigegeben"].as_str()?.into()) },
                emergency: if e.is_null() { None } else {
                    Some(Emergency { state: e["kennung"].as_str()?.into(), reason: e["grund"].as_str()?.into(), by: e["von"].as_str()?.into(), until: e["bis"].as_i64()? })
                },
            })
        };
        read().ok_or_else(|| format!("zugang/{FILE} ist beschädigt. Solange nimmt der Server keinen Stand an. Neu schreibt sie 'jssdb app transport'"))
    }

    /// The caller holds the lock.
    fn write(&self, s: &Settings) -> Result<(), String> {
        let emergency = s.emergency.as_ref().map(|e| json!({"kennung": e.state, "grund": e.reason, "von": e.by, "bis": e.until}));
        let all = json!({"freigeber": s.releasers, "auch_eigene": s.own, "nur_freigegeben": s.only, "notfall": emergency});
        write_private(&self.dir, FILE, &format!("{all:#}\n"))
    }

    fn change(&self, who: &str, said: &str, f: impl FnOnce(&mut Settings)) -> Result<(), String> {
        guarded(&self.dir, || {
            let mut s = self.settings()?;
            f(&mut s);
            note(&self.dir, who, "rechte", said)?;
            self.write(&s)
        })
    }

    fn past(&self) -> Result<Past, String> {
        // A crash or a copy can leave half a line, also half a letter.
        let all = match std::fs::read(self.dir.join(PAST)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("zugang/{PAST}: {e}")),
            read => read.unwrap_or_default(),
        };
        let lines = all.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect();
        Ok(Past { lines })
    }

    fn released(&self) -> Result<BTreeMap<String, Files>, String> {
        let Some(t) = self.there(RELEASED)? else { return Ok(BTreeMap::new()) };
        // Without it everything is shown as new, which is only longer.
        Ok(serde_json::from_str(&t).unwrap_or_default())
    }

    fn key(&self) -> Result<Option<Ed25519KeyPair>, String> {
        let Some(t) = self.there(KEY)? else { return Ok(None) };
        let key = bytes(&t).and_then(|s| Ed25519KeyPair::from_seed_unchecked(&s).ok());
        key.map(Some).ok_or_else(|| format!("zugang/{KEY} ist beschädigt. Einen neuen Schlüssel macht 'jssdb app transport PROJEKT --neu'"))
    }

    /// Whether what runs here can be released here.
    pub fn releases(&self) -> bool {
        self.settings().is_ok_and(|s| !s.releasers.is_empty())
    }

    pub fn may_release(&self, user: &str) -> bool {
        self.settings().is_ok_and(|s| s.releasers.iter().any(|r| *r == user.to_lowercase()))
    }

    /// Who may release what runs here, and whether also what they have shipped themselves.
    pub fn releasers(&self) -> Result<(Vec<String>, bool), String> {
        self.settings().map(|s| (s.releasers, s.own))
    }

    /// What was shipped here since there are settings, and what was released here, each the latest first.
    pub fn history(&self) -> Result<(Vec<Event>, Vec<Event>), String> {
        let past = self.past()?;
        let of = |kind: &str| past.lines.iter().rev().filter(|l| text(l, "art") == kind).map(|l| Event {
            time: time(l, "zeit"), user: text(l, "nutzer").into(), version: text(l, "stand").into(), area: area(l).map(String::from), released: l["freigegeben"].as_i64(),
        }).collect();
        Ok((of("lieferung"), of("freigabe")))
    }

    /// Whether there are releases without the key for them, as after a backup was restored.
    pub fn lacks_key(&self) -> bool {
        self.releases() && !matches!(self.key(), Ok(Some(_)))
    }

    /// Let these people release what runs here. Returns the public key.
    pub fn set_releasers(&self, who: &str, names: &str, own: bool) -> Result<String, String> {
        let names = names.split(',').map(|n| user_name(n).ok_or_else(|| format!("'{}' ist kein Name eines Nutzers", n.trim()))).collect::<Result<Vec<_>, _>>()?;
        let also = if own { ", auch was sie selbst ausgeliefert haben" } else { "" };
        self.change(who, &format!("Transportweg: Freigeben dürfen hier {}{also}", names.join(", ")), |s| (s.releasers, s.own) = (names.clone(), own))?;
        match self.key()? {
            Some(k) => Ok(hex(k.public_key().as_ref())),
            None => self.new_key(who),
        }
    }

    pub fn new_key(&self, who: &str) -> Result<String, String> {
        let seed = random::<32>()?;
        let key = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|e| e.to_string())?;
        let public = hex(key.public_key().as_ref());
        guarded(&self.dir, || {
            note(&self.dir, who, "rechte", &format!("Transportweg: neuer Schlüssel für Freigaben, öffentlicher Teil {public}"))?;
            write_private(&self.dir, KEY, &hex(&seed))
        })?;
        Ok(public)
    }

    /// From now on take only what the server with this public key has released.
    pub fn set_only(&self, who: &str, key: &str) -> Result<(), String> {
        let key = key.trim().to_lowercase();
        if bytes(&key).is_none_or(|k| k.len() != 32) {
            return Err("das ist kein Schlüssel. Er hat 64 Zeichen, und 'jssdb app transport' zeigt ihn auf dem Server, auf dem freigegeben wird".into());
        }
        if self.key()?.is_some_and(|k| hex(k.public_key().as_ref()) == key) {
            return Err("das ist der Schlüssel dieses Servers selbst. Hierher gehört der des Servers davor".into());
        }
        self.change(who, &format!("Transportweg: Der Server nimmt nur Stände mit Freigabe, Schlüssel {key}"), |s| s.only = Some(key.clone()))
    }

    /// Let one state through without a release, for a few hours. Says until when.
    pub fn allow(&self, who: &str, state: &str, reason: &str) -> Result<String, String> {
        let state = state.trim().to_lowercase();
        if self.settings()?.only.is_none() {
            return Err("dieser Server verlangt keine Freigabe, also braucht es auch keine Ausnahme".into());
        }
        if state.len() != SHORT || bytes(&state).is_none() {
            return Err(format!("die Kennung eines Stands hat {SHORT} Zeichen. Die Vorschau von 'ausliefern' zeigt sie"));
        }
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        if reason.is_empty() {
            return Err("es fehlt, warum: --grund \"...\"".into());
        }
        let until = now() + EMERGENCY;
        let shown = show_time(until);
        self.change(who, &format!("Transportweg: Notfall, Stand {state} darf bis {shown} ohne Freigabe kommen. Grund: {reason}"), |s| {
            s.emergency = Some(Emergency { state: state.clone(), reason: reason.clone(), by: who.into(), until });
        })?;
        Ok(shown)
    }

    /// Everybody who may ship does so directly again, and nobody releases anything here.
    pub fn clear(&self, who: &str) -> Result<(), String> {
        guarded(&self.dir, || {
            note(&self.dir, who, "rechte", "Transportweg: abgeschaltet, der Server nimmt jeden Stand an und gibt keinen frei")?;
            std::fs::remove_file(self.dir.join(FILE)).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(format!("zugang/{FILE}: {e}")) })
        })
    }

    /// What is set up here, and whether the model is the one that came last.
    pub fn show(&self, files: &Files) -> Result<String, String> {
        let s = self.settings()?;
        if s == Settings::default() {
            return Ok("Kein Transportweg eingerichtet: Wer ausliefern darf, liefert hierher direkt aus, und freigegeben wird hier nichts".into());
        }
        let mut out = String::new();
        if !s.releasers.is_empty() {
            let _ = writeln!(out, "Freigeben dürfen hier: {}{}", s.releasers.join(", "), if s.own { ", auch was sie selbst ausgeliefert haben" } else { ", aber nicht, was sie selbst ausgeliefert haben" });
            let _ = match self.key()? {
                Some(k) => writeln!(out, "Schlüssel für den nächsten Server: {}", hex(k.public_key().as_ref())),
                None => writeln!(out, "Achtung: Der Schlüssel zum Freigeben fehlt, etwa nach dem Wiederherstellen. Einen neuen macht --neu, und der nächste Server muss ihn erfahren"),
            };
        }
        if let Some(k) = &s.only {
            let _ = writeln!(out, "Hierher kommt nur, was der Server mit diesem Schlüssel freigegeben hat: {k}");
        }
        if let Some(e) = s.emergency.as_ref().filter(|e| e.until > now()) {
            let _ = writeln!(out, "Notfall: Stand {} darf bis {} ohne Freigabe kommen, erlaubt von {}. Grund: {}", e.state, show_time(e.until), e.by, e.reason);
        }
        let past = self.past()?;
        let _ = match past.last("lieferung") {
            None => writeln!(out, "Seit der Einrichtung wurde noch nichts ausgeliefert"),
            Some(l) => {
                let _ = writeln!(out, "Zuletzt ausgeliefert: Stand {}{}, von {} am {}", text(l, "stand"), named(area(l)), text(l, "nutzer"), show_time(time(l, "zeit")));
                if text(l, "summe") == sum(None, files) { Ok(()) } else { writeln!(out, "Achtung: Die Dateien des Modells sind nicht mehr die der letzten Auslieferung. Jemand hat sie auf dem Server geändert") }
            }
        };
        Ok(out.trim_end().into())
    }

    /// Whether this model, or this area of it, may be shipped here. `old` is what runs here.
    pub fn admit(&self, of: Option<&str>, (new, new_files): (&Project, &Files), old: (&Project, &Files), release: Option<&str>) -> Result<Entrance, String> {
        let s = self.settings()?;
        let Some(key) = &s.only else { return Ok(Entrance::Free) };
        let sum = sum_of(of, new, new_files);
        let Some(file) = release else {
            if let Some(e) = s.emergency.filter(|e| e.until > now() && e.state == sum[..SHORT]) {
                return Ok(Entrance::Admitted(Admitted { text: format!("Ohne Freigabe, als Notfall erlaubt von {}. Grund: {}", e.by, e.reason), given: None, emergency: true }));
            }
            return Ok(Entrance::Refused(format!(
                "Dieser Server nimmt nur Stände an, die auf dem Server davor freigegeben sind. Liefere ihn erst dorthin aus. Die Freigabe holt dort 'jssdb app freigabe', und hier \
                 kommt sie dazu mit --freigabe DATEI.\nIm Notfall kann den Stand durchlassen, wer diesen Server verwaltet, mit der Kennung {}", &sum[..SHORT])));
        };
        let r = verified(file, key)?;
        let fits = match of {
            None => r["modell"].as_str() == Some(&sum),
            Some(a) => r["bereiche"][a].as_str() == Some(&sum),
        };
        let commit = text(&r, "stand");
        if !fits {
            if let Some(only) = area(&r).filter(|a| of != Some(a)) {
                return Err(format!("freigegeben ist nur der Bereich '{only}'. Liefere mit --bereich {only} aus"));
            }
            return Err(format!("freigegeben ist Stand {commit}, und dieser hier ist ein anderer. Hol genau den freigegebenen: git checkout {commit}"));
        }
        let given = time(&r, "zeit");
        let mut out = format!("Freigegeben: Stand {commit}{}, von {} am {}. Dorthin ausgeliefert von {} am {}", named(of),
            text(&r, "nutzer"), show_time(given), text(&r, "geliefert_von"), show_time(time(&r, "geliefert_am")));
        let past = self.past()?;
        // What came after the last shipping of everything, and that one.
        let since = past.lines.iter().rposition(|l| text(l, "art") == "lieferung" && area(l).is_none()).unwrap_or(0);
        if past.lines[since..].iter().any(|l| (of.is_none() || area(l).is_none() || area(l) == of) && time(l, "freigegeben") > given) {
            out.push_str("\nAchtung: Hier lief schon ein Stand, der später freigegeben wurde. Das ist ein Weg zurück");
        }
        if of.is_some_and(|a| a != SHARED) && text(&r, "gemeinsam") != sum_of(Some(SHARED), old.0, old.1) {
            out.push_str("\nAchtung: Was allen Bereichen gemeinsam ist, war beim Freigeben anders, als es hier ist. So zusammen hat das niemand geprüft");
        }
        Ok(Entrance::Admitted(Admitted { text: out, given: Some(given), emergency: false }))
    }

    /// Write down why a model is let in, before it is.
    pub fn enter(&self, user: &str, version: &str, a: &Admitted) -> Result<(), String> {
        guarded(&self.dir, || note(&self.dir, user, "modell", &format!("Auslieferung von Stand {version}\n{}", a.text)))
    }

    /// Write down what runs here from now on, if anybody will want to know. `shipped` is who did that
    /// when, in case some of it was not written down here.
    pub fn entered(&self, (user, version, area): (&str, &str, Option<&str>), old: (&Project, &Files), new: (&Project, &Files), a: Option<&Admitted>, shipped: &[(i64, String)]) -> Result<(), String> {
        if self.settings()? == Settings::default() {
            return Ok(());
        }
        // Two areas can use the same query, so one can change with the other.
        let all: BTreeSet<&str> = old.0.areas.keys().chain(new.0.areas.keys()).map(String::as_str).chain([SHARED]).collect();
        let touched: Vec<&str> = all.into_iter().filter(|a| area == Some(a) || sum_of(Some(a), old.0, old.1) != sum_of(Some(a), new.0, new.1)).collect();
        guarded(&self.dir, || {
            let past = self.past()?;
            let last = past.last("lieferung");
            let gap = last.is_none_or(|l| text(l, "summe") != sum(None, old.1));
            let since = last.map_or(0, |l| time(l, "zeit"));
            let before: BTreeSet<&str> = shipped.iter().filter(|(t, _)| gap && *t >= since).map(|(_, n)| n.as_str()).collect();
            let line = json!({"art": "lieferung", "luecke": gap, "vorher": before, "zeit": now(), "nutzer": user, "stand": version, "bereich": area, "beruehrt": touched, "summe": sum(None, new.1), "freigegeben": a.and_then(|a| a.given)});
            append_private(&self.dir, PAST, &format!("{line}\n"))?;
            if a.is_some_and(|a| a.emergency) {
                let mut s = self.settings()?;
                s.emergency = None;
                self.write(&s)?;
            }
            Ok(())
        })
    }

    /// What can be released here, for the page and the command. With `agreed`, the sign of the state
    /// that somebody has looked at, release it. The caller makes sure that nobody ships meanwhile.
    pub fn release(&self, user: &str, of: Option<&str>, (p, files): (&Project, &Files), agreed: Option<&str>) -> Result<Value, String> {
        let s = self.settings()?;
        if s.releasers.is_empty() {
            return Err("auf diesem Server wird nichts freigegeben. Wer ihn verwaltet, richtet das ein mit 'jssdb app transport'".into());
        }
        if let Some(a) = of.filter(|a| *a != SHARED && !p.areas.contains_key(*a)) {
            return Err(format!("den Bereich '{a}' gibt es nicht"));
        }
        let past = self.past()?;
        let state = sum(None, files);
        let Some(last) = past.last("lieferung").filter(|l| text(l, "summe") == state) else {
            return Err("was auf diesem Server läuft, wurde seit der Einrichtung des Transportwegs nicht ausgeliefert, oder jemand hat es danach auf dem Server geändert. \
                        Liefere den Stand noch einmal hierher aus, auch wenn die Vorschau keine Änderung zeigt".into());
        };
        if !past.is_whole() {
            return Err("nicht alles auf diesem Server wurde seit der Einrichtung des Transportwegs ausgeliefert und festgehalten. Liefere einmal das ganze Modell aus, \
                        ohne --bereich, auch wenn die Vorschau keine Änderung zeigt".into());
        }
        let own = sum_of(of, p, files);
        let parts = plain(&of.map_or_else(|| files.clone(), |a| part(a, p, files)));
        let mut released: BTreeMap<String, Files> = self.released()?;
        let before = released.get(of.unwrap_or("")).cloned();
        let covers = |l: &&Value| {
            let Ok(said) = serde_json::from_str::<Value>(text(&l["datei"], "freigabe")) else { return false };
            of.map_or(&said["modell"], |a| &said["bereiche"][a]).as_str() == Some(&own)
        };
        let key = self.key()?;
        // Releases by an earlier key are worth nothing to the next server.
        let public = key.as_ref().map(|k| hex(k.public_key().as_ref()));
        let valid = |l: &&Value| public.as_ref().is_some_and(|k| verified(&l["datei"].to_string(), k).is_ok());
        let mut given = past.releases(of).filter(covers).find(valid).cloned();
        let shippers = past.shippers(of);
        let person = user.to_lowercase();
        let refused = if !s.releasers.contains(&person) {
            Some(format!("Freigeben dürfen hier nur: {}", s.releasers.join(", ")))
        } else if !s.own && shippers.iter().any(|n| n.to_lowercase() == person) {
            Some("Du hast seit der letzten Freigabe selbst hierher ausgeliefert. Freigeben muss das jemand anderes".into())
        } else if key.is_none() {
            Some("Auf dem Server fehlt der Schlüssel zum Freigeben. Wer ihn verwaltet, macht einen neuen mit 'jssdb app transport PROJEKT --neu'".into())
        } else {
            None
        };
        let agreement = &own[..SHORT];
        if let Some(agreed) = agreed {
            if let Some(why) = &refused {
                return Err(why.clone());
            }
            if agreed != agreement {
                return Err("seit der Anzeige hat jemand etwas anderes ausgeliefert. Sieh dir den neuen Stand erst an".into());
            }
            if given.is_none() {
                let areas: BTreeMap<&str, String> = match of {
                    Some(a) => [(a, own.clone())].into(),
                    None => p.areas.keys().map(String::as_str).chain([SHARED]).map(|a| (a, sum_of(Some(a), p, files))).collect(),
                };
                let said = json!({
                    "stand": text(last, "stand"), "bereich": of, "modell": of.is_none().then_some(&state), "bereiche": areas, "gemeinsam": sum_of(Some(SHARED), p, files),
                    "nutzer": user, "zeit": now(), "geliefert_von": shippers.iter().copied().collect::<Vec<_>>().join(", "), "geliefert_am": time(last, "zeit"),
                }).to_string();
                let key = key.as_ref().ok_or("der Schlüssel zum Freigeben fehlt")?;
                let file = json!({"freigabe": said, "unterschrift": hex(key.sign(format!("{SIGNED}{said}").as_bytes()).as_ref())});
                let line = json!({"art": "freigabe", "zeit": now(), "nutzer": user, "stand": text(last, "stand"), "bereich": of, "datei": file});
                guarded(&self.dir, || {
                    note(&self.dir, user, "modell", &format!("Stand {}{} freigegeben\nKennung: {}", text(last, "stand"), named(of), &own[..SHORT]))?;
                    append_private(&self.dir, PAST, &format!("{line}\n"))?;
                    released.insert(of.unwrap_or("").into(), parts.clone());
                    for a in areas.keys().filter(|_| of.is_none()) {
                        released.insert((*a).into(), plain(&part(a, p, files)));
                    }
                    write_private(&self.dir, RELEASED, &serde_json::to_string(&released).map_err(|e| e.to_string())?)
                })?;
                given = Some(line);
            }
        }
        let refused = refused.filter(|_| given.is_none());
        Ok(json!({
            "bereich": of,
            "bereiche": if p.areas.is_empty() { Vec::new() } else { p.areas.iter().map(|(n, a)| [n.as_str(), a.label.as_str()]).chain([[SHARED, "Gemeinsames"]]).collect() },
            "stand": text(last, "stand"), "von": text(last, "nutzer"), "am": show_time(time(last, "zeit")),
            "erste": before.is_none(),
            "unterschied": visible(&compared(&before.unwrap_or_default(), &parts)),
            "kennung": agreement,
            "gehtnicht": refused,
            "freigabe": given.map(|g| json!({"von": text(&g, "nutzer"), "am": show_time(time(&g, "zeit")), "name": file_name(&g), "datei": format!("{}\n", g["datei"])})),
        }))
    }
}

fn file_name(release: &Value) -> String {
    format!("freigabe-{}{}.json", area(release).map_or(String::new(), |a| format!("{a}-")), text(release, "stand"))
}
