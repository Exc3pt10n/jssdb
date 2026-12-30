//! Reports and planning forms in a browser on the same computer.

use crate::http::{self, Request, Response, list, text};
use crate::model::{Project, Trait};
use crate::planning::{Actual, Cell, Entry, Mask, Refused, actual, copy_actual, enter, mask};
use crate::report::{Pivot, report, show_measure, show_with, today};
use jssdb_persist::Store;
use jssdb_types::{Field, Value};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const MAX_CONNECTIONS: usize = 64;

struct App {
    project: Project,
    store: Store,
    /// By planning, until the next run. Entries do not change them.
    actuals: HashMap<String, Arc<Actual>>,
}

struct Web {
    app: Mutex<App>,
    addr: SocketAddr,
    user: String,
    connections: AtomicUsize,
}

/// Answer until the program ends. The listener must be bound to the loopback interface, because
/// everybody who reaches it may read and plan.
pub fn serve(listener: &TcpListener, project: Project, store: Store) -> std::io::Result<()> {
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "nur auf dem eigenen Rechner erlaubt"));
    }
    let user = ["USERNAME", "USER"].iter().find_map(|n| std::env::var(n).ok()).unwrap_or("unbekannt".into());
    let web = Arc::new(Web { app: Mutex::new(App { project, store, actuals: HashMap::new() }), addr, user, connections: AtomicUsize::new(0) });
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if web.connections.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
            web.connections.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        let shared = web.clone();
        let work = move || {
            let _counted = Counted(&shared.connections);
            shared.converse(&stream);
        };
        if std::thread::Builder::new().spawn(work).is_err() {
            web.connections.fetch_sub(1, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Counts a connection down, also after a panic.
struct Counted<'a>(&'a AtomicUsize);
impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

type Failure = (&'static str, String);

fn wrong(message: String) -> Failure {
    ("400 Bad Request", message)
}

impl Web {
    fn app(&self) -> MutexGuard<'_, App> {
        self.app.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mask(&self, name: &str, version: &str) -> Result<String, Failure> {
        let mut app = self.app();
        if app.actuals.get(name).is_none_or(|a| a.day != today()) {
            let new = actual(&app.project, name, app.store.database()).map_err(wrong)?;
            app.actuals.insert(name.into(), Arc::new(new));
        }
        let (p, db, actual) = (app.project.clone(), app.store.database().clone(), app.actuals[name].clone());
        drop(app);
        Ok(mask_json(&p, &mask(&p, name, version, &actual, &db).map_err(wrong)?))
    }

    fn converse(&self, stream: &TcpStream) {
        // Whoever sends something else gets no answer, and errors here are theirs.
        let Ok(request) = http::read(stream) else { return };
        let (status, kind, body) = match self.answer(&request) {
            Ok((kind, body)) => ("200 OK", kind, body),
            Err((status, message)) => (status, "application/json", format!("{{\"fehler\":{}}}", text(&message))),
        };
        let _ = http::write(stream, &Response { status, kind, body });
    }

    /// Whether this server's own page sent the request. Another page can make the browser send
    /// requests here too, or give its own name the address 127.0.0.1.
    fn is_ours(&self, r: &Request) -> bool {
        let names = [format!("127.0.0.1:{}", self.addr.port()), format!("localhost:{}", self.addr.port())];
        let host = r.header("host").is_some_and(|h| names.iter().any(|n| n == h));
        let origin = r.header("origin").is_none_or(|o| names.iter().any(|n| o == format!("http://{n}")));
        // A page elsewhere cannot send this header without asking first, and gets no permission.
        host && origin && (r.method == "GET" || r.header("x-jssdb") == Some("1"))
    }

    fn answer(&self, r: &Request) -> Result<(&'static str, String), Failure> {
        if !self.is_ours(r) {
            return Err(("403 Forbidden", "diese Anfrage kommt nicht von der eigenen Seite".into()));
        }
        let value = |name: &str| r.value(name).ok_or(wrong(format!("die Angabe '{name}' fehlt")));
        const JSON: &str = "application/json";
        let snapshot = || {
            let app = self.app();
            (app.project.clone(), app.store.database().clone())
        };
        Ok(match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/") => ("text/html", include_str!("web/index.html").into()),
            ("GET", "/app.js") => ("text/javascript", include_str!("web/app.js").into()),
            ("GET", "/app.css") => ("text/css", include_str!("web/app.css").into()),
            ("GET", "/api/app") => (JSON, overview(&self.app().project)),
            ("GET", "/api/bericht") => {
                let (p, db) = snapshot();
                (JSON, report_json(&p, &report(&p, value("name")?, &db).map_err(wrong)?))
            }
            ("GET", "/api/planung") => (JSON, self.mask(value("name")?, value("version")?)?),
            ("POST", "/api/planung") => {
                let key = r.values.iter().filter_map(|(n, v)| match n.as_str() {
                    "merkmal" => Some(Some(v.clone())),
                    "leer" => Some(None),
                    _ => None,
                });
                let e = Entry {
                    planning: value("name")?,
                    version: value("version")?,
                    key: key.collect(),
                    seen: value("gesehen")?,
                    new: value("neu")?,
                    user: &self.user,
                };
                let mut app = self.app();
                let App { project, store, .. } = &mut *app;
                enter(project, &e, store).map_err(|e| match e {
                    Refused::Changed(m) => ("409 Conflict", m),
                    Refused::Wrong(m) => wrong(m),
                })?;
                drop(app);
                (JSON, self.mask(e.planning, e.version)?)
            }
            ("POST", "/api/uebernehmen") => {
                let mut app = self.app();
                let App { project, store, .. } = &mut *app;
                copy_actual(project, value("name")?, value("version")?, &self.user, store).map_err(wrong)?;
                (JSON, "{}".into())
            }
            ("POST", "/api/ausfuehren") => {
                let mut app = self.app();
                let project = crate::command::read(&app.project.root).map_err(wrong)?;
                let changes = crate::build::compute(&project, app.store.database(), false).map_err(wrong)?;
                let warnings: Vec<String> = changes.iter().flat_map(|c| c.warnings.clone()).collect();
                app.actuals.clear();
                crate::build::store(changes, &mut app.store).map_err(wrong)?;
                app.project = project;
                (JSON, format!("{{\"hinweise\":{}}}", list(warnings.iter().map(|w| text(w)))))
            }
            _ => return Err(("404 Not Found", "das gibt es hier nicht".into())),
        })
    }
}

fn overview(p: &Project) -> String {
    let root = p.root.canonicalize().unwrap_or_else(|_| p.root.clone());
    let name = root.file_name().map_or("JSSDB".into(), |n| n.to_string_lossy());
    let planning = |(n, plan): (&String, &crate::model::Planning)| {
        let versions = list(plan.versions.iter().map(|(v, _)| text(v)));
        format!("{{\"name\":{},\"versionen\":{versions}}}", text(n))
    };
    format!(
        "{{\"name\":{},\"berichte\":{},\"planungen\":{}}}",
        text(&name), list(p.reports.keys().map(|n| text(n))), list(p.plannings.iter().map(planning)))
}

fn label(p: &Project, f: &Field) -> String {
    text(p.traits.get(&f.name).map_or(&f.name, |t: &Trait| &t.label))
}

fn unit(p: &Project, f: &Field) -> String {
    let unit = p.tables.values().flat_map(|t| &t.fields).find(|m| m.name == f.name).and_then(|m| m.unit.as_ref());
    text(&unit.map_or(f.name.clone(), |u| format!("{} ({u})", f.name)))
}

/// `[shown, value to send back]`, where the second is null for an empty `Merkmal`.
fn trait_value(f: Option<&Field>, v: &Value, texts: Option<&HashMap<String, String>>) -> String {
    match (f, texts) {
        (Some(f), Some(t)) if *v != Value::Null => format!("[{},{}]", text(&show_with(f, v, t)), text(&f.show(v))),
        _ => "[\"(leer)\",null]".into(),
    }
}

fn report_json(p: &Project, r: &Pivot) -> String {
    let line = |(keys, cells): &(Vec<Value>, Vec<Value>)| {
        let is_sum = keys.len() < r.rows.len();
        let keys = list(r.head(keys).iter().map(|k| text(k)));
        let cells = list(r.measures.iter().cycle().zip(cells).map(|(f, v)| text(&show_measure(f, v))));
        format!("[{keys},{cells},{is_sum}]")
    };
    format!(
        "{{\"zeilen\":{},\"spalte\":{},\"werte\":{},\"kennzahlen\":{},\"daten\":{}}}",
        list(r.rows.iter().map(|f| label(p, f))),
        r.column.as_ref().map_or("null".into(), |c| label(p, c)),
        list(r.across.iter().map(|v| text(&r.over(v)))),
        list(r.measures.iter().map(|f| unit(p, f))),
        list(r.lines.iter().map(line)),
    )
}

fn mask_json(p: &Project, m: &Mask) -> String {
    let cell = |c: &Cell| {
        let number = |v: Option<i64>| text(&v.map_or(String::new(), |v| show_measure(&m.measure, &Value::Int64(v))));
        format!("[{},{}]", number(c.actual), number(c.plan))
    };
    let line = |(keys, cells, sum): &(Vec<Value>, Vec<Cell>, Cell)| {
        let keys = list(m.rows.iter().zip(keys).zip(&m.texts).map(|((f, v), t)| trait_value(Some(f), v, Some(t))));
        format!("[{keys},{},{}]", list(cells.iter().map(cell)), cell(sum))
    };
    format!(
        "{{\"zeilen\":{},\"spalte\":{},\"werte\":{},\"kennzahl\":{},\"daten\":{},\"summen\":{},\"gesamt\":{}}}",
        list(m.rows.iter().map(|f| label(p, f))),
        m.column.as_ref().map_or("null".into(), |c| label(p, c)),
        list(m.across.iter().map(|v| trait_value(m.column.as_ref(), v, m.texts.last()))),
        unit(p, &m.measure),
        list(m.lines.iter().map(line)),
        list(m.totals.0.iter().map(cell)),
        cell(&m.totals.1),
    )
}
