//! Areas of one project: a theatre with its programme and its workshop, which share the houses.

use jssdb_platform::{Options, Project};
use jssdb_platform::shipping::{Client, files};
use jssdb_persist::Store;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let f = Folder(std::env::temp_dir().join(format!("jssdb-areas-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))));
        let _ = fs::remove_dir_all(&f.0);
        for part in include_str!("theatre.txt").replace("\r\n", "\n").split("== ").skip(1) {
            let (name, text) = part.split_once('\n').unwrap();
            f.write(name, text);
        }
        f
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join("p").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join("p").join(file)).unwrap()
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = self.read(file);
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, &text.replacen(from, to, 1));
    }
    fn app_in(&self, project: &Path, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<String> = args.iter().map(ToString::to_string).collect();
        args.insert(1, project.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        self.app_in(&self.0.join("p"), args)
    }
    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "{p}\nis missing in\n{text}");
    }
}

#[test]
fn an_area_uses_only_what_others_release() {
    let f = Folder::new();
    f.ok(&["pruefen"]);
    has(&f.ok(&["katalog"]), &[
        "  spielplan: Spielplan, freigegeben: vorstellungen. Vorstellungen und Besucher\n",
        "  werkstatt: Werkstatt, freigegeben: nichts\n",
        "aus umrechnungen/reparaturen.sql (reparaturen_roh) [Bereich werkstatt]",
    ]);
    // Who changes a table sees whom it concerns in other areas.
    has(&f.ok(&["verwendung", "vorstellungen"]), &["Sicht werkstatt: sichten/werkstatt.yaml:3 [Bereich werkstatt]", "Bericht aufwand"]);
    f.ok(&["ausfuehren"]);
    has(&f.ok(&["bericht", "aufwand"]), &["Bonn       12       400"]);

    let wrong = |file: &str, from: &str, to: &str, parts: &[&str]| {
        let before = f.read(file);
        f.change(file, from, to);
        let e = f.app(&["pruefen"]).unwrap_err();
        has(&e, parts);
        f.write(file, &before);
    };
    wrong("bereiche/spielplan.yaml", "[vorstellungen]", "[]", &[
        "1 Fehler", "sichten/werkstatt.yaml:3: Tabelle 'vorstellungen' gehört zum Bereich 'spielplan' und ist nicht freigegeben. Bau es nicht nach"]);
    wrong("bereiche/spielplan.yaml", "[vorstellungen]", "[vorstellung, reparaturen, haeuser]", &[
        "bereiche/spielplan.yaml:4: 'reparaturen' gehört zum Bereich 'werkstatt'. Nur der kann es freigeben",
        "bereiche/spielplan.yaml:4: 'haeuser' gehört zu keinem Bereich"]);
    wrong("bereiche/spielplan.yaml", "[vorstellungen]", "[vorstellungn]", &["heißt nichts 'vorstellungn', meinst du 'vorstellung'?"]);
    wrong("tabellen/reparaturen.yaml", "werkstatt", "werkstat", &["tabellen/reparaturen.yaml:2: den Bereich 'werkstat' gibt es nicht, meinst du 'werkstatt'?"]);
    // What all share depends on nobody.
    wrong("umrechnungen/haeuser.sql", "FROM haeuser_roh", "FROM haeuser_roh JOIN (SELECT DISTINCT haus AS h FROM vorstellungen) AS v ON v.h = haus", &[
        "umrechnungen/haeuser.sql:1: Tabelle 'vorstellungen' gehört zum Bereich 'spielplan'. Was gemeinsam ist, darf nicht davon abhängen"]);
    f.ok(&["pruefen"]);
}

#[test]
fn a_role_of_an_area_sees_only_that() {
    let f = Folder::new();
    let p = Project::read(&f.0.join("p")).unwrap().0;
    assert!(p.roles["kasse"].reports.has("besucher") && !p.roles["kasse"].reports.has("aufwand"));
    f.change("rollen/kasse.yaml", "bereich: spielplan\n", "");
    let p = Project::read(&f.0.join("p")).unwrap().0;
    assert!(p.roles["kasse"].reports.has("aufwand"));
}

#[test]
fn an_area_loads_its_own_sources() {
    let f = Folder::new();
    f.ok(&["ausfuehren"]);
    f.write("daten/vorstellungen.csv", "vorstellung,haus,monat,besucher\nV3,Oper,203002,500\n");
    f.write("daten/reparaturen.csv", "auftrag,haus,monat,stunden\nA3,Oper,203002,7\n");
    let run = f.ok(&["ausfuehren", "--bereich", "werkstatt"]);
    has(&run, &["reparaturen: 3 Zeilen (vorher 2)", "vorstellungen: 2 Zeilen (vorher 2), unverändert"]);
    assert!(!run.contains("vorstellungen_roh"), "{run}");
    has(&f.ok(&["laeufe"]), &["Befehl, nur Bereich werkstatt"]);
    has(&f.ok(&["ausfuehren"]), &["vorstellungen: 3 Zeilen (vorher 2)"]);
    has(&f.app(&["ausfuehren", "--bereich", "werkstat"]).unwrap_err(), &["meinst du 'werkstatt'?"]);
    has(&f.app(&["ausfuehren", "--bereich", "werkstatt", "--neu"]).unwrap_err(), &["geht nicht zusammen"]);
    f.change("bereiche/werkstatt.yaml", "bezeichnung", "taeglich: [\"25:00\"]\nbezeichnung");
    has(&f.app(&["pruefen"]).unwrap_err(), &["bereiche/werkstatt.yaml:2: '25:00' ist keine Uhrzeit"]);
}

#[test]
fn a_new_file_goes_into_an_area_and_what_it_shares_does_not() {
    let f = Folder::new();
    let new = |name: &str, text: &str| {
        fs::write(f.0.join(name), text).unwrap();
        let said = f.ok(&["vorschlag", f.0.join(name).to_str().unwrap(), "--bereich", "garderobe"]);
        f.ok(&["pruefen"]);
        said
    };
    new("kostueme.csv", "Beleg;haus;Stoff;Kosten\nK7;Oper;Samt;12,50\nK9;Studio;Leinen;8,00\n");
    has(&f.read("bereiche/garderobe.yaml"), &["bereich: garderobe\n"]);
    for file in ["tabellen/kostueme_roh.yaml", "tabellen/kostueme.yaml", "sichten/kostueme_sicht.yaml", "berichte/kostueme_bericht.yaml"] {
        has(&f.read(file), &["\nbereich: garderobe\n"]);
    }
    assert!(!f.read("merkmale/stoff.yaml").contains("bereich"), "others shall find it");
    // Views of others are not proposed, and without an area it asks.
    assert!(!new("pannen.csv", "Panne;vorstellung;Minuten\nX4;V1;12\nX5;V2;7\n").contains("aus der Sicht 'spielplan'"));
    fs::write(f.0.join("tarife.csv"), "Tarif;Preis\nA;12,50\nB;9,50\n").unwrap();
    has(&f.ok(&["vorschlag", f.0.join("tarife.csv").to_str().unwrap()]), &["Zu welchem Bereich gehört das? Es gibt: garderobe, spielplan, werkstatt"]);
    // More about the houses is for all.
    let said = new("groesse.csv", "haus;Leitung\nOper;Kim\nStudio;Lee\n");
    has(&said, &["gehören zu keinem Bereich, denn sie beschreiben gemeinsame Merkmale"]);
    has(&f.read("tabellen/haeuser.yaml"), &["felder: [ort, leitung]"]);
    assert!(!f.read("tabellen/groesse.yaml").contains("bereich"));
    f.ok(&["ausfuehren"]);
}

#[test]
fn one_area_is_shipped_alone() {
    let f = Folder::new();
    f.ok(&["ausfuehren"]);
    let copy = |from: &Path, to: &Path| {
        for (name, text) in files(from).unwrap() {
            fs::create_dir_all(to.join(&name).parent().unwrap()).unwrap();
            fs::write(to.join(name), text).unwrap();
        }
    };
    let (here, root) = (f.0.join("p"), f.0.join("server"));
    copy(&here, &root);
    fs::create_dir_all(root.join("daten")).unwrap();
    for d in fs::read_dir(here.join("daten")).unwrap() {
        let d = d.unwrap();
        fs::copy(d.path(), root.join("daten").join(d.file_name())).unwrap();
    }
    f.app_in(&root, &["ausfuehren"]).unwrap();
    let out = f.app_in(&root, &["nutzer", "chef", "--rollen", "alles"]).unwrap();
    let password = out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string();
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (options, project) = (Options { tls: None, backups: Some(f.0.join("vorher")), ..Options::default() }, Project::read(&root).unwrap().0);
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, options));
    let ship = |area: &str, agreed: Option<&str>| Client::new(&url, None)?.ship(&here, ("chef", &password), "1", (&files(&here)?, Some(area)), agreed, &[]);
    let send = |area: &str| {
        let preview = ship(area, None).unwrap();
        let print = preview.rsplit("--ja ").next().unwrap().trim().to_string();
        has(&ship(area, Some(&print)).unwrap(), &["Ausgeliefert."]);
        preview
    };

    // Both areas are being worked on, and only one is ready.
    f.change("umrechnungen/reparaturen.sql", "stunden FROM", "stunden * 2 AS stunden FROM");
    f.write("berichte/monate.yaml", "bericht: monate\nbereich: werkstatt\nsicht: werkstatt\nzeilen: [monat]\nkennzahlen: [stunden]\n");
    f.change("umrechnungen/vorstellungen.sql", "besucher FROM", "besucher + 1 AS besucher FROM");
    let preview = send("werkstatt");
    has(&preview, &["umrechnungen/reparaturen.sql: geändert", "berichte/monate.yaml: neu", "Tabelle reparaturen: anders berechnet stunden", "Bericht aufwand"]);
    assert!(!preview.contains("umrechnungen/vorstellungen.sql"), "{preview}");
    let at = |file: &str| fs::read_to_string(root.join(file)).unwrap();
    assert!(at("umrechnungen/reparaturen.sql").contains("* 2") && !at("umrechnungen/vorstellungen.sql").contains("+ 1"));

    // The others must still fit: here nobody uses the release any more, there somebody does.
    f.change("bereiche/spielplan.yaml", "[vorstellungen]", "[]");
    f.change("sichten/werkstatt.yaml", ", vorstellungen", "");
    f.change("berichte/aufwand.yaml", ", besucher", "");
    f.ok(&["pruefen"]);
    has(&ship("spielplan", None).unwrap_err(), &["der Bereich 'spielplan' passt nicht zu dem, was auf dem Server ist. Geändert ist nichts", "nicht freigegeben"]);
    send("werkstatt");
    send("spielplan");

    // Something shared goes first.
    f.write("merkmale/gewerk.yaml", "merkmal: gewerk\ntyp: text\n");
    f.change("tabellen/reparaturen.yaml", "[haus, monat]", "[haus, monat, gewerk]");
    f.change("umrechnungen/reparaturen.sql", "monat,", "monat, 'Holz' AS gewerk,");
    has(&ship("werkstatt", None).unwrap_err(), &["das Merkmal 'gewerk' gibt es nicht", "--bereich gemeinsam"]);
    has(&send("gemeinsam"), &["merkmale/gewerk.yaml: neu"]);
    send("werkstatt");
    has(&ship("garderobe", None).unwrap_err(), &["den Bereich 'garderobe' gibt es nicht"]);
    assert_eq!(files(&here).unwrap(), files(&root).unwrap());
}

#[test]
fn areas_start_by_a_file_and_after_each_other() {
    let f = Folder::new();
    let wrong = |text: &str, messages: &[&str]| {
        f.write("bereiche/werkstatt.yaml", &format!("bereich: werkstatt\n{text}\n"));
        has(&f.app(&["pruefen"]).unwrap_err(), messages);
    };
    wrong("nach: [spielplan]", &["bereiche/werkstatt.yaml:2: 'spielplan' startet nie von selbst", "in bereiche/spielplan.yaml"]);
    wrong("nach: [gemeinsam]", &["in zeitplan.yaml unter 'gemeinsam'"]);
    wrong("nach: [werkstat]", &["meinst du 'werkstatt'?"]);
    wrong("nach: [werkstatt]", &["warten im Kreis"]);
    wrong("wochentage: [mo]\nalle_minuten: 5", &["werkstatt.yaml:2: 'wochentage' und 'monatstage' gelten für"]);
    wrong("taeglich: [\"05:00\"]\nwochentage: [montag]", &[":3: 'montag' ist kein Wochentag. Erlaubt sind: mo, di"]);
    wrong("taeglich: [\"05:00\"]\nmonatstage: [31]", &[":3: '31' gibt es nicht in jedem Monat"]);
    wrong("taeglich: [\"05:00\"]\nmonatstage: [1]\nwochentage: [mo]", &["entweder"]);
    wrong("bei_datei: daten/*.csv", &["eine einzelne Datei ohne *"]);
    wrong("wiederholen: {hoechstens: 3, nach_minuten: 5}", &["nichts startet einen Lauf"]);
    wrong("alle_minuten: 5\nwiederholen: {hoechstens: 30, nach_minuten: 5}", &["muss so aussehen"]);
    f.write("bereiche/spielplan.yaml", "bereich: spielplan\nbezeichnung: Spielplan\nfreigabe: [vorstellungen]\nbei_datei: daten/spielplan.txt\nwiederholen: {hoechstens: 3, nach_minuten: 1}\n");
    f.write("bereiche/werkstatt.yaml", "bereich: werkstatt\nbezeichnung: Werkstatt\nnach: [spielplan, gemeinsam]\n");
    f.write("zeitplan.yaml", "gemeinsam:\n  nach: [werkstatt]\n");
    has(&f.app(&["pruefen"]).unwrap_err(), &["zeitplan.yaml:2: die Bereiche warten im Kreis", "werkstatt.yaml:3: die Bereiche warten im Kreis"]);
    f.write("zeitplan.yaml", "gemeinsam:\n  bei_datei: daten/fertig.txt\n");
    f.ok(&["ausfuehren"]);
    has(&f.ok(&["laeufe"]), &["Gemeinsames: bei neuer Datei daten/fertig.txt. Als Nächstes: wartet auf eine neue Datei",
        "Werkstatt: nach Spielplan, gemeinsam. Als Nächstes: wartet auf Spielplan, gemeinsam"]);

    let root = f.0.join("p");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options::default()));
    let runs = || {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(s, "GET /api/laeufe HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let wait = |parts: &[&str]| {
        let begin = std::time::Instant::now();
        while !parts.iter().all(|p| runs().contains(p)) {
            assert!(begin.elapsed().as_secs() < 90, "{parts:?}\nis missing in\n{}", runs());
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    };
    wait(&["\"steuerung\":[[\"gemeinsam\",\"Gemeinsames\""]);
    assert!(!runs().contains("nur Bereich"), "{}", runs());
    // Both together, the second after a file says that the delivery is complete.
    f.write("daten/fertig.txt", "1");
    f.write("daten/vorstellungen.csv", "vorstellung,haus,monat,besucher\nV3,Oper,kaputt,500\n");
    f.write("daten/spielplan.txt", "1");
    wait(&["Neue Datei, nur Bereich spielplan", "Neue Datei, nur Bereich gemeinsam", "fehlgeschlagen, Versuch 1 von 3", "wartet auf Spielplan, gemeinsam"]);
    assert!(!runs().contains("nur Bereich werkstatt"), "{}", runs());
    f.write("daten/vorstellungen.csv", "vorstellung,haus,monat,besucher\nV3,Oper,203002,500\n");
    f.write("daten/spielplan.txt", "zum zweiten Mal");
    wait(&["Nach spielplan und gemeinsam, nur Bereich werkstatt"]);
}
