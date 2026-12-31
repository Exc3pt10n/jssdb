//! Topics of MQTT 3.1.1, which nearly all brokers and devices speak. A broker sends a message once
//! and forgets it as soon as it is confirmed. So somebody has to listen all the time, and what
//! came is on the disk before it is confirmed; see `mailbox`.

use crate::connect::{Access, Trust};
use crate::mailbox::{Entry, Mailbox, Writer};
use crate::stream::{Message, Parts, Positions, Read as News, Stream};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const PREFIX: &str = "mqtt://";
pub const EXAMPLE: &str = "mqtt://NUTZER@SERVER:8883";

const PATIENCE: Duration = Duration::from_secs(15);

/// So often each side says that it is still there.
const ALIVE: Duration = Duration::from_secs(20);

/// So long reading waits for something before it looks at other things.
const GLANCE: Duration = Duration::from_millis(100);

/// What a broker answers when somebody may not read a topic.
const REFUSED: u8 = 0x80;

/// The end of what a broker had kept: nothing more for so long.
const QUIET: Duration = Duration::from_millis(700);

pub fn check_address(address: &str) -> Result<(), String> {
    let p = Parts::read(address, PREFIX, EXAMPLE)?;
    if p.servers.len() != 1 {
        return Err(format!("die Adresse muss so aussehen: {EXAMPLE}. Es geht genau ein Server"));
    }
    match p.options.first() {
        Some((key, _)) => Err(format!("'{key}' geht in der Adresse eines MQTT-Brokers nicht")),
        None => Ok(()),
    }
}

/// What is wrong with a filter.
pub fn check_topic(topic: &str) -> Result<(), String> {
    let levels: Vec<_> = topic.split('/').collect();
    let wrong = |(i, l): (usize, &&str)| l.contains('#') && (*l != "#" || i + 1 < levels.len()) || l.contains('+') && *l != "+";
    if topic.len() > 65535 || topic.contains('\0') || levels.iter().enumerate().any(wrong) {
        return Err(format!("'{topic}' ist kein Thema: + steht für genau eine Ebene, # für alle weiteren und nur am Ende"));
    }
    Ok(())
}

trait Line: Read + Write + Send {}
impl<T: Read + Write + Send> Line for T {}

fn broken(e: &std::io::Error) -> String {
    match e.kind() {
        // What went wrong while encrypting, mostly a certificate.
        ErrorKind::InvalidData => format!("die verschlüsselte Verbindung zum Broker geht nicht: {e}. Ein eigenes Zertifikat nennt '--ca DATEI'"),
        _ => format!("die Verbindung zum Broker ist abgerissen: {e}"),
    }
}

/// What a broker says.
#[derive(Debug, PartialEq)]
enum Said {
    /// Whether it still knew us.
    Welcome(bool),
    /// With the number, if it wants to hear that the message has arrived, and whether exactly once.
    Message { topic: String, content: Vec<u8>, number: Option<(u16, bool)> },
    /// It will not send the message with this number again.
    Closed(u16),
    Subscribed(u8),
    Alive,
}

struct Session {
    line: Box<dyn Line>,
    bytes: Vec<u8>,
    heard: Instant,
    said: Instant,
}

fn string(s: &[u8]) -> Vec<u8> {
    [&(s.len() as u16).to_be_bytes()[..], s].concat()
}

fn packet(head: u8, body: &[u8]) -> Vec<u8> {
    let (mut out, mut n) = (vec![head], body.len());
    loop {
        out.push((n % 128) as u8 | if n > 127 { 128 } else { 0 });
        n /= 128;
        if n == 0 {
            break;
        }
    }
    out.extend(body);
    out
}

/// The first packet: its head, where its body begins and where it ends.
fn frame(bytes: &[u8]) -> Result<Option<(u8, usize, usize)>, String> {
    let mut length = 0;
    for i in 0..4 {
        let Some(b) = bytes.get(1 + i) else { return Ok(None) };
        length |= usize::from(b & 127) << (7 * i);
        if b & 128 == 0 {
            let end = 2 + i + length;
            return Ok((bytes.len() >= end).then_some((bytes[0], 2 + i, end)));
        }
    }
    Err("das ist kein MQTT".into())
}

fn understand(head: u8, body: &[u8]) -> Result<Said, String> {
    let odd = || "der Broker schickt etwas, das kein MQTT 3.1.1 ist".to_string();
    let number = |at: usize| Some(u16::from_be_bytes(body.get(at..at + 2)?.try_into().ok()?));
    Ok(match head >> 4 {
        2 => match body.get(1).ok_or_else(odd)? {
            0 => Said::Welcome(body[0] & 1 == 1),
            4 | 5 => return Err("Nutzer oder Passwort stimmen nicht, oder der Nutzer darf sich nicht anmelden".into()),
            1 => return Err("der Broker spricht kein MQTT 3.1.1".into()),
            2 => return Err("der Broker nimmt unsere Kennung nicht an".into()),
            _ => return Err("der Broker ist gerade nicht bereit".into()),
        },
        3 => {
            let end = 2 + usize::from(number(0).ok_or_else(odd)?);
            let topic = String::from_utf8_lossy(body.get(2..end).ok_or_else(odd)?).into_owned();
            let quality = head >> 1 & 3;
            let (from, n) = if quality == 0 { (end, None) } else { (end + 2, Some((number(end).ok_or_else(odd)?, quality == 2))) };
            Said::Message { topic, content: body[from..].to_vec(), number: n }
        }
        6 => Said::Closed(number(0).ok_or_else(odd)?),
        9 => Said::Subscribed(*body.get(2).ok_or_else(odd)?),
        13 => Said::Alive,
        _ => return Err(odd()),
    })
}

impl Session {
    fn dial(a: &Access) -> Result<Session, String> {
        let p = Parts::read(&a.address, PREFIX, EXAMPLE)?;
        let server = p.servers[0];
        let failed = |e: String| format!("der Broker {server} ist nicht erreichbar: {e}");
        let mut last = "den Namen gibt es nicht".to_string();
        let mut tcp = None;
        for address in server.to_socket_addrs().map_err(|e| failed(e.to_string()))? {
            match TcpStream::connect_timeout(&address, PATIENCE) {
                Ok(t) => {
                    tcp = Some(t);
                    break;
                }
                Err(e) => last = e.to_string(),
            }
        }
        let tcp = tcp.ok_or_else(|| failed(last))?;
        let set = tcp.set_nodelay(true).and_then(|()| tcp.set_write_timeout(Some(PATIENCE)));
        set.and_then(|()| tcp.set_read_timeout(Some(GLANCE))).map_err(|e| failed(e.to_string()))?;
        let line: Box<dyn Line> = if p.encrypted(&a.trust) {
            let authority = if let Trust::Authority(pem) = &a.trust { Some(pem.as_bytes()) } else { None };
            let host = server.rsplit_once(':').map_or(server, |s| s.0).trim_start_matches('[').trim_end_matches(']');
            let name = ServerName::try_from(host.to_string()).map_err(|e| failed(e.to_string()))?;
            let client = ClientConnection::new(Arc::new(crate::tls::client(authority)?), name).map_err(|e| failed(e.to_string()))?;
            Box::new(StreamOwned::new(client, tcp))
        } else {
            Box::new(tcp)
        };
        let now = Instant::now();
        Ok(Session { line, bytes: Vec::new(), heard: now, said: now })
    }

    /// The broker keeps a session with a name, with all that comes meanwhile, and says whether it still had it.
    fn greet(&mut self, a: &Access, name: Option<&str>, keep: bool) -> Result<bool, String> {
        let p = Parts::read(&a.address, PREFIX, EXAMPLE)?;
        let user = p.user.unwrap_or("");
        // A password needs a user in this protocol.
        let password = a.password.as_deref().filter(|p| !p.is_empty() && !user.is_empty());
        let flags = u8::from(!keep) << 1 | u8::from(!user.is_empty()) << 7 | u8::from(password.is_some()) << 6;
        let mut body = [&string(b"MQTT")[..], &[4, flags], &(ALIVE.as_secs() as u16 * 2).to_be_bytes()].concat();
        let passing = format!("jssdb-{:x}", rand());
        body.extend(string(name.unwrap_or(&passing).as_bytes()));
        for part in [Some(user).filter(|u| !u.is_empty()), password].into_iter().flatten() {
            body.extend(string(part.as_bytes()));
        }
        self.say(&packet(0x10, &body))?;
        match self.wait()? {
            Said::Welcome(known) => Ok(known),
            _ => Err("der Broker begrüßt uns nicht".into()),
        }
    }

    fn say(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.said = Instant::now();
        self.line.write_all(bytes).and_then(|()| self.line.flush()).map_err(|e| broken(&e))
    }

    /// Everything that has come by now, after waiting a moment for it.
    fn hear(&mut self) -> Result<Vec<Said>, String> {
        let mut piece = [0; 1 << 16];
        match self.line.read(&mut piece) {
            Ok(0) => return Err("der Broker hat die Verbindung beendet".into()),
            Ok(n) => {
                self.bytes.extend(&piece[..n]);
                self.heard = Instant::now();
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(broken(&e)),
        }
        let (mut out, mut at) = (Vec::new(), 0);
        while let Some((head, body, end)) = frame(&self.bytes[at..])? {
            out.push(understand(head, &self.bytes[at + body..at + end])?);
            at += end;
        }
        self.bytes.drain(..at);
        if self.said.elapsed() > ALIVE {
            self.say(&packet(0xc0, &[]))?;
        }
        if self.heard.elapsed() > ALIVE * 3 {
            return Err("der Broker antwortet nicht mehr".into());
        }
        Ok(out)
    }

    /// The next thing it says, for which nothing else may come before.
    fn wait(&mut self) -> Result<Said, String> {
        let begin = Instant::now();
        while begin.elapsed() < PATIENCE {
            // Messages can follow at once.
            let mut piece = [0; 1];
            match self.line.read(&mut piece) {
                Ok(0) => return Err("der Broker hat die Verbindung beendet".into()),
                Ok(_) => self.bytes.push(piece[0]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(broken(&e)),
            }
            if let Some((head, body, end)) = frame(&self.bytes)? {
                let said = understand(head, &self.bytes[body..end]);
                self.bytes.drain(..end);
                return said;
            }
        }
        Err("der Broker antwortet nicht".into())
    }

    /// Without a trace at the broker.
    fn passing(a: &Access) -> Result<Session, String> {
        let mut s = Session::dial(a)?;
        s.greet(a, None, false)?;
        Ok(s)
    }

    fn subscribe(&mut self, topic: &str) -> Result<(), String> {
        self.say(&packet(0x82, &[&[0, 1][..], &string(topic.as_bytes()), &[2]].concat()))
    }

    fn end(mut self) {
        let _ = self.say(&packet(0xe0, &[]));
    }
}

fn rand() -> u64 {
    let mut b = [0; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

fn refused(topic: &str) -> String {
    format!("der Broker lässt uns das Thema '{topic}' nicht lesen")
}

/// Take what came: to the disk first, and only then tell the broker.
fn take(said: Vec<Said>, topic: &str, session: &mut Session, to: &mut Writer) -> Result<usize, String> {
    let (mut entries, mut answers) = (Vec::new(), Vec::new());
    let mut open: BTreeSet<u16> = to.open.clone();
    let mut count = 0;
    let time = crate::runs::now();
    for s in said {
        match s {
            Said::Message { topic, content, number } => {
                let once = number.filter(|n| n.1).map(|n| n.0);
                // It repeats what is here already, because it did not hear our answer.
                if once.is_none_or(|n| open.insert(n)) {
                    entries.push(Entry::Message { time, topic, content, open: once });
                    count += 1;
                }
                if let Some((n, once)) = number {
                    answers.extend(packet(if once { 0x50 } else { 0x40 }, &n.to_be_bytes()));
                }
            }
            Said::Closed(n) => {
                if open.remove(&n) {
                    entries.push(Entry::Closed(n));
                }
                answers.extend(packet(0x70, &n.to_be_bytes()));
            }
            Said::Subscribed(REFUSED) => return Err(refused(topic)),
            Said::Subscribed(0) => entries.push(Entry::Note(format!("der Broker sichert die Zustellung von '{topic}' nicht zu (QoS 0). Bei jeder Unterbrechung gehen Nachrichten verloren"))),
            _ => {}
        }
    }
    to.add(&entries)?;
    if !answers.is_empty() {
        session.say(&answers)?;
    }
    Ok(count)
}

fn name_at_broker(mailbox: &Mailbox) -> Result<String, String> {
    Ok(format!("jssdb-{}", mailbox.identity()?))
}

/// Come back to the session that the broker keeps for this mailbox.
fn come_back(a: &Access, topic: &str, mailbox: &Mailbox, to: &mut Writer) -> Result<Session, String> {
    let mut session = Session::dial(a)?;
    let before = mailbox.subscribed();
    // If this ends right after the greeting, the broker has a session that knows no topic.
    if before.is_some() {
        mailbox.set_subscribed(false)?;
    }
    let known = session.greet(a, Some(&name_at_broker(mailbox)?), true)?;
    if !known {
        let mut entries = vec![Entry::Forgotten];
        if before.is_some() {
            entries.push(Entry::Note(format!("der Broker kannte die Anmeldung für '{topic}' nicht mehr. Nachrichten, die seit der letzten Verbindung \
                                              kamen, können fehlen, und gespeicherte Werte (retained) können doppelt sein")));
        }
        to.add(&entries)?;
    }
    // A broker that knows the topic already would send kept values again.
    if known && before == Some(true) {
        mailbox.set_subscribed(true)?;
    } else {
        session.subscribe(topic)?;
    }
    Ok(session)
}

pub const FOLDER: &str = "empfang";

/// A table and what it listens to. Each has a mailbox of its own, as tables do not read at the same pace.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub table: String,
    pub source: String,
    pub topic: String,
}

/// Where the messages of a table wait. The name of a topic can contain anything.
fn folder(project: &Path, k: &Key) -> PathBuf {
    let name = crate::build::checksum(format!("{}/{}", k.source, k.topic).as_bytes());
    project.join("zugang").join(FOLDER).join(format!("{}-{}", k.table, &name[..16]))
}

fn mailbox(project: &Path, k: &Key) -> Result<Mailbox, String> {
    // Makes the folder, which belongs into no Git and which others cannot read.
    crate::users::guarded(&project.join("zugang"), || Ok(()))?;
    Ok(Mailbox::at(folder(project, k)))
}

pub struct Mqtt {
    access: Access,
    project: PathBuf,
    source: String,
}

impl Mqtt {
    pub fn new(a: &Access, project: &Path, source: &str) -> Mqtt {
        Mqtt { access: a.clone(), project: project.into(), source: source.into() }
    }

    fn place(&self, table: &str, topic: &str) -> Key {
        Key { table: table.into(), source: self.source.clone(), topic: topic.into() }
    }

    /// Listen without leaving a trace at the broker.
    fn overhear(&self, topic: &str, time: Duration, most: usize) -> Result<Vec<Message>, String> {
        let mut session = Session::passing(&self.access)?;
        session.subscribe(topic)?;
        let (begin, mut out) = (Instant::now(), Vec::new());
        while begin.elapsed() < time && out.len() < most {
            let mut answers = Vec::new();
            for s in session.hear()? {
                match s {
                    Said::Message { topic, content, number } => {
                        if let Some((n, once)) = number {
                            answers.extend(packet(if once { 0x50 } else { 0x40 }, &n.to_be_bytes()));
                        }
                        out.push(Message { place: topic.clone(), topic, time: Some(crate::runs::now()), key: None, content: Some(content) });
                    }
                    Said::Closed(n) => answers.extend(packet(0x70, &n.to_be_bytes())),
                    Said::Subscribed(REFUSED) => return Err(refused(topic)),
                    _ => {}
                }
            }
            if !answers.is_empty() {
                session.say(&answers)?;
            }
        }
        session.end();
        Ok(out)
    }
}

impl Stream for Mqtt {
    fn topics(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        let names: BTreeSet<_> = self.overhear("#", Duration::from_secs(5), 100_000)?.into_iter().map(|m| m.topic).collect();
        Ok(names.into_iter().map(|t| (t, None)).collect())
    }

    fn check(&mut self) -> Result<String, String> {
        Session::passing(&self.access)?.end();
        Ok("der Broker nimmt die Anmeldung an".into())
    }

    /// The broker forgets what it has handed over, so it goes where the first run looks for it.
    fn sample(&mut self, table: &str, topic: &str, most: usize) -> Result<Vec<Message>, String> {
        check_topic(topic)?;
        let mailbox = mailbox(&self.project, &self.place(table, topic))?;
        let mut to = mailbox.write()?.ok_or("jemand anders liest dieses Thema gerade für dieselbe Tabelle")?;
        fetch(&self.access, topic, &mailbox, &mut to, most, SAMPLE)?;
        let mut out = Vec::new();
        for e in mailbox.read(0, most)?.0 {
            if let Entry::Message { time, topic, content, .. } = e {
                out.push(Message { place: topic.clone(), topic, time: Some(time), key: None, content: Some(content) });
            }
        }
        Ok(out)
    }

    fn forget(&mut self, table: &str, topic: &str) -> bool {
        let key = self.place(table, topic);
        let dir = folder(&self.project, &key);
        if !dir.is_dir() || !matches!(Mailbox::at(dir.clone()).write(), Ok(Some(_))) {
            return false;
        }
        // What cannot be read is not thrown away either.
        let nothing = |entries: &[Entry]| !entries.iter().any(|e| matches!(e, Entry::Message { .. }));
        if !Mailbox::at(dir.clone()).read(0, usize::MAX).is_ok_and(|(entries, _)| nothing(&entries)) {
            return true;
        }
        // Otherwise the broker would go on collecting for nobody. If it does not answer, it has to give up by itself.
        if let Ok(name) = name_at_broker(&Mailbox::at(dir.clone())) {
            let _ = Session::dial(&self.access).and_then(|mut s| s.greet(&self.access, Some(&name), false).map(|_| s.end()));
        }
        let _ = std::fs::remove_dir_all(dir);
        false
    }

    fn read(&mut self, table: &str, topic: &str, from: &Positions, most: usize) -> Result<News, String> {
        const IDENTITY: &str = "kennung";
        const NEXT: &str = "naechste";
        check_topic(topic)?;
        let mailbox = mailbox(&self.project, &self.place(table, topic))?;
        let mut trouble = None;
        match mailbox.write()? {
            // Somebody listens all the time.
            None => trouble = mailbox.trouble(),
            Some(mut to) => {
                if let Err(e) = fetch(&self.access, topic, &mailbox, &mut to, most, Duration::ZERO) {
                    trouble = Some(e);
                }
            }
        }
        let identity = mailbox.identity()?;
        let same = from.get(IDENTITY) == Some(&identity);
        let next = from.get(NEXT).filter(|_| same).and_then(|n| n.parse().ok()).unwrap_or(1);
        let (entries, next) = mailbox.read(next, most)?;
        let mut out = News { more: entries.len() >= most, ..News::default() };
        for e in entries {
            match e {
                Entry::Message { time, topic, content, .. } => {
                    out.messages.push(Message { place: format!("Thema {topic}"), topic, time: Some(time), key: None, content: Some(content) });
                }
                Entry::Note(text) => out.warnings.push(text),
                _ => {}
            }
        }
        match trouble {
            // What came before counts anyway.
            Some(e) if out.messages.is_empty() && out.warnings.is_empty() => return Err(e),
            Some(e) => out.warnings.push(e),
            None => {}
        }
        out.positions = [(IDENTITY.into(), identity), (NEXT.into(), next.to_string())].into();
        Ok(out)
    }
}

fn is_subscribed(said: &[Said]) -> bool {
    said.iter().any(|s| matches!(s, Said::Subscribed(q) if *q != REFUSED))
}

/// How long to wait for messages that tell what a topic has.
const SAMPLE: Duration = Duration::from_secs(10);

/// Get what the broker has kept since the last time, if nobody listens all the time, and what comes within `stay`.
fn fetch(a: &Access, topic: &str, mailbox: &Mailbox, to: &mut Writer, most: usize, stay: Duration) -> Result<(), String> {
    let mut session = come_back(a, topic, mailbox, to)?;
    let (begin, mut last, mut count) = (Instant::now(), Instant::now(), 0);
    let mut sure = mailbox.subscribed() == Some(true);
    // Where messages never stop, this must.
    while count < most && (last.elapsed() < QUIET || !sure || begin.elapsed() < stay) && begin.elapsed() < PATIENCE * 4 {
        let said = session.hear()?;
        if !said.is_empty() {
            last = Instant::now();
        }
        let subscribed = is_subscribed(&said);
        count += take(said, topic, &mut session, to)?;
        if subscribed {
            mailbox.set_subscribed(true)?;
            sure = true;
        }
        if !sure && begin.elapsed() > PATIENCE {
            return Err("der Broker antwortet nicht".into());
        }
    }
    session.end();
    Ok(())
}

fn listen(a: &Access, topic: &str, mailbox: &Mailbox, to: &mut Writer, stop: &AtomicBool) -> Result<(), String> {
    let mut session = come_back(a, topic, mailbox, to)?;
    let mut fine = false;
    while !stop.load(Ordering::Relaxed) {
        let said = session.hear()?;
        let subscribed = is_subscribed(&said);
        take(said, topic, &mut session, to)?;
        if subscribed {
            mailbox.set_subscribed(true)?;
        }
        if !fine && (subscribed || mailbox.subscribed() == Some(true)) {
            to.say("");
            fine = true;
        }
    }
    session.end();
    Ok(())
}

/// Listen until told to stop, whatever happens to the broker.
fn keep_listening(a: &Access, topic: &str, mailbox: &Mailbox, stop: &AtomicBool) {
    let stopped = || stop.load(Ordering::Relaxed);
    let wait = |seconds: u32| (0..seconds * 10).take_while(|_| !stopped()).for_each(|_| std::thread::sleep(GLANCE));
    // A command that loads may be at it.
    let mut to = loop {
        match mailbox.write() {
            Ok(Some(to)) => break to,
            _ if stopped() => return,
            _ => wait(1),
        }
    };
    to.say("");
    let mut pause = 1;
    while !stopped() {
        let begin = Instant::now();
        if let Err(e) = listen(a, topic, mailbox, &mut to, stop) {
            to.say(&e);
            pause = if begin.elapsed() > PATIENCE * 2 { 1 } else { (pause * 2).min(30) };
            wait(pause);
        }
    }
}

/// Listens to all topics of a model while the platform runs.
#[derive(Default)]
pub struct Listeners {
    all: BTreeMap<Key, (Access, Arc<AtomicBool>)>,
    cleaned: Option<Instant>,
}

/// How often mailboxes that nobody needs are looked for, and how old they must be. A model that is
/// being tried out can have tables that the one in force does not have yet.
const CLEAN_EVERY: Duration = Duration::from_secs(60 * 60);
const LEFT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

impl Listeners {
    /// Begin and end listening as the model and the sources say now.
    pub fn follow(&mut self, project: &Path, wanted: &BTreeSet<Key>) {
        let Ok(sources) = crate::connect::Sources::of(project).read() else { return };
        let access = |k: &Key| sources.get(&k.source).filter(|a| a.address.starts_with(PREFIX));
        self.all.retain(|k, (a, stop)| {
            let stays = wanted.contains(k) && access(k) == Some(a);
            stop.store(!stays, Ordering::Relaxed);
            stays
        });
        for k in wanted {
            let Some(a) = access(k).filter(|_| !self.all.contains_key(k)) else { continue };
            let Ok(mailbox) = mailbox(project, k) else { continue };
            let stop = Arc::new(AtomicBool::new(false));
            let (own, topic, stopped) = (a.clone(), k.topic.clone(), stop.clone());
            let begun = std::thread::Builder::new().name("mqtt".into()).spawn(move || keep_listening(&own, &topic, &mailbox, &stopped));
            if begun.is_ok() {
                self.all.insert(k.clone(), (a.clone(), stop));
            }
        }
        if self.cleaned.is_none_or(|c| c.elapsed() > CLEAN_EVERY) {
            self.cleaned = Some(Instant::now());
            clean(project, wanted, LEFT);
        }
    }
}

/// Delete mailboxes of tables that the model no longer has. Their brokers forget the sessions that
/// nobody asks for when they are set up to; nothing here knows their addresses any longer.
fn clean(project: &Path, wanted: &BTreeSet<Key>, left: Duration) {
    let needed: BTreeSet<PathBuf> = wanted.iter().map(|k| folder(project, k)).collect();
    for entry in std::fs::read_dir(project.join("zugang").join(FOLDER)).into_iter().flatten().flatten() {
        let dir = entry.path();
        let files = || std::fs::read_dir(&dir).into_iter().flatten().flatten();
        let new = files().any(|f| f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e < left)));
        if !needed.contains(&dir) && !new {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_have_wildcards_in_their_places() {
        for t in ["a/#/b", "a#", "a/b+", "a\0"] {
            assert!(check_topic(t).is_err(), "{t}");
        }
        assert!(["#", "+", "a/+/b/#", "/a"].iter().all(|t| check_topic(t).is_ok()));
    }

    #[test]
    fn packets_are_taken_apart_wherever_they_are_cut() {
        let long = "x".repeat(200);
        let body = [&string(b"a/b")[..], &[0, 9], long.as_bytes()].concat();
        let bytes = packet(0x34, &body);
        for n in 0..bytes.len() {
            assert_eq!(frame(&bytes[..n]), Ok(None), "{n}");
        }
        let (head, from, end) = frame(&bytes).unwrap().unwrap();
        assert_eq!(end, bytes.len());
        assert_eq!(understand(head, &bytes[from..end]), Ok(Said::Message { topic: "a/b".into(), content: long.into(), number: Some((9, true)) }));
        assert!(frame(&[0x30, 255, 255, 255, 255]).is_err());
        for (head, body) in [(0x30, &[0, 9, 1][..]), (0x32, &[0, 1, 65]), (0x20, &[0]), (0xf0, &[])] {
            assert!(understand(head, body).is_err());
        }
    }
}
