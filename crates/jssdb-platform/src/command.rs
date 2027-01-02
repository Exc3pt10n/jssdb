//! `jssdb app`: what a person or an assistant does with a project.

use crate::backup::back_up;
use crate::points;
use crate::restoring::{no_backup, rehearse, restore};
use crate::build::{Change, Load, is_log_long, preview};
use crate::check::{check, hints};
use crate::cloud::{Cloud, is_cloud};
use crate::model::{hint, Kind, Project, is_name};
use crate::access::{EVERYTHING, Reach};
use crate::assistant::Assistant;
use crate::outlook::{self, Source as Foreseen};
use crate::planning::actual;
use crate::report::as_text;
use jssdb_types::time::parse_date;
use crate::metrics::Secret;
use crate::tls::Tls;
use crate::users::{User, Users, hash, new_password, refuse_foreign, user_name};
use crate::runs::{Run, now, past, reason, show_time, user};
use crate::notify::{self, Ways};
use crate::post::{self, Mail, check_webhook};
use crate::setup;
use crate::ship;
use crate::source::{Look, fits};
use crate::testdata;
use crate::newer::keep_asking;
use crate::transport::Transport;
use crate::build::testdata as tests;
use crate::steps::{Progress, fresh, set_aside, show_millis, steps};
use crate::forward::Goal;
use crate::protocol::{self, model_files};
use crate::odbc::{advice, parts};
use crate::company::{self, Company, Way};
use crate::connect::{Access, Links, Sources, Trust, check_address, connect};
use crate::stream::is_stream;
use crate::suggest::{check_new, sap_part, InCloud, Sample, Suggestion, name_of, series, suggest, suggest_from, suggest_stream, suggest_table, Told};
use crate::web::{FOR_OTHERS, Options, serve};
use jssdb_persist::Store;
use jssdb_storage::Database;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
jssdb app - Anwendungen aus Textdateien

  jssdb app vorschlag  PROJEKT DATEI [--name NAME] Modell für eine Datei vorschlagen und anlegen
                                                  (CSV, Excel mit --blatt NAME, oder Parquet);
                                                  mit --bereich NAME in diesem Bereich,
                                                  mit --mit-planung auch eine Planung
  jssdb app vorschlag  PROJEKT TABELLE --quelle NAME [--name NAME]
                                                  dasselbe für eine Tabelle in einer Datenbank; mit
                                                  --aus-log kommen nach dem ersten Lauf nur noch
                                                  Änderungen aus deren Log (PostgreSQL, SQL Server)
  jssdb app quelle     PROJEKT                    zeigen, welche Datenbanken dieser Rechner kennt
  jssdb app quelle     PROJEKT NAME               deren Tabellen zeigen
  jssdb app quelle     PROJEKT NAME postgresql://NUTZER@SERVER:5432/DATENBANK
  jssdb app quelle     PROJEKT NAME \"odbc:Driver={NAME};Server=SERVER;UID=NUTZER\"
           [--ca DATEI | --unverschluesselt]      eine Datenbank einrichten oder ändern, nachdem die
                                                  Verbindung geklappt hat; mit --loeschen vergessen.
                                                  Das Passwort steht in JSSDB_PASSWORT, oder er fragt danach
  jssdb app quelle     PROJEKT NAME s3://SCHLUESSEL@SERVER/BUCKET
  jssdb app quelle     PROJEKT NAME azure://KONTO@KONTO.blob.core.windows.net/CONTAINER
                                                  dasselbe für Dateien in der Cloud
  jssdb app vorschlag  PROJEKT \"ORDNER/*.csv\" --quelle NAME
                                                  ein Modell für alle Dateien, die so heißen
  jssdb app quelle     PROJEKT NAME rest:https://SERVER/PFAD
           [--anmeldung ART] [--darf-senden]      eine REST-Schnittstelle einrichten. ART ist bearer,
                                                  \"kopfzeile NAME\", \"parameter NAME\" oder
                                                  \"oauth https://ADRESSE\"
  jssdb app nachricht  PROJEKT                    zeigen, wer erfährt, wenn Daten nicht wie geplant laden,
                                                  Sicherungen scheitern oder die Platte voll wird
  jssdb app nachricht  PROJEKT NAME teams         einen Kanal in Teams einrichten. Fragt nach der Adresse
                                                  des Webhooks, oder sie steht in JSSDB_PASSWORT
  jssdb app nachricht  PROJEKT NAME smtp://NUTZER@SERVER:587 --an A,B [--von C] [--ca DATEI | --unverschluesselt]
                                                  Mails einrichten; mit smtps:// auf Port 465
  jssdb app nachricht  PROJEKT NAME [--testen | --loeschen]
                                                  eine Probe schicken, oder nichts mehr schicken
  jssdb app anleitung  PROJEKT                    die Anleitung für AICA und andere KI-Assistenten
                                                  in das Projekt schreiben oder erneuern
  jssdb app mcp        PROJEKT [--rollen A,B]     lesender Zugang für KI-Assistenten (MCP), den sie selbst
                                                  starten. Ohne --rollen sehen sie nur das Modell, sonst
                                                  auch die Daten, die diese Rollen sehen dürfen
  jssdb app pruefen    PROJEKT                    alle Dateien des Modells prüfen
  jssdb app katalog    PROJEKT                    zeigen, was es schon gibt: Merkmale, Kennzahlen, Tabellen, Berichte
  jssdb app suche      PROJEKT WORT WORT ...      zeigen, was davon das Modell schon hat, worum es sich
                                                  erweitern lässt und was fehlt
  jssdb app verwendung PROJEKT NAME               zeigen, was von einem Teil oder einer Spalte wie
                                                  absatz.menge abhängt, bevor jemand sie ändert
  jssdb app vorschau   PROJEKT                    zeigen, was 'ausfuehren' ändern würde
  jssdb app ausfuehren PROJEKT                    neue Lieferungen laden und Tabellen berechnen;
                                                  bei beiden: --neu rechnet alles aus allen Lieferungen,
                                                  --tabelle NAME nur diese und was auf ihr aufbaut,
                                                  mit --verwerfen auch, wenn der Quelle alte Zeilen fehlen,
                                                  --bereich NAME lädt nur dessen Quellen
  jssdb app laeufe     PROJEKT [TABELLE]          zeigen, was die letzten Läufe geladen haben, wie lange
                                                  es dauerte und wie frisch die Daten sind; mit TABELLE
                                                  nur zu dieser, auch ihre aussortierten Zeilen
  jssdb app bericht    PROJEKT NAME               einen Bericht zeigen, mit --stichtag 2027-01-31 für diesen Tag
  jssdb app prognose   PROJEKT PLANUNG [--bis 202612]
                                                  was für eine Planung mit 'prognose' zu erwarten ist, wie gut
                                                  das an bekannten Monaten gepasst hätte, und auffällige Werte;
                                                  mit --bis zählen Ist-Werte nur bis zu diesem Monat
  jssdb app starten    PROJEKT [--port N]         Berichte und Planung im Browser, nur auf diesem
                                                  Rechner, bis Strg+C (sonst Port 4080)
           [--adresse IP --zertifikat DATEI --schluessel DATEI]
                                                  verschlüsselt und auch für andere Rechner; dafür
                                                  muss es Nutzer geben. 0.0.0.0 steht für alle Adressen
           [--sicherungen ORDNER]                 jeden Tag dort ganz sichern, die letzten 14 bleiben, und
                                                  alle 10 Minuten, was sich geändert hat
           [--zweite-sicherung ORDNER]            dasselbe alle 10 Minuten auch dort, in einem eingehängten
                                                  Ordner eines anderen Rechners
           [--frei-mindestens 50GB]               eine Nachricht schicken, wenn auf der Platte weniger
                                                  frei ist (sonst unter 10 %, höchstens 20 GB)
           [--ohne-versionshinweis]               nicht bei GitHub nachsehen, ob es eine neuere Version gibt
  jssdb app ueberwachung PROJEKT [--neu | --loeschen]
                                                  das Geheimnis, mit dem eure Überwachung die Messwerte
                                                  der Seite unter /metrics lesen darf, erneuern oder löschen
  jssdb app hochladen  https://SERVER:PORT TABELLE DATEI --nutzer NAME [--ca DATEI] [--ja STAND]
                                                  eine neue Datei mit Daten an einen Server schicken, erst
                                                  nur zeigen, was sie ändern würde
  jssdb app testdaten  PROJEKT https://SERVER:PORT --nutzer NAME [--ca DATEI] [--ja STAND]
                                                  zeigen, welchen Ausschnitt der Daten auf dem Server man
                                                  zum Entwickeln bekäme und wie er geschützt ist, und mit
                                                  --ja und dem gezeigten STAND holen. Er ersetzt hier die
                                                  Rohdaten. Regeln dazu stehen in testdaten.yaml
  jssdb app testdaten  PROJEKT [--loeschen]       zeigen, welche Tabellen Testdaten sind; mit --loeschen
                                                  laden sie wieder aus ihren eigenen Quellen
  jssdb app sichern    PROJEKT ORDNER             jetzt eine Sicherung in diesem Ordner anlegen
  jssdb app staende    SICHERUNG                  zeigen, welche Zeitpunkte sich aus einer laufenden
                                                  Sicherung (ORDNER/PROJEKT-laufend) zurückholen lassen
  jssdb app wiederherstellen SICHERUNG PROJEKT [--zeitpunkt \"2027-01-31 10:15\"]
                                                  aus einer Sicherung ein neues Projekt machen, aus einer
                                                  laufenden mit dem letzten Stand oder dem vom Zeitpunkt
  jssdb app probe      SICHERUNG ORDNER [--zeitpunkt ...]
                                                  dasselbe nur zur Probe: in ORDNER zurückholen, prüfen, alle
                                                  Berichte rechnen und wieder löschen
  jssdb app einrichten PROJEKT                    zeigen, was auf diesem Rechner noch fehlt, etwa nach dem
                                                  Wiederherstellen: Quellen, Nachrichten, Geheimnisse
  jssdb app nutzer     PROJEKT                    zeigen, wer sich anmelden darf
  jssdb app nutzer     PROJEKT NAME [--rollen A,B] [--neues-passwort | --loeschen]
                                                  anlegen oder ändern. Sobald es Nutzer gibt, verlangt
                                                  die Seite eine Anmeldung. Die Rolle 'alles' gibt es immer
  jssdb app anmeldung  PROJEKT [NAME]             zeigen, ob die Anmeldung mit dem Firmenkonto geht, die in
                                                  zugang/anmeldung.yaml steht, und wer sich so angemeldet
                                                  hat; mit NAME, welche Rollen jemand bekommt
           [--einrichten]                         fragt nach allem, was die Datei braucht, probiert es aus
                                                  und schreibt sie
           [--geheimnis | NAME --loeschen]        nach dem Passwort des lesenden Kontos oder dem Geheimnis
                                                  der Anwendung fragen; den Namen für jemand anderen freigeben
  jssdb app protokoll  PROJEKT [--zugriffe]       zeigen, wer wann Rechte, Modell und Daten geändert hat,
                                                  oder wer sich angemeldet und Daten mitgenommen hat
           [--pruefen [DATEI]]                    nachsehen, ob jemand es geändert hat, auch im Vergleich
                                                  mit dem, was ein anderes System empfangen hat
           [--weitergeben syslog+tls://SERVER:PORT] [--ca DATEI | --unverschluesselt]
                                                  jede neue Zeile dorthin schicken
           [--testen | --loeschen]                eine Probe schicken, oder nichts mehr weitergeben
           [--datei DATEI] [--behalten TAGE]      alles in eine Datei schreiben; wie lange Zugriffe bleiben
  jssdb app person     PROJEKT [https://SERVER:PORT --nutzer NAME [--ca DATEI]] MERKMAL=WERT \"Vorname Nachname\" ...
                                                  zeigen, wo etwas über eine Person steht; ohne Angaben,
                                                  wer schon gelöscht ist. Läuft die Plattform, dann mit ihrer
                                                  Adresse. Statt eines Merkmals geht auch tabelle.spalte=WERT
                                                  und nutzer=NAME
           [--datei auskunft.xlsx]                alles davon in eine Datei schreiben
           [--loeschen [--summen-behalten] [--leeren TABELLE.SPALTE] [--ja STAND]]
                                                  zeigen, was das Löschen ändern würde, und mit --ja und dem
                                                  gezeigten STAND löschen
  jssdb app ausliefern PROJEKT https://SERVER:PORT --nutzer NAME [--ca DATEI] [--ja STAND]
                                                  zeigen, was dieser Stand aus Git auf dem Server ändern
                                                  würde, und mit --ja und dem gezeigten STAND ändern.
                                                  Mit --bereich NAME nur diesen Bereich. Neue Dateien mit
                                                  Daten schickt --lieferung DATEI mit, auch mehrmals
                                                  Das Passwort steht in JSSDB_PASSWORT, oder er fragt danach
                                                  Verlangt der Server eine Freigabe: --freigabe DATEI
  jssdb app freigabe   https://SERVER:PORT --nutzer NAME [--bereich NAME] [--ca DATEI] [--ja STAND]
                                                  zeigen, welcher Stand dort läuft und ob er für den
                                                  nächsten Server freigegeben ist, und mit --ja freigeben.
                                                  --datei DATEI speichert die Freigabe
  jssdb app transport  PROJEKT                    zeigen, welchen Weg Modelle auf diesen Server nehmen.
                                                  Ohne Einrichtung liefert jeder direkt aus, der es darf
           [--freigeber A,B [--auch-eigene]]      diese Nutzer geben hier Stände für den nächsten Server
                                                  frei, sonst nur, was andere ausgeliefert haben
           [--nur-freigegeben SCHLUESSEL]         nur annehmen, was der Server mit diesem Schlüssel
                                                  freigegeben hat
           [--notfall KENNUNG --grund TEXT]       einen Stand ohne Freigabe durchlassen, vier Stunden lang
           [--neu | --loeschen]                   neuer Schlüssel; den Transportweg abschalten

PROJEKT ist ein Ordner. Die Datenbank liegt darin unter 'datenbank', oder mit --data DIR woanders.
Ohne Modell legt 'vorschlag' den Ordner an. Das Format steht in docs/platform.md.";

/// Kept out of Git, because a project is shared and its data often must not be.
const IGNORED: &str = "/daten/\n/datenbank/\n";

/// Tells an assistant how to work on a project. It matches this version of the program.
/// Two parts, because AICA loads at most 16,000 characters of one at once.
const SKILLS: [(&str, &str); 7] = [
    (".agents/skills/jssdb-modell/SKILL.md", include_str!("skill.md")),
    // What only some projects need.
    (".agents/skills/jssdb-modell/quellen.md", include_str!("quellen.md")),
    (".agents/skills/jssdb-modell/stichtage.md", include_str!("stichtage.md")),
    (".agents/skills/jssdb-modell/bereiche.md", include_str!("bereiche.md")),
    (".agents/skills/jssdb-modell/strukturen.md", include_str!("strukturen.md")),
    (".agents/skills/jssdb-modell/testdaten.md", include_str!("testdaten.md")),
    (".agents/skills/jssdb-planung/SKILL.md", include_str!("skill_planning.md")),
];

/// Lets assistants that know MCP offer the access to the model. Data takes a role, which only the
/// user should add.
const ACCESS: (&str, &str) = (
    ".mcp.json",
    "{\n  \"mcpServers\": {\n    \"jssdb\": {\"command\": \"jssdb\", \"args\": [\"app\", \"mcp\", \".\"]}\n  }\n}\n",
);

type Done = Result<(), String>;

/// Run one command. Results go to `out`, the error is for the user.
pub fn run(args: &[String], out: &mut dyn Write) -> Done {
    // Does not hold the lock of the input, which others take too.
    run_asking(args, &mut BufReader::new(std::io::stdin()), out)
}

/// The same with `input` in place of the keyboard, except for passwords.
pub fn run_asking(args: &[String], input: &mut dyn BufRead, out: &mut dyn Write) -> Done {
    let (mut positional, mut data, mut name) = (Vec::new(), None, None);
    let (mut sheet, mut source, mut area): (Option<String>, Option<String>, Option<String>) = (None, None, None);
    let (mut port, mut until) = (None, None);
    let (mut anew, mut renew, mut delete, mut open_line, mut secret) = (false, false, false, false, false);
    let (mut on_day, mut table): (Option<String>, Option<String>) = (None, None);
    let mut deliveries: Vec<String> = Vec::new();
    let (mut into, mut login, mut authority, mut agreed) = (None, None, None, None);
    let (mut roles, mut address, mut certificate, mut key) = (None, None, None, None);
    let (mut second, mut moment): (Option<String>, Option<String>) = (None, None);
    let (mut to, mut from, mut trial, mut guided) = (None, None, false, false);
    let mut least_room = None;
    let mut quiet = false;
    let (mut release, mut save, mut releasers, mut only, mut emergency, mut reason_given, mut own) = (None, None, None, None, None, None, false);
    let (mut verify, mut visits, mut forward_to, mut stay): (_, _, Option<String>, Option<String>) = (false, false, None, None);
    let mut planning = false;
    let (mut logged, mut less) = (false, false);
    let (mut sign, mut sends) = (None, false);
    let (mut keep_sums, mut empty): (bool, Vec<String>) = (false, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--data" => &mut data,
            "--name" => &mut name,
            "--bereich" => &mut area,
            "--blatt" => &mut sheet,
            "--quelle" => &mut source,
            "--port" => &mut port,
            "--tabelle" => &mut table,
            "--rollen" => &mut roles,
            "--nutzer" => &mut login,
            "--ca" => &mut authority,
            "--anmeldung" => &mut sign,
            "--ja" => &mut agreed,
            "--stichtag" => &mut on_day,
            "--bis" => &mut until,
            "--sicherungen" => &mut into,
            "--zweite-sicherung" => &mut second,
            "--zeitpunkt" => &mut moment,
            "--adresse" => &mut address,
            "--zertifikat" => &mut certificate,
            "--schluessel" => &mut key,
            "--frei-mindestens" => &mut least_room,
            "--an" => &mut to,
            "--freigabe" => &mut release,
            "--datei" => &mut save,
            "--freigeber" => &mut releasers,
            "--nur-freigegeben" => &mut only,
            "--notfall" => &mut emergency,
            "--grund" => &mut reason_given,
            "--von" => &mut from,
            "--weitergeben" => &mut forward_to,
            "--behalten" => &mut stay,
            "--lieferung" => {
                deliveries.push(it.next().ok_or("--lieferung braucht eine Datei")?.clone());
                continue;
            }
            "--auch-eigene" => {
                own = true;
                continue;
            }
            "--pruefen" => {
                verify = true;
                continue;
            }
            "--summen-behalten" => {
                keep_sums = true;
                continue;
            }
            "--leeren" => {
                empty.push(it.next().ok_or("--leeren braucht eine Spalte der Rohdaten wie kunden_roh.strasse")?.clone());
                continue;
            }
            "--zugriffe" => {
                visits = true;
                continue;
            }
            "--testen" => {
                trial = true;
                continue;
            }
            "--neues-passwort" => {
                renew = true;
                continue;
            }
            "--einrichten" => {
                guided = true;
                continue;
            }
            "--geheimnis" => {
                secret = true;
                continue;
            }
            "--unverschluesselt" => {
                open_line = true;
                continue;
            }
            "--verwerfen" => {
                less = true;
                continue;
            }
            "--aus-log" => {
                logged = true;
                continue;
            }
            "--darf-senden" => {
                sends = true;
                continue;
            }
            "--mit-planung" => {
                planning = true;
                continue;
            }
            "--ohne-versionshinweis" => {
                quiet = true;
                continue;
            }
            "--loeschen" => {
                delete = true;
                continue;
            }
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
    if area.as_ref().is_some_and(|a| !crate::model::is_name(a)) {
        return Err("--bereich ist ein Name aus Kleinbuchstaben, Ziffern und _, etwa logistik".into());
    }
    if area.is_some() && positional.first() != Some(&"vorschlag") && !matches!(positional.first(), Some(&"vorschau" | &"ausfuehren" | &"ausliefern" | &"freigabe")) {
        return Err("--bereich gehört nur zu 'vorschlag', 'vorschau', 'ausfuehren', 'ausliefern' und 'freigabe'".into());
    }
    if logged && !(positional.first() == Some(&"vorschlag") && source.is_some()) {
        return Err("--aus-log gehört nur zu 'vorschlag' mit --quelle".into());
    }
    if (name.is_some() || sheet.is_some() || source.is_some() || planning) && positional.first() != Some(&"vorschlag") {
        return Err("--name, --blatt, --mit-planung und --quelle gehören nur zu 'vorschlag'".into());
    }
    if until.is_some() && positional.first() != Some(&"prognose") {
        return Err("--bis gehört nur zu 'prognose'".into());
    }
    let connects = matches!(positional[..], ["quelle", _, _, _] | ["nachricht", _, _, _]);
    if (to.is_some() || from.is_some()) && !matches!(positional[..], ["nachricht", _, _, _]) || trial && !matches!(positional[..], ["nachricht", _, _] | ["protokoll", _]) {
        return Err("--an, --von und --testen gehören nur zu 'nachricht PROJEKT NAME', --testen auch zu 'protokoll PROJEKT'".into());
    }
    if (sign.is_some() || sends) && !matches!(positional[..], ["quelle", _, _, _]) {
        return Err("--anmeldung und --darf-senden gehören nur zu 'quelle' mit einer ADRESSE".into());
    }
    let is_protocol = positional.first() == Some(&"protokoll");
    let is_person = positional.first() == Some(&"person");
    if (keep_sums || !empty.is_empty()) && !(is_person && delete) || !empty.is_empty() && !keep_sums {
        return Err("--summen-behalten gehört nur zu 'person' mit --loeschen, und --leeren nur dazu".into());
    }
    if (verify || visits || forward_to.is_some() || stay.is_some()) && !is_protocol {
        return Err("--zugriffe, --pruefen, --weitergeben und --behalten gehören nur zu 'protokoll PROJEKT'".into());
    }
    if is_protocol && [verify, visits, forward_to.is_some(), stay.is_some(), trial, delete, save.is_some()].iter().filter(|o| **o).count() > 1 {
        return Err("'protokoll' macht nur eines auf einmal. Nimm eine der Angaben".into());
    }
    if open_line && !connects && forward_to.is_none() {
        return Err("--unverschluesselt gehört nur zu 'quelle' und 'nachricht' mit einer ADRESSE und zu 'protokoll' mit --weitergeben".into());
    }
    let load = match &table {
        _ if area.is_some() && (anew || table.is_some()) => return Err("--bereich geht nicht zusammen mit --neu und --tabelle".into()),
        Some(_) if anew => return Err("--neu rechnet schon alles, --tabelle nur eine. Nimm eines von beiden".into()),
        Some(t) if less => Load::Less(t),
        Some(t) => Load::Table(t),
        None if less => return Err("--verwerfen gehört nur zu --tabelle NAME".into()),
        None if anew && !matches!(positional[..], ["ueberwachung" | "transport", _]) => Load::Anew,
        None => area.as_deref().filter(|_| !matches!(positional.first(), Some(&"vorschlag" | &"ausliefern" | &"freigabe"))).map_or(Load::All, Load::Area),
    };
    if load != Load::All && !matches!(positional.first(), Some(&"vorschau" | &"ausfuehren")) {
        return Err("--neu und --tabelle gehören nur zu 'vorschau' und 'ausfuehren'".into());
    }
    if moment.is_some() && !matches!(positional.first(), Some(&"wiederherstellen" | &"probe")) {
        return Err("--zeitpunkt gehört nur zu 'wiederherstellen' und 'probe'".into());
    }
    if [&port, &address, &certificate, &key, &into, &second].iter().any(|o| o.is_some()) && positional.first() != Some(&"starten") {
        return Err("--port, --adresse, --zertifikat, --schluessel, --sicherungen und --zweite-sicherung gehören nur zu 'starten'".into());
    }
    if least_room.is_some() && positional.first() != Some(&"starten") {
        return Err("--frei-mindestens gehört nur zu 'starten'".into());
    }
    if quiet && positional.first() != Some(&"starten") {
        return Err("--ohne-versionshinweis gehört nur zu 'starten'".into());
    }
    if roles.is_some() && !matches!(positional[..], ["nutzer", _, _] | ["mcp", _]) {
        return Err("--rollen gehört nur zu 'nutzer PROJEKT NAME' und 'mcp PROJEKT'".into());
    }
    if renew && !matches!(positional[..], ["nutzer", _, _]) {
        return Err("--neues-passwort gehört nur zu 'nutzer PROJEKT NAME'".into());
    }
    if delete && !is_person && !matches!(positional[..], ["nutzer" | "quelle" | "nachricht" | "anmeldung", _, _] | ["testdaten" | "ueberwachung" | "transport" | "protokoll", _]) {
        return Err("--loeschen gehört nur zu 'nutzer', 'quelle', 'nachricht' und 'anmeldung' mit PROJEKT NAME und zu 'testdaten', 'ueberwachung', 'transport' und 'protokoll' mit PROJEKT".into());
    }
    if (secret || guided) && !matches!(positional[..], ["anmeldung", _]) {
        return Err("--geheimnis und --einrichten gehören nur zu 'anmeldung PROJEKT'".into());
    }
    if secret && guided {
        return Err("--einrichten fragt schon nach dem Geheimnis. Nimm eines von beiden".into());
    }
    if release.is_some() && positional.first() != Some(&"ausliefern") || save.is_some() && !matches!(positional.first(), Some(&"freigabe" | &"protokoll" | &"person")) {
        return Err("--freigabe gehört nur zu 'ausliefern' und --datei nur zu 'freigabe' und 'protokoll'".into());
    }
    if (own || [&releasers, &only, &emergency, &reason_given].iter().any(|o| o.is_some())) && !matches!(positional[..], ["transport", _]) {
        return Err("--freigeber, --auch-eigene, --nur-freigegeben, --notfall und --grund gehören nur zu 'transport PROJEKT'".into());
    }
    let asks_server = matches!(positional[..], ["ausliefern" | "hochladen" | "freigabe", ..] | ["testdaten", _, _]) || is_person;
    if !deliveries.is_empty() && positional.first() != Some(&"ausliefern") {
        return Err("--lieferung gehört nur zu 'ausliefern'".into());
    }
    if (login.is_some() || agreed.is_some()) && !asks_server {
        return Err("--nutzer und --ja gehören nur zu 'ausliefern', 'freigabe', 'hochladen' und 'testdaten' mit der Adresse eines Servers".into());
    }
    if authority.is_some() && !connects && !asks_server && forward_to.is_none() {
        return Err("--ca gehört nur zu 'ausliefern', 'freigabe', 'hochladen', 'testdaten', zu 'quelle' und 'nachricht' mit einer ADRESSE und zu 'protokoll' mit --weitergeben".into());
    }
    // The others only read files that are no secrets.
    let folders = match positional[..] {
        [] | ["pruefen" | "ausliefern" | "hochladen" | "freigabe", ..] => &[][..],
        ["sichern" | "wiederherstellen" | "probe", ..] => &positional[1..],
        _ => &positional[1..positional.len().min(2)],
    };
    folders.iter().map(Path::new).chain(data.as_deref().map(Path::new)).try_for_each(refuse_foreign)?;
    match positional[..] {
        [] => say(out, USAGE),
        ["vorschlag", project, table] if source.is_some() => {
            propose_table(Path::new(project), table, source.unwrap_or_default(), &Wish { name, sheet, area: area.as_deref(), planning }, logged, out)
        }
        ["quelle", project] => {
            let all = Sources::of(Path::new(project)).read()?;
            if all.is_empty() {
                return say(out, "Auf diesem Rechner ist keine Datenbank als Quelle eingerichtet");
            }
            for (name, a) in all {
                say(out, &format!("{name}: {}", a.shown()))?;
            }
            Ok(())
        }
        ["quelle", project, name] if delete => {
            let_go_of_log(Path::new(project), name, out)?;
            Sources::of(&existing(Path::new(project))?).change(&user(), |all| all.remove(name).map(|_| ()).ok_or(format!("die Quelle '{name}' gibt es nicht")))?;
            say(out, &format!("'{name}' ist gelöscht. Geladene Daten bleiben"))
        }
        ["quelle", project, name] => {
            let mut links = Links::of(Path::new(project));
            if is_cloud(&links.access(name)?.address) {
                let (all, complete) = links.cloud(name)?.overview()?;
                if all.is_empty() {
                    say(out, "Dort liegen keine Dateien")?;
                }
                for (pattern, count, bytes) in all {
                    say(out, &format!("{pattern}: {}, {}", if count == 1 { "eine Datei".into() } else { format!("{count} Dateien") }, crate::upload::show_size(bytes)))?;
                }
                return if complete { Ok(()) } else { say(out, "Es gibt noch mehr, gezeigt ist nur, was unter den ersten 100.000 Dateien ist") };
            }
            if is_stream(&links.access(name)?.address) {
                for (topic, count) in links.stream(name)?.topics()? {
                    say(out, &count.map_or(topic.clone(), |n| format!("{topic}: etwa {n} Nachrichten")))?;
                }
                return Ok(());
            }
            for (table, rows) in links.get(name)?.tables()? {
                say(out, &rows.map_or(table.clone(), |n| format!("{table}: etwa {n} Zeilen")))?;
            }
            Ok(())
        }
        ["quelle", project, name, address] => {
            let access = Access { address: address.into(), password: None, trust: trust(authority, open_line)?, sign, sends };
            add_source(Path::new(project), name, access, out)
        }
        ["nachricht", project] => {
            let all = Ways::of(Path::new(project)).read()?;
            if all.is_empty() {
                return say(out, "Niemand erfährt auf diesem Rechner von selbst, wenn Daten nicht wie geplant laden oder etwas ausfällt");
            }
            all.iter().try_for_each(|(name, w)| say(out, &format!("{name}: {}", w.show())))
        }
        ["nachricht", project, name] if delete => {
            Ways::of(&existing(Path::new(project))?).change(&user(), |all| all.remove(name).map(|_| ()).ok_or(format!("'{name}' gibt es nicht")))?;
            say(out, &format!("'{name}' ist gelöscht"))
        }
        ["nachricht", project, name] => {
            let all = Ways::of(Path::new(project)).read()?;
            let way = all.get(name).ok_or_else(|| format!("'{name}' gibt es nicht{}", hint(name, all.keys().map(String::as_str))))?;
            if !trial {
                return say(out, &format!("{name}: {}", way.show()));
            }
            way.send(&notify::trial(&notify::title(Path::new(project))))?;
            say(out, "Die Probe ist abgeschickt. Sieh nach, ob sie angekommen ist")
        }
        ["nachricht", project, name, address] => {
            if !is_name(name) {
                return Err(format!("'{name}' geht nicht als Name: nur Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe"));
            }
            let way = if address == "teams" {
                if to.is_some() || from.is_some() || authority.is_some() || open_line {
                    return Err("zu 'teams' gehören keine weiteren Angaben".into());
                }
                let url = ask_secret("Adresse des Webhooks: ")?.trim().to_string();
                check_webhook(&url)?;
                post::Way::Teams(url)
            } else {
                let to: Vec<String> = to.unwrap_or_default().split(',').map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
                let mut mail = Mail { address: address.into(), password: None, from: String::new(), to, trust: trust(authority, open_line)? };
                let user = address.split_once("://").and_then(|(_, r)| r.rsplit_once('@')).map(|(u, _)| u.to_string());
                mail.from = from.or(user.filter(|u| u.contains('@'))).ok_or("es fehlt, von wem die Mail kommt: --von NAME@FIRMA.DE")?;
                mail.check()?;
                if mail.has_user()? {
                    mail.password = Some(ask_password(name)?);
                }
                post::Way::Mail(mail)
            };
            let shown = way.show();
            Ways::of(&existing(Path::new(project))?).change(&user(), |all| {
                all.insert(name.into(), way);
                Ok(())
            })?;
            say(out, &format!("'{name}' ist eingerichtet: {shown}. Das steht nur auf diesem Rechner, in zugang/{}.\nProbe schicken: jssdb app nachricht {project} {name} --testen", notify::FILE))
        }
        ["ueberwachung", project] => {
            let secret = Secret::of(&existing(Path::new(project))?);
            match (delete, anew) {
                (true, true) => Err("nimm entweder --neu oder --loeschen".into()),
                (true, _) => {
                    secret.delete(&user())?;
                    say(out, "Das Geheimnis ist gelöscht. Die Messwerte sieht nur noch, wer sich anmeldet und laden darf")
                }
                (_, true) => {
                    let new = secret.renew(&user())?;
                    say(out, &format!("Geheimnis: {new}\nEs wird nur jetzt gezeigt und gilt sofort, ein früheres nicht mehr. Die Überwachung schickt es mit: Authorization: Bearer GEHEIMNIS"))
                }
                _ if secret.exists()? => say(out, "Es gibt ein Geheimnis für die Messwerte unter /metrics. Ein neues macht --neu"),
                _ => say(out, "Es gibt kein Geheimnis für die Messwerte unter /metrics. Eines macht --neu"),
            }
        }
        ["vorschlag", project, csv] => propose(Path::new(project), Path::new(csv), &Wish { name, sheet, area: area.as_deref(), planning }, out),
        ["anleitung", project] => {
            let root = Path::new(project);
            if !root.is_dir() {
                return Err(format!("den Ordner {project} gibt es nicht"));
            }
            write_all(&SKILLS.map(|(file, text)| (root.join(file), text.as_bytes())))?;
            say(out, &format!("Geschrieben: {}\nAICA fragt einmal je Anleitung, ob sie gelten soll.", SKILLS.map(|s| s.0).join(", ")))?;
            // It may name servers of others too.
            if root.join(ACCESS.0).exists() {
                return Ok(());
            }
            write_all(&[(root.join(ACCESS.0), ACCESS.1.as_bytes())])?;
            say(out, &format!("Geschrieben: {}\nDamit lässt sich in AICA der lesende Zugang zum Modell übernehmen.", ACCESS.0))
        }
        ["mcp", project] => {
            let roles = roles.map_or(Vec::new(), |r| role_names(&r));
            Assistant::new(Path::new(project), Some(&database(project)), roles)?.serve(std::io::stdin().lock(), out)
        }
        ["pruefen", project] => {
            let p = checked(project)?;
            let raw = p.tables.values().filter(|t| t.kind == crate::model::Kind::Raw).count();
            say(out, &format!(
                "In Ordnung: {} Merkmale, {} Rohdaten, {} Tabellen, {} Sichten, {} Berichte, {} Übersichten, {} Planungen",
                p.traits.len(), raw, p.tables.len() - raw, p.views.len(), p.reports.len(), p.overviews.len(), p.plannings.len()))?;
            hints(&p).iter().try_for_each(|h| say(out, h))?;
            crate::unused::not_shown(&p).map_or(Ok(()), |s| say(out, &s))
        }
        // Both also help to correct a model with mistakes.
        ["katalog", project] => {
            let p = read_loosely(Path::new(project), out)?;
            say(out, crate::catalog::parts(&p).trim_start())
        }
        ["suche", project, ref words @ ..] if !words.is_empty() => {
            let p = read_loosely(Path::new(project), out)?;
            let words: Vec<String> = words.iter().flat_map(|w| crate::need::words(w)).collect();
            say(out, crate::need::search(&p, &words, true).trim_end())
        }
        ["verwendung", project, name] => {
            let p = read_loosely(Path::new(project), out)?;
            say(out, crate::uses::report(&p, name)?.trim_end())
        }
        ["vorschau", project] => {
            let p = checked(project)?;
            known_area(&p, load)?;
            let dir = database(project);
            // Opening a database would create it.
            let db = if dir.is_dir() { open(&dir)?.database().clone() } else { Database::default() };
            show(&preview(&p, &db, load)?, out)?;
            if let Some(text) = since_last_run(&p).filter(|t| !t.is_empty()) {
                say(out, &format!("\n{text}"))?;
            }
            say(out, "Das ist nur eine Vorschau, es wurde nichts geändert.")
        }
        ["ausfuehren", project] => {
            let files = model_files(Path::new(project));
            let p = checked(project)?;
            known_area(&p, load)?;
            let mut s = open(&database(project))?;
            let user = user();
            let run = Run { begin: now(), reason: &reason("Befehl", load), user: &user, progress: &Progress::default() };
            if let Err(e) = finish_deletion(&p, &database(project), &mut s, &user) {
                // Nobody looks at what a schedule answers.
                let _ = run.failed(&e, &mut s);
                return Err(e);
            }
            run.alone(&p, &mut s, load, &mut |changes| {
                // Whoever closed the output still wants the run.
                let _ = show(changes, out);
            })?;
            if let Err(e) = protocol::model(Path::new(project), &files, &user, "Befehl") {
                say(out, &format!("Achtung: Das Protokoll ließ sich nicht schreiben: {e}"))?;
            }
            say(out, "Gespeichert.")
        }
        ["bericht", project, name] => {
            let p = checked(project)?;
            let dir = database(project);
            if !dir.is_dir() {
                return Err(format!("es gibt noch keine Daten. Zuerst: jssdb app ausfuehren {project}"));
            }
            let day = on_day.as_deref().map(|d| parse_date(d).ok_or_else(|| format!("'{d}' ist kein Tag wie 2027-01-31"))).transpose()?;
            say(out, as_text(&p, name, day, &Reach::All, open(&dir)?.database())?.trim_end())
        }
        ["prognose", project, name] => {
            let p = checked(project)?;
            let store = open(&existing(&database(project))?)?;
            let actual = actual(&p, name, store.database())?;
            let of = Foreseen { p: &p, name, actual: &actual, db: store.database() };
            say(out, outlook::as_text(&of, until.as_deref(), &Reach::All)?.trim_end())
        }
        ["laeufe", project] => show_runs(&checked(project)?, open(&existing(&database(project))?)?.database(), None, out),
        ["laeufe", project, name] => show_runs(&checked(project)?, open(&existing(&database(project))?)?.database(), Some(name), out),
        ["protokoll", project] if forward_to.is_some() || delete || trial => {
            let root = existing(Path::new(project))?;
            if delete {
                Goal::set(&root, &user(), None)?;
                return say(out, "Das Protokoll geht an kein anderes System mehr. Was dort schon ist, bleibt dort");
            }
            let Some(address) = forward_to else {
                let goal = Goal::read(&root)?.ok_or("das Protokoll geht an kein anderes System. Einrichten: --weitergeben syslog+tls://SERVER:PORT")?;
                goal.trial(&root)?;
                return say(out, &format!("Die Probe ist bei {} angekommen", goal.address));
            };
            let goal = Goal::new(&address, trust(authority, open_line)?)?;
            goal.trial(&root)?;
            Goal::set(&root, &user(), Some(&goal))?;
            say(out, &format!("Eine Probe ist angekommen. Solange die Plattform läuft, geht ab jetzt jede Zeile des Protokolls an {address}, zuerst alle bisherigen.\n\
                Ob hier jemand etwas geändert hat, zeigt später: jssdb app protokoll {project} --pruefen DATEI_VON_DORT"))
        }
        ["protokoll", project] if stay.is_some() => {
            let days = stay.as_ref().and_then(|d| d.parse().ok()).ok_or("--behalten braucht eine Zahl von Tagen")?;
            let gone = protocol::set_stay(&existing(Path::new(project))?, &user(), days)?;
            say(out, &format!("Anmeldungen und Exporte bleiben jetzt {days} Tage im Protokoll. Gelöschte ältere Zeilen: {gone}"))
        }
        ["protokoll", project, ref copy @ ..] if verify && copy.len() < 2 => {
            let root = existing(Path::new(project))?;
            let dir = database(project);
            let store = if dir.is_dir() { open(&dir).ok() } else { None };
            let copy = copy.first().map(|f| fs::read(f).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{f}: {e}"))).transpose()?;
            let (said, good) = crate::forward::check(&root, store.as_ref().map(Store::database), copy.as_deref())?;
            if good { say(out, &said) } else { Err(said) }
        }
        ["protokoll", project] if save.is_some() => {
            let file = PathBuf::from(save.unwrap_or_default());
            let root = existing(Path::new(project))?;
            let dir = database(project);
            let store = if dir.is_dir() { Some(open(&dir)?) } else { None };
            let text = crate::forward::all(&root, store.as_ref().map(Store::database))?;
            let mut f = crate::users::create_private(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            f.write_all(text.as_bytes()).map_err(|e| format!("{}: {e}", file.display()))?;
            say(out, &format!("{}: {} Zeilen. Sie nennen Personen und was sie getan haben", file.display(), text.lines().count()))
        }
        ["protokoll", project] => {
            if visits {
                let (lines, _) = protocol::lines(&existing(Path::new(project))?, None, i64::MAX, protocol::ACCESS, u32::MAX as usize)?;
                for l in lines.iter().rev() {
                    say(out, &format!("{}  {}: {}", show_time(l.time), if l.user.is_empty() { "-" } else { &l.user }, l.text.trim_end().replace('\n', "\n    ")))?;
                }
                return Ok(());
            }
            let dir = database(project);
            // While the platform runs, it has the database.
            let store = if dir.is_dir() { open(&dir) } else { Err("es gibt noch keine Daten".into()) };
            let (lines, _) = protocol::lines(Path::new(project), store.as_ref().ok().map(Store::database), i64::MAX, "", u32::MAX as usize)?;
            for l in lines.iter().rev() {
                say(out, &format!("{}  {}  {}: {}", show_time(l.time), l.kind, l.user, l.text.trim_end().replace('\n', "\n    ")))?;
            }
            store.map_or_else(|e| say(out, &format!("Läufe und Planungen fehlen hier: {e}. Auf der Seite stehen sie unter 'Protokoll'")), |_| Ok(()))
        }
        ["person", project, ref who @ ..] => {
            if delete && save.is_some() {
                return Err("--datei und --loeschen gehen nicht zusammen. Hol zuerst die Auskunft".into());
            }
            if save.is_some() && who.is_empty() || delete && who.is_empty() {
                return Err("es fehlt, um wen es geht, etwa kunde=4711 \"Erika Muster\"".into());
            }
            let text = match who.split_first() {
                Some((url, who)) if url.starts_with("https://") || url.starts_with("http://") => {
                    let login = login.ok_or("es fehlt --nutzer NAME, jemand mit der Rolle 'alles' auf dem Server")?;
                    let mut client = crate::ship::Client::new(url, authority.as_deref().map(Path::new))?;
                    let what = if who.is_empty() { "liste" } else if delete { "loeschen" } else if save.is_some() { "auskunft" } else { "zeigen" };
                    let mut values = vec![("tun", what)];
                    values.extend(who.iter().map(|w| ("wer", *w)));
                    values.extend(empty.iter().map(|e| ("leeren", e.as_str())));
                    values.extend(keep_sums.then_some(("summen", "ja")));
                    values.extend(agreed.as_deref().map(|a| ("zustimmung", a)));
                    client.person(&login, &ask_password(&login)?, &values)?
                }
                _ => about_person(project, &database(project), who, delete.then_some((keep_sums, &empty[..], agreed.as_deref())), save.is_some())?,
            };
            let Some(file) = save.map(PathBuf::from) else { return say(out, text.trim_end()) };
            let v = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let bytes = crate::person::workbook(&v)?;
            let mut f = crate::users::create_private(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            f.write_all(&bytes).map_err(|e| format!("{}: {e}", file.display()))?;
            say(out, &format!("{}Alles davon steht in {}", v["text"].as_str().unwrap_or(""), file.display()))
        }
        ["nutzer", project] => {
            let Some(users) = Users::of(Path::new(project)).read()? else {
                return say(out, "Es gibt keine Nutzer. Wer diesen Rechner benutzt, darf alles");
            };
            for (name, u) in &users {
                say(out, &format!("{name}: {}", u.roles.join(", ")))?;
            }
            Ok(())
        }
        ["nutzer", project, name] => change_user(project, name, roles, renew, delete, out),
        ["einrichten", project] => {
            let all = setup::missing(&read(&existing(Path::new(project))?)?)?;
            if all.is_empty() {
                return say(out, "Es fehlt nichts: Alles, was das Modell und das Protokoll nennen, ist auf diesem Rechner eingerichtet");
            }
            say_missing(&all, out)
        }
        ["anmeldung", project] if guided => set_up_company(project, input, out),
        ["anmeldung", project] => company_login(project, secret, out),
        ["anmeldung", project, name] => {
            let (c, _) = company(project)?;
            if delete {
                c.forget(&user(), name)?;
                return say(out, &format!("Der Name '{name}' ist frei. Er gehört der nächsten Person, die sich damit anmeldet, auch mit allem, was unter ihm geplant wurde"));
            }
            let Way::Directory(directory) = &c.way else {
                let known = c.people()?.remove(name).ok_or(format!("'{name}' hat sich noch nicht angemeldet. Vorher sagt der Anbieter nichts über jemanden"))?;
                return say(out, &format!("Rollen bei der letzten Anmeldung oder Prüfung: {}", if known.roles.is_empty() { "keine".into() } else { known.roles.join(", ") }));
            };
            let found = directory.describe(&c, name).map_err(why)?;
            let list = |all: &[String]| if all.is_empty() { "keine".to_string() } else { all.join(", ") };
            say(out, &format!("Name hier: {}\nGruppen aus zugang/{}: {}\nRollen: {}", found.name, company::FILE, list(&found.groups), list(&c.roles(&found.groups))))
        }
        ["ausliefern", project, url] => {
            checked(project)?;
            let root = Path::new(project);
            let deliveries = deliveries.iter().map(|d| in_project(root, d)).collect::<Result<Vec<_>, _>>()?;
            let release = release.map(|f: String| std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))).transpose()?;
            let mut client = ship::Client::new(url, authority.as_deref().map(Path::new))?.with_release(release);
            let (version, files) = (ship::version(root)?, ship::files(root)?);
            let login = login.ok_or("es fehlt --nutzer NAME, jemand mit der Rolle 'alles' auf dem Server")?;
            let password = ask_password(&login)?;
            say(out, client.ship(root, (&login, &password), &version, (&files, area.as_deref()), agreed.as_deref(), &deliveries)?.trim_end())
        }
        ["freigabe", url] => {
            let mut client = ship::Client::new(url, authority.as_deref().map(Path::new))?;
            let login = login.ok_or("es fehlt --nutzer NAME, jemand, der auf dem Server freigeben darf oder die Rolle 'alles' hat")?;
            let (text, file) = client.release((&login, &ask_password(&login)?), area.as_deref(), agreed.as_deref())?;
            say(out, &text)?;
            match (file, save) {
                (Some((_, content)), Some(to)) => {
                    std::fs::write(&to, content).map_err(|e| format!("{to}: {e}"))?;
                    say(out, &format!("Gespeichert: {to}. Auf den nächsten Server kommt der Stand mit: jssdb app ausliefern PROJEKT https://SERVER --nutzer NAME --freigabe {to}"))
                }
                (Some((name, _)), None) => say(out, &format!("Speichern lässt sich die Freigabe mit: --datei {name}")),
                (None, Some(_)) => Err("es gibt noch keine Freigabe zum Speichern".into()),
                (None, None) => Ok(()),
            }
        }
        ["transport", project] => {
            let root = existing(Path::new(project))?;
            let way = Transport::of(&root);
            let who = user();
            let several = [releasers.is_some() || only.is_some(), emergency.is_some(), delete, anew].iter().filter(|o| **o).count() > 1;
            if several || own && releasers.is_none() || emergency.is_some() != reason_given.is_some() {
                return Err("so passen die Angaben nicht zusammen: --auch-eigene gehört zu --freigeber, --notfall braucht --grund, und --neu, --loeschen und --notfall stehen je allein".into());
            }
            if let Some(names) = &releasers {
                let key = way.set_releasers(&who, names, own)?;
                say(out, &format!("Eingerichtet. Damit der nächste Server nur annimmt, was hier freigegeben ist, dort einmal:\n  jssdb app transport PROJEKT --nur-freigegeben {key}"))?;
                let known = Users::of(&root).read()?.unwrap_or_default();
                for n in names.split(',').filter_map(user_name).filter(|n| !known.contains_key(n)) {
                    say(out, &format!("Achtung: Den Nutzer '{n}' gibt es hier nicht. Das ist nur richtig, wenn er sich mit dem Firmenkonto anmeldet"))?;
                }
            }
            if let Some(key) = &only {
                way.set_only(&who, key)?;
                say(out, "Eingerichtet. Hierher kommen nur noch Stände mit Freigabe")?;
            }
            if let (Some(state), Some(reason)) = (&emergency, &reason_given) {
                let until = way.allow(&who, state, reason)?;
                return say(out, &format!("Dieser eine Stand darf bis {until} ohne Freigabe ausgeliefert werden. Das steht im Protokoll. Liefere ihn danach auch auf den Server davor aus"));
            }
            if delete {
                way.clear(&who)?;
                return say(out, "Der Transportweg ist abgeschaltet. Wer ausliefern darf, liefert wieder direkt hierher aus");
            }
            if anew {
                let key = way.new_key(&who)?;
                return say(out, &format!("Neuer Schlüssel. Bis der nächste Server ihn kennt, nimmt er keine neuen Freigaben von hier an. Dort einmal:\n  jssdb app transport PROJEKT --nur-freigegeben {key}"));
            }
            if releasers.is_some() || only.is_some() { Ok(()) } else { say(out, &way.show(&ship::files(&root)?)?) }
        }
        ["hochladen", url, table, file] => {
            let mut client = ship::Client::new(url, authority.as_deref().map(Path::new))?;
            let login = login.ok_or("es fehlt --nutzer NAME, jemand mit dem Recht 'hochladen' für die Tabelle oder der Rolle 'alles' auf dem Server")?;
            say(out, client.deliver((&login, &ask_password(&login)?), table, Path::new(file), agreed.as_deref())?.trim_end())
        }
        ["testdaten", project] => {
            let mut store = open(&existing(&database(project))?)?;
            if delete {
                let gone = tests::remove(&mut store)?;
                if gone.is_empty() {
                    return say(out, "Hier sind keine Testdaten");
                }
                return say(out, &format!("Gelöscht: {}. Der nächste Lauf lädt wieder aus den eigenen Quellen: jssdb app ausfuehren {project}", gone.into_iter().collect::<Vec<_>>().join(", ")));
            }
            crate::build::load_own(store.database())?;
            let all = tests::read(store.database());
            if all.is_empty() {
                return say(out, "Hier sind keine Testdaten");
            }
            all.iter().try_for_each(|(name, server, time)| say(out, &format!("{name}: Testdaten von {server}, geholt {}", show_time(*time))))
        }
        ["testdaten", project, url] => fetch_tests(project, url, &database(project), (login, authority, agreed), out),
        ["sichern", project, into] => {
            let dir = existing(&database(project))?;
            let made = back_up(Path::new(project), open(&dir)?.database(), Path::new(into))?;
            say(out, &format!("Gesichert und geprüft: {}", made.display()))
        }
        ["staende"] => Err("Es fehlt der Ordner der Sicherung: jssdb app staende SICHERUNG. Er heißt ORDNER/PROJEKT-laufend".into()),
        ["staende", from] => {
            let from = Path::new(from);
            if !points::is_series(from) {
                return Err(if from.join("datenbank").is_dir() { format!("{} ist die Sicherung eines einzigen Zeitpunkts", from.display()) } else { no_backup(from) });
            }
            let all = points::list(from)?;
            for (time, size) in &all {
                say(out, &format!("{}  {}", show_time(*time), size.map_or("beschädigt".into(), crate::upload::show_size)))?;
            }
            say(out, &format!("{} Stände. Jeder gilt, bis der nächste kommt. Hat sich nichts geändert, entsteht kein neuer", all.len()))
        }
        ["probe", from, room] => rehearse(Path::new(from), moment.as_deref(), Path::new(room), out),
        ["wiederherstellen", from, to] => {
            let state = restore(Path::new(from), moment.as_deref(), Path::new(to), &user())?;
            say(out, &format!("Wiederhergestellt und geprüft: {to}, {state}"))?;
            // A model with mistakes is restored too, and then only they matter.
            match read(Path::new(to)).and_then(|p| setup::missing(&p)) {
                Ok(all) if all.is_empty() => {}
                Ok(all) => say_missing(&all, out)?,
                Err(e) => say(out, &format!("Achtung: Was noch einzurichten ist, ließ sich nicht feststellen: {e}"))?,
            }
            let next = if in_package() && !to.contains('/') { "jssdb-server projekt" } else { "jssdb app starten" };
            say(out, &format!("Weiter mit: {next} {to}"))
        }
        ["starten", project] => {
            if ship::whole(Path::new(project)).is_err() {
                // Fails while a server has the database, which may be replacing the files right now.
                let _alone = open(&existing(&database(project))?)?;
                ship::undo(Path::new(project))?;
            }
            // A new server has only users until somebody ships a model to it.
            let waits = Users::of(Path::new(project)).read()?.is_some();
            let p = if waits { read(Path::new(project))? } else { checked(project)? };
            let port: u16 = port.map_or(Ok(4080), |p| p.parse().map_err(|_| format!("'{p}' ist kein Port")))?;
            let ip: IpAddr = address.map_or(Ok(Ipv4Addr::LOCALHOST.into()), |a| a.parse().map_err(|_| format!("'{a}' ist keine IP-Adresse")))?;
            let tls = match (certificate, key) {
                (None, None) => None,
                (Some(c), Some(k)) => Some(Tls::read(Path::new(&c), Path::new(&k))?),
                _ => return Err("--zertifikat und --schluessel gehören zusammen".into()),
            };
            let least_room = least_room.as_deref().map(crate::watch::size).transpose()?;
            let mut s = open(&database(project)).inspect_err(|e| {
                // Somebody else may just be using it.
                if !e.ends_with(&jssdb_persist::Error::Locked.to_string()) {
                    notify::cannot_start(Path::new(project), e);
                }
            })?;
            // Each start makes room for the entries to come.
            if is_log_long(&s) {
                s.checkpoint().map_err(|e| e.to_string())?;
            }
            // `serve` checks this too, but only after the message that all is well.
            if !ip.is_loopback() && (tls.is_none() || Users::of(&p.root).read()?.is_none()) {
                return Err(FOR_OTHERS.into());
            }
            let listener = TcpListener::bind((ip, port)).map_err(|e| format!("{ip}, Port {port}: {e}"))?;
            let at = listener.local_addr().map_err(|e| e.to_string())?;
            say(out, &format!("Läuft auf {}://{at} bis Strg+C", if tls.is_some() { "https" } else { "http" }))?;
            if p.tables.is_empty() {
                say(out, "Hier ist noch kein Modell. Es kommt mit: jssdb app ausliefern")?;
            }
            out.flush().map_err(|e| e.to_string())?;
            if !quiet {
                keep_asking();
            }
            serve(&listener, p, s, Options { data: Some(database(project)), tls, backups: into.map(PathBuf::from), second_backup: second.map(PathBuf::from), least_room }).map_err(|e| e.to_string())
        }
        _ => Err(format!("so geht der Befehl nicht\n\n{USAGE}")),
    }
}

fn say(out: &mut dyn Write, text: &str) -> Done {
    writeln!(out, "{text}").map_err(|e| e.to_string())
}

/// Opening would create a database that is not there.
fn existing(dir: &Path) -> Result<PathBuf, String> {
    if dir.is_dir() { Ok(dir.into()) } else { Err(format!("{} gibt es nicht", dir.display())) }
}

pub fn open(dir: &Path) -> Result<Store, String> {
    let store = Store::open(dir).map_err(|e| format!("Datenbank {}: {e}", dir.display()))?;
    // Tools that go back to an earlier state of a project, such as the undo of AICA, leave out what
    // Git ignores. Otherwise they would take entries out of the database, or damage it.
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n").inspect_err(|_| drop(std::fs::remove_file(&ignore))).map_err(|e| format!("{}: {e}", ignore.display()))?;
    }
    Ok(store)
}

pub fn read(project: &Path) -> Result<Project, String> {
    ship::whole(project)?;
    let (p, problems) = Project::read(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let problems = check(&p, problems);
    if problems.is_empty() {
        return Ok(p);
    }
    let lines: Vec<_> = problems.iter().map(ToString::to_string).collect();
    Err(format!("{} Fehler im Modell\n{}", lines.len(), lines.join("\n")))
}

/// Read a model even if it has mistakes, and say so.
fn read_loosely(project: &Path, out: &mut dyn Write) -> Result<Project, String> {
    ship::whole(project)?;
    let (p, problems) = Project::read(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let problems = check(&p, problems).len();
    if problems > 0 {
        say(out, &format!("Achtung: Das Modell hat {problems} Fehler, deshalb kann hier etwas fehlen. Sie zeigt: jssdb app pruefen {}\n", project.display()))?;
    }
    Ok(p)
}

fn checked(project: &str) -> Result<Project, String> {
    let p = read(Path::new(project))?;
    if p.tables.is_empty() {
        return Err(format!("in {project} gibt es noch kein Modell. Einen Anfang macht: jssdb app vorschlag {project} DATEI.csv"));
    }
    Ok(p)
}

pub fn show(changes: &[Change], out: &mut dyn Write) -> Done {
    for c in changes {
        let before = c.before.map_or("neu".into(), |b| format!("vorher {b}"));
        say(out, &format!("{}: {} Zeilen ({before}), {}", c.table, c.after, c.note))?;
        for w in &c.warnings {
            say(out, &format!("  Achtung: {w}"))?;
        }
    }
    Ok(())
}

/// How many runs and set-aside rows are shown.
const SHOWN: usize = 20;

/// The last runs with what they did to each table, or to one, and how fresh the tables are.
fn show_runs(p: &Project, db: &Database, only: Option<&str>, out: &mut dyn Write) -> Done {
    crate::build::load_own(db)?;
    if let Some(n) = only.filter(|n| !p.tables.contains_key(*n)) {
        return Err(format!("die Tabelle '{n}' gibt es im Modell nicht"));
    }
    let steps: Vec<_> = steps(db).into_iter().filter(|s| only.is_none_or(|n| n == s.table)).collect();
    let runs: Vec<_> = past(db).filter(|r| only.is_none() || steps.iter().any(|s| s.run == r.begin)).take(SHOWN).collect();
    say(out, "Läufe, der letzte zuerst:")?;
    if runs.is_empty() {
        say(out, "  noch keiner")?;
    }
    let indented = |text: &str, by: usize| text.replace('\n', &format!("\n{}", " ".repeat(by)));
    for r in &runs {
        // Runs for new rows share a line, so its length is no duration.
        let took = if r.reason == crate::runs::QUICK { format!("bis {}", show_time(r.end)) } else { show_millis((r.end - r.begin) / 1000) };
        say(out, &format!("  {}  {} ({}): {}, {took}", show_time(r.begin), r.reason, r.user, r.result))?;
        let own: Vec<_> = steps.iter().filter(|s| s.run == r.begin).collect();
        for s in &own {
            let from = if s.work.from.is_empty() { String::new() } else { format!(" aus {}", s.work.from) };
            say(out, &format!("    {}{from}: {}, {}", s.table, s.counts(), show_millis(s.work.millis)))?;
            say(out, &format!("      {}", indented(&s.message, 6)))?;
        }
        // The step says it already.
        if own.is_empty() && !r.message.is_empty() {
            say(out, &format!("    {}", indented(&r.message, 4)))?;
        }
    }
    say(out, "Stand der Tabellen:")?;
    for f in fresh(p, db)?.iter().filter(|f| only.is_none_or(|n| n == f.table)) {
        let from = if f.from.is_empty() { String::new() } else { format!(" aus {}", f.from) };
        let mut line = format!("  {}{from}: {} Zeilen", f.table, f.rows);
        if let Some(s) = &f.changed {
            line += &format!(", zuletzt geändert {}", show_time(s.end()));
        }
        if let Some((column, value)) = &f.reached {
            line += &format!(", {column} bis {value}");
        }
        if let Some(limit) = &f.too_old {
            line += &format!(", zu alt (höchstens {limit})");
        }
        if f.aside > 0 {
            line += &format!(", {} aussortiert", f.aside);
        }
        if let Some(s) = &f.failed {
            line += &format!(", Fehler seit {}: {}", show_time(s.work.begin), indented(&s.message, 4));
        }
        say(out, &line)?;
    }
    let Some(name) = only else { return Ok(()) };
    let (rows, all) = set_aside(name, SHOWN, db);
    if all > 0 {
        say(out, &format!("Aussortiert, {} von {all}:", rows.len()))?;
    }
    for [delivery, line, column, value, why] in rows {
        say(out, &format!("  Lieferung {delivery}, Zeile {line}, {column}: '{value}': {why}"))?;
    }
    Ok(())
}

fn role_names(list: &str) -> Vec<String> {
    list.split(',').map(|r| r.trim().to_string()).collect()
}

fn company(project: &str) -> Result<(Company, Project), String> {
    let p = read(&existing(Path::new(project))?)?;
    let c = Company::read(Path::new(project))?.ok_or(format!(
        "die Anmeldung mit dem Firmenkonto ist nicht eingerichtet. Fragen dazu stellt: jssdb app anmeldung {project} --einrichten"))?;
    Ok((c, p))
}

fn why(e: company::Failed) -> String {
    let (company::Failed::Refused(m) | company::Failed::Unknown(m) | company::Failed::Down(m)) = e;
    m
}

/// Whether signing in with the account of the company works, and who has done so.
fn company_login(project: &str, new: bool, out: &mut dyn Write) -> Done {
    let (c, p) = company(project)?;
    let secret = if new { ask_company(&c)? } else { c.secret()? };
    let missing = check_company(&c, &secret)?;
    if new {
        c.keep_secret(&user(), &secret)?;
    }
    tell_company(&c, &p, &missing, out)?;
    company::prepare(Path::new(project), &user())
}

/// Whether the directory or provider answers and accepts the secret, and which groups it does not have.
fn check_company(c: &Company, secret: &str) -> Result<Vec<String>, String> {
    match &c.way {
        Way::Directory(d) => d.check(c, secret),
        Way::OpenId(o) => o.check(secret).map(|()| Vec::new()),
    }.map_err(why)
}

/// Ask for everything, try it, and only then write it down.
fn set_up_company(project: &str, input: &mut dyn BufRead, out: &mut dyn Write) -> Done {
    let root = &existing(Path::new(project))?;
    let p = read(root)?;
    let file = root.join("zugang").join(company::FILE);
    if file.exists() {
        return Err(format!("{} gibt es schon. Ändere die Datei selbst, und prüfe sie mit: jssdb app anmeldung {project}", file.display()));
    }
    if !company::has_administrator(&Users::of(root).read()?.unwrap_or_default()) {
        return Err(format!("zuerst braucht es einen lokalen Nutzer, der auch dann hineinkommt, wenn der Anbieter nicht antwortet: jssdb app nutzer {project} notfall --rollen {EVERYTHING}"));
    }
    let mut asker = setup::Asker::new(input, out);
    let (answers, c, tried) = loop {
        let mut answers = setup::company(&p, &mut asker)?;
        let tried = answers.read(root).and_then(|c| {
            let secret = ask_company(&c)?;
            Ok((check_company(&c, &secret).map(|m| (m, secret)), c))
        });
        let (tried, c) = tried.inspect_err(|_| answers.forget(root))?;
        let Err(e) = &tried else { break (answers, c, tried) };
        let next = writeln!(asker.out, "Das hat nicht geklappt: {e}").map_err(|e| e.to_string())
            .and_then(|()| asker.yes("Die Fragen noch einmal durchgehen? Die Eingabetaste übernimmt dann jeweils deine vorige Antwort (ja/nein)", true));
        match next {
            Ok(false) => break (answers, c, tried),
            again => {
                answers.forget(root);
                again?;
                asker.again();
            }
        }
    };
    match tried {
        Ok((missing, secret)) => {
            answers.keep(root)?;
            c.keep_secret(&user(), &secret)?;
            tell_company(&c, &p, &missing, out)?;
            say(out, &format!("Eingerichtet. Die Angaben stehen in {}, das Geheimnis daneben, und dieses kommt weder in Git noch in Sicherungen", file.display()))?;
        }
        Err(_) => {
            let keep = asker.yes("Die Angaben trotzdem speichern, ohne das Geheimnis? Dann kannst du sie in der Datei berichtigen (ja/nein)", false);
            if !matches!(keep, Ok(true)) {
                answers.forget(root);
                return Err(keep.err().unwrap_or("es ist nichts eingerichtet".into()));
            }
            answers.keep(root)?;
            say(out, &format!("Gespeichert in {}. Danach weiter mit: jssdb app anmeldung {project} --geheimnis", file.display()))?;
        }
    }
    company::prepare(root, &user())
}

fn ask_company(c: &Company) -> Result<String, String> {
    ask_secret(if matches!(c.way, Way::Directory(_)) { "Passwort von dem lesenden Konto: " } else { "Geheimnis der Anwendung beim Anbieter (Client Secret): " })
}

fn say_missing(all: &[String], out: &mut dyn Write) -> Done {
    say(out, "Auf diesem Rechner ist noch einzurichten, denn es steht weder in Git noch in Sicherungen:")?;
    all.iter().try_for_each(|m| say(out, &format!("  {}", if in_package() { m.replace("\n    jssdb app ", "\n    jssdb-server app ") } else { m.clone() })))
}

/// Whether `jssdb-server app` of the package for Linux runs this, so that the commands to go on with are its own.
fn in_package() -> bool {
    std::env::var_os("JSSDB_SERVER").is_some()
}

fn tell_company(c: &Company, p: &Project, missing: &[String], out: &mut dyn Write) -> Done {
    say(out, &match &c.way {
        Way::Directory(_) => "Das Firmenverzeichnis antwortet, und das lesende Konto stimmt.".to_string(),
        Way::OpenId(o) => format!("Der Anbieter antwortet und lehnt das Geheimnis nicht ab. Bei ihm muss als Umleitung eingetragen sein: {}{}", o.page, crate::openid::BACK),
    })?;
    if let Way::OpenId(o) = &c.way && o.refuses_return() {
        say(out, "  Achtung: Der Anbieter lehnt diese Umleitung ab. Trage sie bei ihm genau so ein, sonst kommt niemand hinein")?;
    }
    for (group, roles) in &c.groups {
        say(out, &format!("  {group}: {}", roles.join(", ")))?;
        if missing.contains(group) {
            say(out, "    Achtung: Diese Gruppe gibt es im Verzeichnis nicht")?;
        }
        if let Err(e) = p.known_roles(roles) {
            say(out, &format!("    Achtung: {e}"))?;
        }
    }
    let people = c.people()?;
    if !people.is_empty() {
        say(out, "Angemeldet haben sich bisher, mit den Rollen vom letzten Mal:")?;
    }
    for (name, k) in people {
        say(out, &format!("  {name}: {}", if k.roles.is_empty() { "keine".into() } else { k.roles.join(", ") }))?;
    }
    Ok(())
}

fn change_user(project: &str, name: &str, roles: Option<String>, renew: bool, delete: bool, out: &mut dyn Write) -> Done {
    let p = read(&existing(Path::new(project))?)?;
    let name = user_name(name).ok_or("ein Name besteht aus Buchstaben, Ziffern und . - _ @".to_string())?;
    if delete && (renew || roles.is_some()) {
        return Err("--loeschen geht nur allein".into());
    }
    let roles = roles.map(|r| role_names(&r));
    p.known_roles(roles.as_deref().unwrap_or_default())?;
    let signs_in = Path::new(project).join("zugang").join(company::FILE).exists();
    let password = new_password()?;
    let new = hash(&password)?;
    let (message, told) = Users::of(Path::new(project)).change(&user(), |users| {
        if !users.contains_key(&name) && company::is_taken(Path::new(project), &name)? {
            return Err(format!("unter dem Namen '{name}' meldet sich schon jemand mit dem Firmenkonto an"));
        }
        let mut without = users.clone();
        without.remove(&name);
        let stays = !delete && roles.as_ref().is_none_or(|r| r.iter().any(|r| r == EVERYTHING));
        if signs_in && !stays && company::has_administrator(users) && !company::has_administrator(&without) {
            return Err(format!("'{name}' ist der letzte lokale Nutzer mit der Rolle '{EVERYTHING}'. Ohne ihn kommt niemand mehr hinein, wenn das Firmenverzeichnis nicht antwortet"));
        }
        if delete {
            users.remove(&name).ok_or(format!("den Nutzer '{name}' gibt es nicht"))?;
            return Ok((format!("'{name}' ist gelöscht"), false));
        }
        if let Some(u) = users.get_mut(&name) {
            if roles.is_none() && !renew {
                return Err(format!("den Nutzer '{name}' gibt es schon. Ändern lässt er sich mit --rollen oder --neues-passwort"));
            }
            if let Some(r) = roles {
                u.roles = r;
            }
            if renew {
                u.hash = new;
            }
            return Ok((format!("'{name}' ist geändert, Rollen: {}", u.roles.join(", ")), renew));
        }
        let roles = roles.ok_or(format!("den Nutzer '{name}' gibt es noch nicht. Zum Anlegen fehlt --rollen, etwa --rollen {EVERYTHING}"))?;
        let message = format!("'{name}' ist angelegt, Rollen: {}", roles.join(", "));
        users.insert(name, User { hash: new, roles });
        Ok((message, true))
    })?;
    say(out, &message)?;
    if told {
        say(out, &format!("Passwort: {password}\nEs wird nur jetzt gezeigt und lässt sich auf der Seite ändern."))?;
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

/// The path of a file in the project, as the model writes it. It can be given from there or from here.
fn in_project(root: &Path, file: &str) -> Result<String, String> {
    let wrong = || format!("{file}: diese Datei gibt es im Projekt nicht");
    let full = [root.join(file), PathBuf::from(file)].into_iter().find(|p| p.is_file()).ok_or_else(wrong)?;
    let (full, root) = (full.canonicalize().map_err(|_| wrong())?, root.canonicalize().map_err(|_| wrong())?);
    let parts: Vec<_> = full.strip_prefix(&root).map_err(|_| wrong())?.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    Ok(parts.join("/"))
}

fn ask_password(whose: &str) -> Result<String, String> {
    ask_secret(&format!("Passwort von {whose}: "))
}

/// Whom to believe that they are the server, from the options `--ca` and `--unverschluesselt`.
fn trust(authority: Option<String>, open_line: bool) -> Result<Trust, String> {
    Ok(match (authority, open_line) {
        (Some(_), true) => return Err("--ca und --unverschluesselt widersprechen sich".into()),
        (Some(file), _) => Trust::Authority(fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?),
        (None, true) => Trust::Unencrypted,
        (None, false) => Trust::System,
    })
}

fn finish_deletion(p: &Project, dir: &Path, store: &mut Store, user: &str) -> Done {
    let db = store.database().clone();
    crate::person::finish(p, dir, db, user, &mut || store.checkpoint().map(drop).map_err(|e| e.to_string()))
}

/// Find, hand out or delete what there is about a person, in a project that nobody else works with. To delete: whether to keep
/// the sums, which columns to empty, and the code of the preview.
fn about_person(project: &str, dir: &Path, who: &[&str], delete: Option<(bool, &[String], Option<&str>)>, all: bool) -> Result<String, String> {
    use crate::person;
    let p = checked(project)?;
    if who.is_empty() {
        return person::list(&p);
    }
    let mut asked = person::Asked::parse(&p, who)?;
    let mut store = open(&existing(dir)?).map_err(|e| format!("{e}\nLäuft die Plattform, dann nenne ihre Adresse: jssdb app person {project} http://127.0.0.1:4080 --nutzer NAME ..."))?;
    let user = user();
    let finished = finish_deletion(&p, dir, &mut store, &user);
    let Some((sums, empty, agreed)) = delete else {
        let mut known = person::find(&p, store.database(), &asked)?;
        finished.err().into_iter().for_each(|e| known.warn(e));
        return Ok(if all { known.to_json().to_string() } else { known.show() });
    };
    finished?;
    (asked.sums, asked.empty) = (sums, empty.to_vec());
    let ready = person::prepare(&p, store.database(), &asked, &user)?;
    match agreed {
        None => return Ok(format!("Noch ist nichts geändert.\n{}Das lässt sich nicht zurücknehmen. Zum Löschen denselben Befehl mit: --ja {}", ready.text, ready.print)),
        Some(a) if a != ready.print => return Err("seit der Vorschau haben sich die Daten geändert. Sieh dir die Vorschau noch einmal an".into()),
        Some(_) => {}
    }
    ready.store(&p, &mut store)?;
    finish_deletion(&p, dir, &mut store, &user)?;
    person::done(&p, false)
}

fn ask_secret(prompt: &str) -> Result<String, String> {
    match std::env::var("JSSDB_PASSWORT") {
        Ok(p) => Ok(p),
        Err(_) => rpassword::prompt_password(prompt)
            .map_err(|e| format!("kein Passwort: {e}. Es kann auch in der Umgebungsvariable JSSDB_PASSWORT stehen")),
    }
}

/// Fetch test data from a server, or only show what that would be.
fn fetch_tests(
    project: &str, url: &str, dir: &Path, (login, authority, agreed): (Option<String>, Option<String>, Option<String>), out: &mut dyn Write,
) -> Done {
    let p = checked(project)?;
    let mut client = ship::Client::new(url, authority.as_deref().map(Path::new))?;
    let login = login.ok_or("es fehlt --nutzer NAME, jemand mit der Rolle 'alles' oder einer mit 'testdaten: ja' auf dem Server")?;
    // Whoever cannot store them need not fetch them. Only a preview must not create a database.
    let mut store = if agreed.is_some() || dir.is_dir() { Some(open(dir)?) } else { None };
    let own: Vec<String> = store.as_ref().map_or(Vec::new(), |s| {
        let tests = tests::names(s.database());
        let raw = p.tables.iter().filter(|(n, t)| t.kind == Kind::Raw && !tests.contains(*n));
        raw.filter_map(|(n, _)| s.database().table(n).filter(|t| t.rows() > 0).map(|t| format!("{n} ({} Zeilen)", t.rows()))).collect()
    });
    let answer = client.test_data(&login, &ask_password(&login)?, agreed.as_deref())?;
    let (Some(store), Some(_)) = (&mut store, &agreed) else {
        if !own.is_empty() {
            say(out, &format!("Achtung: Das ersetzt hier geladene Daten, die keine Testdaten sind: {}. Lieferungen, deren Dateien es nicht mehr gibt, wären verloren.", own.join(", ")))?;
        }
        return say(out, answer.trim_end());
    };
    let (tables, notes) = testdata::received(&p, &answer)?;
    if tables.is_empty() {
        return Err("nichts von dem, was der Server hat, gibt es in diesem Modell. Es ist nichts geändert".into());
    }
    let rows: usize = tables.iter().map(|t| t.1.rows()).sum();
    let count = tables.len();
    tests::put(tables, url, store)?;
    say(out, &format!("Geholt: {rows} Zeilen in {count} Tabellen. Sie gelten hier statt der eigenen Quellen."))?;
    notes.iter().try_for_each(|n| say(out, &format!("Hinweis: {n}")))?;
    let user = user();
    let run = Run { begin: now(), reason: "Testdaten", user: &user, progress: &Progress::default() };
    run.alone(&p, store, Load::All, &mut |changes| drop(show(changes, out))).map_err(|e| format!(
        "die Testdaten sind da, aber das Modell lässt sich damit nicht berechnen: {e}\nLiegt es daran, wie ein Feld geschützt ist, dann ändere das in {} und liefere \
         es aus. Danach: jssdb app ausfuehren {project}", crate::model::TestRules::FILE))?;
    say(out, "Gespeichert.")
}

/// Remember a database once it has answered.
fn add_source(project: &Path, name: &str, mut access: Access, out: &mut dyn Write) -> Done {
    let address = access.address.clone();
    let (address, is_rest) = (address.as_str(), address.starts_with(crate::rest::PREFIX));
    if (access.sign.is_some() || access.sends) && !is_rest {
        return Err("--anmeldung und --darf-senden gehören nur zu Adressen, die mit rest: beginnen".into());
    }
    if !is_name(name) {
        return Err(format!("'{name}' geht nicht als Name: nur Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe"));
    }
    check_address(address)?;
    access.password = Some(ask_password(name)?).filter(|p| !p.is_empty());
    if let Some(a) = advice(address) {
        say(out, &a)?;
    }
    if address.starts_with(crate::odata::PREFIX) {
        say(out, crate::odata::ADVICE)?;
    }
    let stream = is_stream(address);
    let cloud = is_cloud(address);
    let found = match stream {
        _ if cloud => Cloud::connect(&access)?.check().map(|()| "Dateien lassen sich auflisten".into())?,
        true => crate::stream::connect(&access, project, name)?.check()?,
        false => format!("{} Tabellen sind lesbar", connect(&access)?.tables()?.len()),
    };
    fs::create_dir_all(project).map_err(|e| format!("{}: {e}", project.display()))?;
    Sources::of(project).change(&user(), |all| {
        all.insert(name.into(), access);
        Ok(())
    })?;
    if is_rest {
        return say(out, &format!(
            "'{name}' ist eingerichtet, {found}. Adresse und Geheimnis stehen nur auf diesem Rechner, in zugang/quellen.yaml.\n\
             Was es dort gibt, sagt die Beschreibung der Schnittstelle. Weiter mit einem Pfad daraus: jssdb app vorschlag {} \"orders?limit=50\" --quelle {name} --name bestellung", project.display()));
    }
    say(out, &format!(
        "'{name}' ist eingerichtet, {found}. Adresse und Passwort stehen nur auf diesem Rechner, in zugang/quellen.yaml.\n\
         Weiter mit: jssdb app quelle {0} {name}\nund dann: jssdb app vorschlag {0} {1} --quelle {name}", project.display(), if cloud { "\"ORDNER/*.csv\"" } else if address.starts_with(crate::odata::PREFIX) { "ENTITAET" } else if stream { "THEMA" } else { "TABELLE" }))
}

/// A source that is forgotten must not go on keeping its log for us. If it cannot be told, it is forgotten all the same.
fn let_go_of_log(project: &Path, name: &str, out: &mut dyn Write) -> Done {
    let Some(access) = Sources::of(project).read()?.remove(name) else { return Ok(()) };
    let place = crate::log::name_there(project, name, true)?;
    // Without a name of our own, no log was ever read.
    if !project.join("zugang").join(crate::log::FILE).exists() {
        return Ok(());
    }
    match crate::log::end(&access, &place) {
        Ok(false) => Ok(()),
        Ok(true) => say(out, "Die Datenbank hebt ihr Log nicht länger für JSSDB auf"),
        Err(e) => say(out, &format!("Achtung: Falls JSSDB Änderungen aus dem Log dieser Datenbank las, hebt sie es weiter auf, bis ihre Platte voll ist. Abmelden ging nicht: {e}. \
            Ein Verwalter der Datenbank führt dort aus: SELECT pg_drop_replication_slot('{place}');")),
    }
}

/// So many rows tell what a table is like.
const SAMPLE: u32 = 10_000;

/// What somebody says about a proposal.
#[derive(Clone)]
struct Wish<'a> {
    name: Option<String>,
    sheet: Option<String>,
    area: Option<&'a str>,
    /// Whether it comes with a planning.
    planning: bool,
}

impl Wish<'_> {
    /// Finish a proposal for `p` before it is written.
    fn grant(&self, p: &Project, s: &mut Suggestion) {
        fn add(s: &mut Suggestion) {
            match s.planning.take() {
                Some(file) => s.files.push(file),
                None => s.questions.push("Eine Planung lässt sich hier nicht von selbst vorschlagen. Was soll geplant werden, und wonach aufgeteilt?".into()),
            }
            if let Some(o) = &mut s.otherwise {
                add(o);
            }
        }
        if self.planning {
            add(s);
        }
        crate::area::put(p, s, self.area);
    }
}

fn propose_table(project: &Path, table: &str, source: String, wish: &Wish, logged: bool, out: &mut dyn Write) -> Done {
    let (name, area) = (wish.name.clone(), wish.area);
    let p = read(project)?;
    let mut links = Links::of(project);
    let access = links.access(&source)?;
    if logged && is_cloud(&access.address) {
        return Err(format!("die Quelle '{source}' enthält Dateien. --aus-log ist für Datenbanken"));
    }
    if is_cloud(&access.address) {
        return propose_cloud(project, &p, links.cloud(&source)?, &source, table, wish, out);
    }
    if wish.sheet.is_some() {
        return Err("--blatt gibt es bei --quelle nur für Excel-Dateien in der Cloud".into());
    }
    if logged && is_stream(&access.address) {
        return Err(format!("die Quelle '{source}' ist ein Strom und bringt ohnehin nur Neues. --aus-log ist für Datenbanken"));
    }
    // First, because it says what an administrator of the database has to do.
    let told = if logged { Some(crate::log::check(&access, table).map_err(|e| format!("Quelle '{source}': {e}"))?) } else { None };
    if is_stream(&access.address) {
        // The gateway of SAP puts before each name what kind of data it is.
        let short = table.split('?').next().unwrap_or(table).trim_end_matches('/').rsplit('/').next().unwrap_or(table);
        let short = short.strip_suffix(".json").unwrap_or(short);
        let short = ["AttrOf", "FactsOf", "TextsOf", "EntityOf"].iter().find_map(|p| short.strip_prefix(p)).unwrap_or(if links.access(&source)?.address.starts_with(crate::rest::PREFIX) { short } else { table });
        let name = name.unwrap_or_else(|| name_of(short));
        let link = links.stream(&source)?;
        // Before a message is taken from anybody, and before the name becomes part of a path.
        check_new(&p, &name)?;
        let raw = crate::suggest::raw_table(&name);
        let mut proposed = || {
            let messages = link.sample(&raw, table, SAMPLE as usize)?;
            if messages.is_empty() {
                return Err(format!("in '{table}' ist nichts, daraus lässt sich nichts ableiten. Bei MQTT wartet der Befehl 10 Sekunden auf welche"));
            }
            let key = if link.read_again() { Some(link.key(table)?) } else { None };
            let (lines, questions) = link.told();
            let about = Told { word: link.word(), key, lines, questions };
            let mut s = suggest_stream(&crate::area::within(&p, area), &name, (&source, table), &messages, about).map_err(|e| format!("{table}: {e}"))?;
            wish.grant(&p, &mut s);
            write_suggestion(project, &s, None)?;
            Ok((s, messages.len()))
        };
        let (s, count) = match proposed() {
            Ok(done) => done,
            Err(e) if link.forget(&raw, table) => {
                return Err(format!("{e}\nWas an Nachrichten schon kam, ist eine Woche lang aufgehoben. Der nächste Versuch findet es, wenn die Tabelle wieder '{name}' heißt"));
            }
            Err(e) => return Err(e),
        };
        tell(project, &s, out)?;
        if links.access(&source)?.address.starts_with(crate::mqtt::PREFIX) {
            let kept = if count == 1 { "Die Nachricht, die schon kam, ist".into() } else { format!("Die {count} Nachrichten, die schon kamen, sind") };
            say(out, &format!("{kept} aufgehoben. Der erste Lauf lädt sie und alles, was der Broker bis dahin sammelt"))?;
        }
        return Ok(());
    }
    let link = links.get(&source)?;
    let mut described = link.describe(table)?;
    if let Some(l) = told {
        described.columns.retain(|c| l.columns.contains(&c.0));
        if !l.key.is_empty() {
            described.key = l.key;
        }
    }
    // Names in SAP systems look like /BIC/AZSALES2.
    let parts = parts(table);
    let last = parts.last().and_then(|p| p.rsplit('/').next()).unwrap_or(table);
    let name = name.unwrap_or_else(|| name_of(last));
    let mut rows = Vec::new();
    let columns: Vec<&str> = described.columns.iter().map(|c| c.0.as_str()).collect();
    link.read(&described.sql, &columns, None, Some(SAMPLE), &mut |r| rows.push(r))?;
    // Where rows are only added, others will come.
    let complete = rows.len() < SAMPLE as usize && described.since.is_none();
    let mut s = suggest_table(&crate::area::within(&p, area), &name, Sample { source, table: described, rows, complete, log: logged.then(|| table.to_string()) }).map_err(|e| format!("{table}: {e}"))?;
    wish.grant(&p, &mut s);
    write_suggestion(project, &s, None)?;
    s.questions.extend(known_before(project, &p)?);
    tell(project, &s, out)
}

/// A model for files in the cloud: `file` is one of them or a pattern.
fn propose_cloud(project: &Path, p: &Project, cloud: &Cloud, source: &str, file: &str, wish: &Wish, out: &mut dyn Write) -> Done {
    let (files, _) = cloud.find(file)?;
    // The last one is most likely the latest.
    let sample = files.iter().rev().find(|f| f.size > 0);
    let sample = sample.ok_or_else(|| format!("'{file}' gibt es in der Quelle '{source}' nicht oder nur ohne Inhalt. Was da ist, zeigt: jssdb app quelle {} {source}", project.display()))?;
    let last = |path: &str| path.rsplit('/').next().unwrap_or("").to_string();
    let name = wish.name.clone().unwrap_or_else(|| {
        let text = last(file);
        let stem = text.rsplit_once('.').map_or(text.as_str(), |s| s.0);
        let plain = stem.split('*').next().unwrap_or("").trim_end_matches(|c: char| !c.is_alphanumeric());
        // Programs call parts of a table like this.
        let telling = |n: &&str| !n.is_empty() && !["part", "data", "export"].contains(n);
        let folder = file.rsplit('/').skip(1).find(|f| !f.contains(['*', '=']));
        let stem = name_of(Some(plain).filter(telling).or(folder).unwrap_or(source));
        series(&stem).map_or(stem.clone(), |(start, _)| start.trim_end_matches('_').into())
    });
    check_new(p, &name)?;
    let stars: Vec<&str> = file.split('/').filter(|f| f.contains('*')).collect();
    let values = |i: usize| files.iter().map(move |f| f.star.split('/').nth(i).unwrap_or("")).collect::<Vec<_>>();
    let ty = |values: &[&str]| {
        let all = |fits: &dyn Fn(&str) -> bool| values.iter().all(|v| fits(v));
        match () {
            _ if all(&|v| (1..=4).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit())) => crate::model::Type::INTEGER,
            _ if all(&|v| v.len() == 10 && crate::csv::value(v, crate::model::Type::DATE, &Default::default()).is_some()) => crate::model::Type::DATE,
            _ => crate::model::Type::TEXT,
        }
    };
    let folders = stars.iter().enumerate().filter_map(|(i, part)| {
        let key = part.strip_suffix("=*")?;
        Some((key.to_string(), i + 1, ty(&values(i)), sample.star.split('/').nth(i).unwrap_or("").to_string()))
    }).collect();
    let in_cloud = InCloud { source, star: (stars.len() == 1 && files.len() > 1 && last(file).contains('*')).then(|| ty(&values(0))), folders };

    let path = Keep::new(&sample.name)?;
    cloud.fetch(sample, || crate::users::create_private(&path.0)).map_err(|e| format!("{}: {e}", sample.name))?;
    let look = Look::at(&path.0).map_err(|e| format!("{}: {e}", sample.name))?.called(&last(&sample.name));
    let mut s = suggest_from(&crate::area::within(p, wish.area), (&name, wish.name.is_some()), file, wish.sheet.clone(), &look, Some(in_cloud)).map_err(|e| format!("{}: {e}", sample.name))?;
    if files.len() > 1 {
        s.questions.insert(0, format!("Auf {file} passen {} Dateien. Jede gilt als eine Lieferung, und neue kommen mit jedem Lauf dazu. Angesehen habe ich nur {}. Sind die anderen gleich aufgebaut?", files.len(), sample.name));
    }
    wish.grant(p, &mut s);
    write_suggestion(project, &s, None)?;
    s.questions.extend(known_before(project, p)?);
    tell(project, &s, out)
}

/// A place for one file that is gone afterwards.
struct Keep(PathBuf);

impl Keep {
    /// With the ending of `name`, if it says what kind of file it is.
    fn new(name: &str) -> Result<Keep, String> {
        let end = match crate::source::kind(name) {
            crate::source::Kind::Csv => "csv".into(),
            _ => name.rsplit('.').next().unwrap_or("").to_ascii_lowercase(),
        };
        // Nobody else can have guessed it.
        Ok(Keep(std::env::temp_dir().join(format!("jssdb-{}.{end}", crate::users::random_text()?))))
    }
}

impl Drop for Keep {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Asks whether names that a proposal has brought are others for something that was there.
fn known_before(project: &Path, before: &Project) -> Result<Vec<String>, String> {
    let names = |p: &Project| -> BTreeMap<String, String> {
        let figures = p.tables.values().filter(|t| t.kind != crate::model::Kind::Raw).flat_map(|t| &t.fields).map(|f| (f.name.clone(), f.label.clone()));
        let traits = p.traits.iter().filter(|(_, t)| t.derived.is_none() && t.names.is_none()).map(|(n, t)| (n.clone(), t.label.clone()));
        figures.chain(traits).collect()
    };
    let old = names(before);
    if old.is_empty() {
        return Ok(Vec::new());
    }
    let new: Vec<_> = names(&project_read(project)?).into_iter().filter(|(n, _)| !old.contains_key(n)).collect();
    Ok(crate::need::known_before(before, &new).into_iter().take(5).collect())
}

/// A file, and those beside it that only say something together with it, such as the names of what it connects.
fn propose(project: &Path, csv: &Path, wish: &Wish, out: &mut dyn Write) -> Done {
    let at = |f: &Path| Look::at(f).map_err(|e| format!("{}: {e}", f.display()));
    let look = at(csv)?;
    let part = |f: &Path| sap_part(&f.to_string_lossy(), &at(f).ok()?);
    let mut files = vec![(sap_part(&csv.to_string_lossy(), &look), csv.to_path_buf())];
    if files[0].0.is_some() {
        if wish.name.is_none() && is_known(project, &project_read(project)?, csv) {
            return say(out, &format!("{} gehört schon zum Modell. Es ist nichts zu tun", csv.display()));
        }
        for f in unknown_beside(project, csv)? {
            if let Some(p) = part(&f).filter(|p| files.iter().all(|(o, _)| *o != Some(*p))) {
                files.push((Some(p), f));
            }
        }
        files.sort();
    }
    if files.len() > 1 {
        let names: Vec<_> = files.iter().map(|(_, f)| f.file_name().unwrap_or_default().to_string_lossy()).collect();
        say(out, &format!("Diese Dateien gehören zusammen und bekommen gemeinsam ein Modell: {}\n", names.join(", ")))?;
    }
    let before = project_read(project)?;
    let mut all = Suggestion::default();
    for (_, f) in &files {
        let s = if f == csv { propose_file(project, f, &look, wish)? } else { propose_file(project, f, &at(f)?, &Wish { name: None, sheet: None, ..*wish })? };
        all.files.extend(s.files);
        all.changes.extend(s.changes);
        all.planning = all.planning.or(s.planning);
        for q in s.questions {
            if !all.questions.contains(&q) {
                all.questions.push(q);
            }
        }
    }
    all.questions.extend(known_before(project, &before)?);
    tell(project, &all, out)?;
    let left = unknown_beside(project, csv)?;
    // More of them are rather a folder for everything.
    if (1..=10).contains(&left.len()) {
        let names: Vec<_> = left.iter().filter_map(|f| Some(f.file_name()?.to_string_lossy())).collect();
        say(out, &format!("Im selben Ordner liegen noch ohne Modell: {}", names.join(", ")))?;
    }
    Ok(())
}

fn known_area(p: &Project, load: Load) -> Done {
    let Load::Area(a) = load else { return Ok(()) };
    if a == crate::area::SHARED || p.areas.contains_key(a) {
        return Ok(());
    }
    Err(format!("den Bereich '{a}' gibt es nicht{}", crate::model::hint(a, p.areas.keys().map(String::as_str))))
}

fn project_read(project: &Path) -> Result<Project, String> {
    if project.exists() { read(project) } else { Ok(Project { root: project.into(), ..Project::default() }) }
}

fn propose_file(project: &Path, csv: &Path, look: &Look, wish: &Wish) -> Result<Suggestion, String> {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let p = project_read(project)?;
    let stem = name_of(&csv.file_stem().unwrap_or_default().to_string_lossy());
    // The file keeps its year, and the table gets those of other years as well.
    let (file_name, name) = match &wish.name {
        Some(n) => (n.clone(), n.clone()),
        // Another sheet of a workbook that the model knows is a table of its own.
        None if let Some(s) = wish.sheet.as_ref().filter(|_| p.tables.contains_key(&stem)) => {
            let own = name_of(s);
            let plain = own.trim_end_matches(|c: char| c == '_' || c.is_ascii_digit());
            let telling = !["spalte", "tabelle", "sheet", "blatt", "table"].contains(&plain) && check_new(&p, &own).is_ok();
            (stem.clone(), if telling { own } else { name_of(&format!("{stem} {s}")) })
        }
        None => (stem.clone(), series(&stem).map_or(stem.clone(), |(start, _)| start.trim_end_matches('_').into())),
    };

    // A file within the project stays where it is, any other one is copied into it.
    let inside = |root: PathBuf| Some(csv.canonicalize().ok()?.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/"));
    let within = project.canonicalize().ok().and_then(inside);
    let file = within.clone().unwrap_or_else(|| {
        let end = csv.extension().map_or("csv".into(), |e| e.to_string_lossy().to_lowercase());
        format!("daten/{file_name}.{end}")
    });
    let mut s = suggest(&crate::area::within(&p, wish.area), (&name, wish.name.is_some()), &file, wish.sheet.clone(), look).map_err(|e| format!("{}: {e}", csv.display()))?;
    wish.grant(&p, &mut s);

    let target = project.join(&file);
    let mut copy = within.is_none().then_some((csv, &*target));
    // Only a person may replace a delivery that is there.
    if !s.changes.is_empty() && copy.is_some() && target.exists() {
        copy = None;
        if !is_same(&target, csv).map_err(|e| failed(&target, e))? {
            s.questions.push(format!("In {file} liegt noch die alte Datei. Ersetze sie durch die neue, bevor du das Projekt ausführst"));
        }
    }
    // It came with another sheet.
    if wish.sheet.is_some() && copy.is_some() && target.exists() && is_same(&target, csv).map_err(|e| failed(&target, e))? {
        copy = None;
    }
    if let Err(e) = write_suggestion(project, &s, copy) {
        let Some(other) = s.otherwise.take() else { return Err(e) };
        write_suggestion(project, &other, copy)?;
        return Ok(*other);
    }
    Ok(s)
}

/// The content only: somebody may have protected the original against changes.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    std::io::copy(&mut fs::File::open(from)?, &mut fs::File::create_new(to)?).map(drop)
}

fn is_same(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let [mut x, mut y] = [Vec::new(), Vec::new()];
    loop {
        for (file, bytes) in [(&mut a, &mut x), (&mut b, &mut y)] {
            bytes.clear();
            std::io::Read::read_to_end(&mut std::io::Read::take(file, 1 << 20), bytes)?;
        }
        if x != y || x.is_empty() {
            return Ok(x == y);
        }
    }
}

/// Whether a table of the project reads this file.
fn is_known(project: &Path, p: &Project, f: &Path) -> bool {
    let end = f.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let inside = |root: PathBuf| Some(f.canonicalize().ok()?.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/"));
    let here = project.canonicalize().ok().and_then(inside);
    let here = here.unwrap_or_else(|| format!("daten/{}.{end}", name_of(&f.file_stem().unwrap_or_default().to_string_lossy())));
    p.tables.values().any(|t| t.kind == Kind::Raw && t.origin.is_none() && (t.file.eq_ignore_ascii_case(&here) || fits(&t.file, &here).is_some()))
}

/// Files with data in the folder of `csv` that no table of the project reads.
fn unknown_beside(project: &Path, csv: &Path) -> Result<Vec<PathBuf>, String> {
    let p = project_read(project)?;
    let folder = csv.parent().filter(|f| !f.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut left: Vec<PathBuf> = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|f| {
        let end = f.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        // Excel puts a file with ~$ beside one that is open.
        let open = f.file_name().unwrap_or_default().to_string_lossy().starts_with("~$");
        ["csv", "xlsx", "xls", "ods", "parquet"].contains(&end.as_str()) && !open && f.is_file() && f.file_name() != csv.file_name() && !is_known(project, &p, f)
    }).collect();
    left.sort();
    Ok(left)
}

/// What is different from the model of the last run. `None` if that is not known.
fn since_last_run(p: &Project) -> Option<String> {
    let old = protocol::last_model(&p.root)?;
    // Beside the secrets, because other users of the computer cannot read there.
    let dir = p.root.join("zugang").join(format!("vergleich-{}", std::process::id()));
    let before = crate::ship::write_new(&dir, &old).ok().and_then(|()| Project::read(&dir).ok());
    let _ = fs::remove_dir_all(&dir);
    Some(crate::impact::report((&before?.0, &old), (p, &model_files(&p.root))))
}

/// Write the files of a proposal and `more`, unless one of them exists.
/// Write the files of a suggestion, and copy one from outside into the project.
fn write_suggestion(project: &Path, s: &Suggestion, copy: Option<(&Path, &Path)>) -> Done {
    let mut files: Vec<(PathBuf, &[u8])> = s.files.iter().map(|(f, text)| (project.join(f), text.as_bytes())).collect();
    let to = copy.iter().map(|(_, to)| *to);
    if let Some(path) = files.iter().map(|(f, _)| &**f).chain(to).find(|f| f.exists()) {
        return Err(format!("{} gibt es schon, deshalb wurde nichts angelegt. Gib mit --name einen anderen Namen an", path.display()));
    }
    let ignore = project.join(".gitignore");
    if !ignore.exists() {
        files.push((ignore, IGNORED.as_bytes()));
    }
    let missing = SKILLS.iter().map(|(file, text)| (project.join(file), text.as_bytes())).filter(|(file, _)| !file.exists());
    files.extend(missing);
    let access = project.join(ACCESS.0);
    if !access.exists() {
        files.push((access, ACCESS.1.as_bytes()));
    }
    let created: Vec<PathBuf> = files.iter().map(|(f, _)| f.clone()).chain(copy.map(|(_, to)| to.to_path_buf())).collect();
    files.extend(s.changes.iter().map(|c| (project.join(&c.file), c.new.as_bytes())));
    let copied = copy.map_or(Ok(()), |(from, to)| copy_file(from, to).map_err(|e| format!("{}: {e}", to.display())));
    let done = copied.and_then(|()| write_all(&files)).and_then(|()| read(project).map(|_| ()));
    if let Err(e) = done {
        // What was there must work as before.
        write_all(&s.changes.iter().map(|c| (project.join(&c.file), c.old.as_bytes())).collect::<Vec<_>>())?;
        created.iter().filter(|f| f.exists()).try_for_each(fs::remove_file).map_err(|e| e.to_string())?;
        return Err(format!("mit dem Vorschlag hätte das Projekt Fehler, deshalb wurde nichts angelegt:\n{e}"));
    }
    Ok(())
}

fn tell(project: &Path, s: &Suggestion, out: &mut dyn Write) -> Done {
    if !s.files.is_empty() {
        say(out, "Angelegt:")?;
    }
    for (f, _) in &s.files {
        say(out, &format!("  {f}"))?;
    }
    if !s.changes.is_empty() {
        say(out, "Ergänzt:")?;
    }
    for c in &s.changes {
        say(out, &format!("  {}", c.file))?;
        let lines = |t: &str| t.lines().map(String::from).collect::<Vec<_>>();
        for (sign, l) in protocol::differences(&lines(&c.old), &lines(&c.new)).unwrap_or_default() {
            say(out, &format!("    {sign} {l}"))?;
        }
    }
    say(out, "\nBitte klären, bevor Daten geladen werden:")?;
    for (i, q) in s.questions.iter().enumerate() {
        say(out, &format!("  {}. {q}", i + 1))?;
    }
    let extra: Vec<_> = s.files.iter().filter(|f| ["berichte/", "planungen/"].iter().any(|d| f.0.starts_with(d))).map(|f| f.0.as_str()).collect();
    if !extra.is_empty() {
        say(out, &format!("\nNur ein Vorschlag, falls niemand danach gefragt hat: {}. Was nicht gebraucht wird, kann gelöscht werden", extra.join(", ")))?;
    }
    if let Some((file, text)) = &s.planning {
        say(out, &format!("\nEine Planung ist nicht dabei. Soll auch geplant werden, dann lege {file} an:\n{}", text.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")))?;
    }
    say(out, &format!("\nWeiter mit: jssdb app vorschau {}", project.display()))
}
