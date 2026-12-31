//! Topics of MQTT as sources, against a small broker inside the test that can break off at the
//! worst moments. How it was tried with a real one is in `docs/streams.md`.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Sent {
    No,
    Yes,
    Confirmed,
}

#[derive(Default)]
struct State {
    /// Sessions that the broker keeps, by the name of the client.
    known: BTreeSet<String>,
    subscribed: usize,
    /// Topic, content, number, and whether it was sent or even confirmed before.
    queue: VecDeque<(String, String, u16, Sent)>,
    next: u16,
    /// Break off instead of answering the next packet of this kind.
    trap: Option<u8>,
    refuse: bool,
}

#[derive(Clone)]
struct Broker(Arc<Mutex<State>>, u16);

impl Broker {
    fn start() -> Broker {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let b = Broker(Arc::default(), listener.local_addr().unwrap().port());
        let own = b.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let own = own.clone();
                // It ends when the client leaves.
                std::thread::spawn(move || own.talk(s.unwrap()));
            }
        });
        b
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn send(&self, topic: &str, content: &str) {
        let mut s = self.state();
        s.next += 1;
        let n = s.next;
        s.queue.push_back((topic.into(), content.into(), n, Sent::No));
    }

    fn talk(&self, mut line: TcpStream) -> Option<()> {
        line.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let mut keeps = false;
        let mut busy = false;
        loop {
            if keeps && !busy && let Some((topic, content, n, sent)) = self.state().queue.front_mut() {
                busy = true;
                if *sent == Sent::Confirmed {
                    // Then the message itself must not come again.
                    line.write_all(&[&[0x62, 2][..], &n.to_be_bytes()].concat()).ok()?;
                    continue;
                }
                let body = [&(topic.len() as u16).to_be_bytes()[..], topic.as_bytes(), &n.to_be_bytes(), content.as_bytes()].concat();
                assert!(body.len() < 128);
                line.write_all(&[&[0x34 | u8::from(*sent == Sent::Yes) << 3, body.len() as u8][..], &body].concat()).ok()?;
                *sent = Sent::Yes;
            }
            let mut head = [0; 2];
            match line.read(&mut head[..1]) {
                Ok(1) => {}
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                _ => return None,
            }
            line.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            line.read_exact(&mut head[1..]).ok()?;
            let mut body = vec![0; usize::from(head[1])];
            line.read_exact(&mut body).ok()?;
            line.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let mut s = self.state();
            if s.trap == Some(head[0] >> 4) {
                s.trap = None;
                return None;
            }
            let answer = match head[0] >> 4 {
                1 => {
                    assert_eq!(&body[..7], b"\0\x04MQTT\x04");
                    let n = 12 + usize::from(body[11]);
                    let name = String::from_utf8(body[12..n].to_vec()).unwrap();
                    keeps = body[7] & 2 == 0;
                    vec![0x20, 2, u8::from(keeps && !s.known.insert(name)), 0]
                }
                8 => {
                    s.subscribed += 1;
                    vec![0x90, 3, body[0], body[1], if s.refuse { 0x80 } else { 2 }]
                }
                5 => {
                    s.queue[0].3 = Sent::Confirmed;
                    vec![0x62, 2, body[0], body[1]]
                }
                7 => {
                    s.queue.pop_front();
                    busy = false;
                    continue;
                }
                12 => vec![0xd0, 0],
                _ => return None,
            };
            line.write_all(&answer).ok()?;
        }
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new(name: &str, b: &Broker) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-mqtt-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let f = Folder(dir);
        f.write("zugang/quellen.yaml", &format!("{{\"halle\": {{adresse: \"mqtt://127.0.0.1:{}\"}}}}", b.1));
        f.write("tabellen/roh.yaml", "tabelle: roh\nart: rohdaten\nquelle: halle\nthema: \"halle/+/wert\"\n\
                 felder:\n  ort: {typ: text, aus_nachricht: thema/2}\n  wert: {typ: ganzzahl, aus_nachricht: inhalt}\n");
        f
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn load(&self) -> Result<String, String> {
        let mut out = Vec::new();
        jssdb_platform::run(&["ausfuehren".into(), self.0.display().to_string()], &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[track_caller]
    fn loads(&self, what: &str) {
        let out = self.load().unwrap();
        assert!(out.contains(what), "{what} is not in:\n{out}");
    }

    fn rows(&self) -> usize {
        let db = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        db.database().table("roh").unwrap().rows()
    }
}

#[test]
fn messages_come_once_wherever_the_line_breaks() {
    let b = Broker::start();
    let f = Folder::new("breaks", &b);
    f.loads("keine neuen Nachrichten");
    let mut sent = 0;
    // On signing in, when a message arrived and when the broker lets go of its number.
    for trap in [1, 5, 7] {
        for _ in 0..3 {
            sent += 1;
            b.send("halle/1/wert", &sent.to_string());
        }
        b.state().trap = Some(trap);
        // What came before the line broke counts, and a run that got nothing fails.
        let _ = f.load();
        f.load().unwrap();
        assert_eq!(f.rows(), sent, "broken at {trap}");
    }
    assert!(b.state().queue.is_empty());
    // Each time the broker sends kept values again, so only once more: after the line broke while
    // signing in, nobody knows whether the broker has a session without the topic.
    assert_eq!(b.state().subscribed, 2);
}

#[test]
fn a_broker_that_forgot_us_and_one_that_refuses_are_named() {
    let b = Broker::start();
    let f = Folder::new("forgot", &b);
    b.send("halle/1/wert", "1");
    f.loads("1 Nachrichten");
    b.state().known.clear();
    b.send("halle/1/wert", "2");
    f.loads("kannte die Anmeldung für 'halle/+/wert' nicht mehr");
    assert_eq!((f.rows(), b.state().subscribed), (2, 2));
    b.send("halle/1/wert", "kaputt");
    f.loads("1 von 1 Zeilen aussortiert");
    b.state().refuse = true;
    b.state().known.clear();
    // The first run still has the note to tell.
    let _ = f.load();
    let e = f.load().unwrap_err();
    assert!(e.contains("lässt uns das Thema 'halle/+/wert' nicht lesen"), "{e}");
}

#[test]
fn two_tables_read_the_same_topic_and_a_crash_before_storing_loses_nothing() {
    let b = Broker::start();
    let f = Folder::new("crash", &b);
    b.send("halle/1/wert", "1");
    // The run takes the message from the broker and then cannot store it.
    f.write("datenbank", "in the way");
    assert!(f.load().is_err());
    let begin = Instant::now();
    while !b.state().queue.is_empty() && begin.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::remove_file(f.0.join("datenbank")).unwrap();
    f.loads("1 Nachrichten");
    assert_eq!(f.rows(), 1);
    let text = fs::read_to_string(f.0.join("tabellen/roh.yaml")).unwrap();
    f.write("tabellen/zwei.yaml", &text.replace("tabelle: roh", "tabelle: zwei"));
    f.load().unwrap();
    let s = b.state();
    assert_eq!((s.known.len(), s.subscribed), (2, 2));
}

/// Runs a command, and gives what it says or why it failed.
fn app(args: &[&str]) -> Result<String, String> {
    let mut out = Vec::new();
    jssdb_platform::run(&args.iter().map(ToString::to_string).collect::<Vec<_>>(), &mut out)?;
    Ok(String::from_utf8(out).unwrap())
}

#[test]
fn messages_that_a_proposal_listened_to_are_loaded() {
    let b = Broker::start();
    let f = Folder::new("proposal", &b);
    fs::remove_file(f.0.join("tabellen/roh.yaml")).unwrap();
    let project = f.0.display().to_string();
    let propose = || app(&["vorschlag", &project, "waerme", "--quelle", "halle"]);
    // One that is no use leaves nothing here, and the broker forgets it.
    assert!(propose().unwrap_err().contains("in 'waerme' ist nichts"));
    assert!(fs::read_dir(f.0.join("zugang/empfang")).unwrap().next().is_none());
    for n in 1..=3 {
        b.send("waerme", &format!("{{\"haus\":\"H{n}\",\"kwh\":{n}}}"));
    }
    // A wrong name costs no messages and leads nowhere else.
    for name in ["Große Wärme", "a/b", "../../../x"] {
        let e = app(&["vorschlag", &project, "waerme", "--quelle", "halle", "--name", name]).unwrap_err();
        assert!(e.contains("geht nicht als Name"), "{e}");
    }
    assert!(fs::read_dir(f.0.join("zugang/empfang")).unwrap().next().is_none());
    let out = propose().unwrap();
    assert!(out.contains("Die 3 Nachrichten, die schon kamen, sind aufgehoben"), "{out}");
    b.send("waerme", "{\"haus\":\"H4\",\"kwh\":4}");
    f.loads("waerme_roh: 4 Zeilen");
    f.loads("keine neuen Nachrichten");
}

#[test]
fn a_proposal_that_fails_keeps_what_came() {
    let b = Broker::start();
    let f = Folder::new("failed", &b);
    fs::remove_file(f.0.join("tabellen/roh.yaml")).unwrap();
    let project = f.0.display().to_string();
    let propose = || app(&["vorschlag", &project, "waerme", "--quelle", "halle"]);
    propose().unwrap_err();
    b.send("waerme", "{\"haus\":\"H0\",\"kwh\":0}");
    // The model cannot be written.
    let _ = fs::remove_dir_all(f.0.join("umrechnungen"));
    f.write("umrechnungen", "");
    let e = propose().unwrap_err();
    assert!(e.contains("ist eine Woche lang aufgehoben") && e.contains("wieder 'waerme' heißt"), "{e}");
    fs::remove_file(f.0.join("umrechnungen")).unwrap();
    b.send("waerme", "{\"haus\":\"H1\",\"kwh\":1}");
    let out = propose().unwrap();
    assert!(out.contains("Die 2 Nachrichten, die schon kamen, sind aufgehoben"), "{out}");
}
