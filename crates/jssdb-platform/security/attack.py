#!/usr/bin/env python3
"""Attacks a platform that it starts itself, with made-up data, and says what held.

    python3 attack.py target/debug/jssdb

Needs Linux (strangers come from 127.0.0.2 and so on), Python 3.9, openssl, and nothing else. Takes about a minute.
It never talks to anything but the platform it has started. The numbers are those of OWASP ASVS 5.0.0.
"""
import http.client, json, os, random, re, shutil, socket, ssl, statistics, subprocess, sys, tempfile, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import quote, urlencode

HERE = Path(__file__).resolve().parent
BINARY = Path(sys.argv[1]).resolve() if len(sys.argv) == 2 else sys.exit(__doc__)
ROLES = {"anna": "planer", "ben": "planer", "nora": "nord", "bo": "bringer", "lea": "leitung", "adam": "alles"}
USUAL = "127.0.0.1"
FORMULA = "=HYPERLINK(1)"
failures, held = [], 0


def check(ids, what, ok, seen=""):
    global held
    print(f"{'ok  ' if ok else 'FAIL'} {ids:<22} {what}" + ("" if ok else f"\n       seen: {str(seen)[:400]}"))
    if ok:
        held += 1
    else:
        failures.append(what)


class Platform:
    def __init__(self, folder):
        self.folder, self.project, self.passwords = folder, folder / "p", {}
        shutil.copytree(HERE.parent / "browser" / "project", self.project)
        with open(self.project / "daten" / "produkte.csv", "a") as f:
            f.write(f"{FORMULA},{FORMULA},Obst\n")
        with open(self.project / "daten" / "umsatz_2027.csv", "a") as f:
            f.write(f"Nord,{FORMULA},202701,1.00,-1.00\n")
        self.app("ausfuehren", self.project)
        for name, role in ROLES.items():
            self.passwords[name] = re.search(r"Passwort: (\S+)", self.app("nutzer", self.project, name, "--rollen", role))[1]
        subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2", "-subj", "/CN=jssdb.test",
                        "-addext", "subjectAltName=DNS:jssdb.test", "-keyout", folder / "key.pem", "-out", folder / "cert.pem"], check=True, capture_output=True)
        self.tls = ssl.create_default_context(cafile=folder / "cert.pem")
        self.log = open(folder / "log", "w")
        (folder / "update" / "anfrage").mkdir(parents=True)
        (folder / "update" / "erlaubt").touch()
        self.server = subprocess.Popen([BINARY, "app", "starten", self.project, "--port", "0", "--zertifikat", folder / "cert.pem", "--schluessel", folder / "key.pem"],
                                       stdout=subprocess.PIPE, stderr=self.log, text=True, env={**os.environ, "JSSDB_UPDATE": str(folder / "update")})
        self.port = int(re.search(r"https://[^:/\s]+:(\d+)", self.server.stdout.readline())[1])
        self.host = f"jssdb.test:{self.port}"

    def app(self, *args):
        return subprocess.run([BINARY, "app", *map(str, args)], check=True, capture_output=True, text=True).stdout

    def connect(self, source=USUAL, encrypted=True, timeout=30):
        s = socket.create_connection(("127.0.0.1", self.port), timeout, (source, 0))
        return self.tls.wrap_socket(s, server_hostname="jssdb.test") if encrypted else s

    def raw(self, data, source=USUAL):
        """What comes back for these bytes, or nothing."""
        try:
            with self.connect(source) as s:
                s.sendall(data)
                out = b""
                while piece := s.recv(1 << 16):
                    out += piece
                return out
        except OSError:
            return b""

    def ask(self, method, path, cookie="", body="", source=USUAL, **headers):
        """Status, headers and body."""
        lines = {"Host": self.host, "X-JSSDB": "1", "Cookie": cookie, **{k.replace("_", "-"): v for k, v in headers.items()}}
        body = urlencode(body) if isinstance(body, (dict, list)) else body
        body = body if isinstance(body, bytes) else body.encode()
        head = "".join(f"{k}: {v}\r\n" for k, v in lines.items() if v is not None)
        answer = self.raw(f"{method} {path} HTTP/1.1\r\n{head}Content-Length: {len(body)}\r\n\r\n".encode() + body, source)
        top, _, rest = answer.partition(b"\r\n\r\n")
        first, *all_ = top.decode("latin-1").split("\r\n")
        return int((first.split(" ") + ["0", "0"])[1]) if first else 0, [tuple(l.split(": ", 1)) for l in all_], rest

    def enter(self, name, password=None, source=USUAL, cookie=""):
        """All cookies, or none, and the message."""
        status, headers, body = self.ask("POST", "/api/anmelden", cookie, {"name": name, "passwort": password or self.passwords[name]}, source)
        cookies = "; ".join(v.split(";")[0] for k, v in headers if k == "Set-Cookie")
        return (cookies if status == 200 else ""), body.decode()


def sign_in(p):
    wrong = "nicht geraten"
    answers = [p.enter("anna", wrong, "127.0.0.2")[1] for _ in range(8)]
    check("6.1.1 6.3.1", "after five wrong passwords a stranger has to wait", all("stimmt nicht" in a for a in answers[:5]) and all("zu viele" in a for a in answers[5:]), answers)
    cookie, message = p.enter("anna")
    check("6.1.1", "a stranger does not keep anna out", cookie, message)
    known = cookie
    with ThreadPoolExecutor(16) as pool:
        many = list(pool.map(lambda i: p.enter("anna", wrong, f"127.0.1.{1 + i % 40}")[1], range(200)))
    right = sum("stimmt nicht" in a for a in many)
    # After the 50th, one more may follow after a second, the next after two and so on. A slow computer takes that long.
    check("6.3.1", "40 addresses together get about 50 tries", right <= 55, right)
    cookie, message = p.enter("anna", cookie=known, source="127.0.0.3")
    check("6.1.1", "and still anna gets in with a known browser", cookie, message)
    unknown, existing = p.enter("gibtesnicht", wrong, "127.0.0.4")[1], p.enter("ben", wrong, "127.0.0.4")[1]
    check("6.3.8", "the same answer for unknown names", unknown == existing, (unknown, existing))

    def times(name, address):
        out = []
        for _ in range(4):
            begin = time.perf_counter()
            p.enter(name, wrong, address)
            out.append(time.perf_counter() - begin)
        return statistics.median(out)
    for a in range(20, 23):
        times("warm", f"127.0.0.{a}")

    def comparison(n):
        unknown = [times(f"niemand{n}{i}", f"127.0.{n}0.{i}") for i in range(1, 9)]
        return statistics.median(unknown), statistics.median(times(name, f"127.0.{n}1.{i}") for i, name in enumerate(["ben", "nora", "bo", "lea"] * 2, 1))
    # A busy computer can spoil one comparison, but hardly three.
    for n in range(1, 4):
        a, b = comparison(n)
        if 0.6 < a / b < 1.7:
            break
    check("6.3.8", f"and after about the same time ({a * 1000:.0f} and {b * 1000:.0f} ms)", 0.6 < a / b < 1.7, (a, b))
    tried = sum("stimmt nicht" in p.enter(f"erfunden{i}", wrong, "127.0.0.5")[1] for i in range(130))
    check("6.3.1 2.4.1", "one address cannot go through all names", tried <= 105, tried)

    with ThreadPoolExecutor(200) as pool:
        tried = sum("stimmt nicht" in a for a in pool.map(lambda i: p.enter(f"zugleich{i}", wrong, "127.0.0.6")[1], range(200)))
    check("6.3.1 2.4.1", "nor with 200 sign-ins at the same time", tried <= 120, tried)

    status, headers, _ = p.ask("POST", "/api/anmelden", body={"name": "ben", "passwort": p.passwords["ben"]})
    sent = [v for k, v in headers if k == "Set-Cookie"]
    flags = all(v.startswith("__Host-") and "; Secure" in v and "; HttpOnly" in v and "; SameSite=Strict" in v and "; Path=/;" in v for v in sent)
    check("3.3.1 3.3.2 3.3.3 3.3.4", "cookies are only for this server, encrypted, and not for scripts", status == 200 and sent and flags, sent)
    check("7.2.3", "a session has 256 random bits", re.fullmatch(r"[^=]+=[0-9a-f]{64}", sent[0].split(";")[0]), sent[0])
    one, two = p.enter("ben")[0], p.enter("ben", cookie="; ".join(v.split(";")[0] for v in sent))[0]
    check("7.2.4", "signing in makes a new session", one.split(";")[0] != two.split(";")[0] and one)
    check("7.2.4", "and ends the one that the browser had", p.ask("GET", "/api/app", sent[0].split(";")[0])[0] == 401)
    p.ask("POST", "/api/abmelden", one)
    check("7.4.1", "signing out ends it on the server", p.ask("GET", "/api/app", one)[0] == 401 and p.ask("GET", "/api/app", two)[0] == 200)
    third, old = p.enter("ben")[0], p.passwords["ben"]
    for new, why in [("zu kurz", "kurz"), ("qwertyqwerty", "häufig"), ("ben-jssdb-2027", "Name")]:
        status = p.ask("POST", "/api/passwort", two, {"alt": old, "neu": new})[0]
        check("6.2.1 6.2.4 6.2.11", f"a bad new password is refused ({why})", status == 400, status)
    check("6.2.3 7.5.1", "a new password needs the old one", p.ask("POST", "/api/passwort", two, {"alt": "falsch", "neu": "ein neues Passwort"})[0] == 400)
    long = "Ein sehr langes Passwort mit Umlauten äöü und mehr als vierundsechzig Zeichen! "
    check("6.2.2 6.2.8 6.2.9", "a long one with any characters is taken", p.ask("POST", "/api/passwort", two, {"alt": old, "neu": long})[0] == 200)
    p.passwords["ben"] = long
    check("7.4.3", "it ends all other sessions", p.ask("GET", "/api/app", third)[0] == 401 and p.ask("GET", "/api/app", two)[0] == 200)
    check("6.2.8", "every character of it counts", p.enter("ben")[0] and not p.enter("ben", long.strip())[0])
    made = re.search(r"Passwort: (\S+)", p.app("nutzer", p.project, "gast", "--rollen", "planer"))[1]
    guest = p.enter("gast", made)[0]
    sees = p.ask("GET", "/api/bericht?name=regionen", guest)[0]
    p.app("nutzer", p.project, "gast", "--rollen", "bringer")
    check("8.3.2", "fewer roles count at once", (sees, p.ask("GET", "/api/bericht?name=regionen", guest)[0]) == (200, 403))
    p.app("nutzer", p.project, "gast", "--loeschen")
    check("7.4.2", "a deleted user is out at once", p.ask("GET", "/api/app", guest)[0] == 401)


READ = ["/api/app", "/api/zustand?bericht=regionen", "/api/bericht?name=regionen", "/api/gesamt?name=regionen", "/api/werte?name=regionen&merkmal=region", "/api/export?name=regionen&format=csv",
        "/api/belege?name=produkte_bericht&beleg_zeile=0&beleg_spalte=0&beleg_stand=x", "/api/belege_datei?name=produkte_bericht&beleg_zeile=0&beleg_spalte=0&beleg_stand=x&format=csv",
        "/api/planung?name=umsatzplan&version=plan", "/api/vorlage?name=umsatzplan&version=plan", "/api/protokoll", "/api/laeufe", "/api/aussortiert.xlsx?tabelle=umsatz_roh", "/api/lieferungen", "/api/verwaltung/zustand", "/api/verwaltung/nutzer", "/api/verwaltung/rechte?name=anna", "/api/verwaltung/sicherungen", "/api/verwaltung/staende", "/api/verwaltung/quellen", "/api/verwaltung/nachrichten", "/metrics", "/api/gibtesnicht"]
CHANGE = ["/api/planung", "/api/rueckgaengig", "/api/sperren", "/api/kommentar", "/api/freigabe", "/api/uebernehmen", "/api/funktion", "/api/einlesen", "/api/veroeffentlichen", "/api/verwerfen",
          "/api/ausfuehren", "/api/ausliefern", "/api/stand", "/api/hochladen", "/api/lieferung", "/api/testdaten", "/api/passwort", "/api/person", "/api/verwaltung/nutzer", "/api/verwaltung/quellen", "/api/verwaltung/nachrichten", "/api/verwaltung/update", "/api/ansicht", "/api/ansicht_loeschen"]


def rights(p, s):
    open_ = [x for x in READ if p.ask("GET", x)[0] != 401] + [x for x in CHANGE if p.ask("POST", x, body={"name": "umsatzplan", "version": "plan"})[0] != 401]
    check("8.2.1 8.3.1", f"nothing of {len(READ) + len(CHANGE)} addresses answers strangers", not open_, open_)
    cell = {"name": "umsatzplan", "version": "plan", "gesehen": "", "neu": "5", "merkmal": "Nord"}
    full = [("name", "umsatzplan"), ("version", "plan"), ("merkmal", "Nord"), ("merkmal", "A"), ("merkmal", "202701"), ("gesehen", ""), ("neu", "5")]
    for name, what, method, path, body in [
        ("nora", "change a planning that she may only see", "POST", "/api/planung", full), ("lea", "change what she approves", "POST", "/api/planung", full),
        ("bo", "see a planning", "GET", "/api/planung?name=umsatzplan&version=plan", ""), ("bo", "see a report", "GET", "/api/bericht?name=regionen", ""),
        ("bo", "save a report", "GET", "/api/export?name=regionen&format=csv", ""), ("anna", "see the log", "GET", "/api/protokoll", ""), ("anna", "see the numbers of the platform", "GET", "/metrics", ""), ("nora", "see them", "GET", "/metrics", ""), ("anna", "see load runs", "GET", "/api/laeufe", ""),
        ("anna", "see rows that were set aside", "GET", "/api/aussortiert.xlsx?tabelle=umsatz_roh", ""), ("lea", "see the administration", "GET", "/api/verwaltung/nutzer", ""), ("anna", "see what others may do", "GET", "/api/verwaltung/rechte?name=lea", ""), ("anna", "see the sources", "GET", "/api/verwaltung/quellen", ""), ("lea", "see who gets messages", "GET", "/api/verwaltung/nachrichten", ""),
        ("anna", "delete a source", "POST", "/api/verwaltung/quellen", {"aktion": "loeschen", "name": "x", "gesehen": "", "passwort": p.passwords["anna"]}), ("anna", "start an update", "POST", "/api/verwaltung/update", {"passwort": p.passwords["anna"]}), ("anna", "see the state of the server", "GET", "/api/verwaltung/zustand", ""),
        ("anna", "make herself an administrator", "POST", "/api/verwaltung/nutzer", {"aktion": "rollen", "name": "anna", "rolle": "alles", "vorher": "planer", "passwort": p.passwords["anna"]}), ("anna", "look for a person", "POST", "/api/person", {"wer": "nutzer=lea", "tun": "auskunft"}), ("anna", "load", "POST", "/api/ausfuehren", ""), ("anna", "ship a model", "POST", "/api/ausliefern", ""), ("anna", "see what can be released", "POST", "/api/stand", ""),
        ("anna", "fetch test data", "POST", "/api/testdaten", ""), ("anna", "approve", "POST", "/api/freigabe", {**cell, "schritt": "freigegeben", "bemerkung": ""}), ("anna", "lock", "POST", "/api/sperren", {**cell, "sperren": "ja"}),
        ("bo", "send a file for another table", "POST", "/api/hochladen?tabelle=produkte_roh&name=produkte.csv&groesse=5", ""), ("bo", "send a file to any place", "POST", "/api/hochladen?ziel=rollen/x.yaml&groesse=5", ""),
    ]:
        status, _, answer = p.ask(method, path, s[name], body)
        check("8.2.1 8.2.2", f"{name} cannot {what}", status in (400, 403) and b"zustand" not in answer, (status, answer))

    new = {"aktion": "anlegen", "name": "mallory", "rolle": "alles"}
    for what, more in [("without a password", {}), ("with a wrong one", {"passwort": "nicht geraten"}), ("with that of somebody else", {"passwort": p.passwords["anna"]})]:
        status, _, answer = p.ask("POST", "/api/verwaltung/nutzer", s["adam"], {**new, **more})
        check("7.5.3", f"a session of an administrator alone makes no user, {what}", status == 400, (status, answer))
    status, _, answer = p.ask("POST", "/api/verwaltung/nutzer", s["adam"], {**new, "passwort": p.passwords["adam"]}, X_JSSDB=None)
    check("3.5.1", "nor does another page, even with the password", status == 403, (status, answer))
    for path, body in {"quellen": {"aktion": "einrichten", "name": "x", "adresse": "rest:http://127.0.0.1:1/", "gesehen": ""}, "nachrichten": {"aktion": "einrichten", "name": "x", "art": "teams", "geheimnis": "https://127.0.0.1:1/", "gesehen": ""}, "update": {}}.items():
        for what, more in [("without a password", {}), ("with a wrong one", {"passwort": "nicht geraten"})]:
            status, _, answer = p.ask("POST", f"/api/verwaltung/{path}", s["adam"], {**body, **more})
            check("7.5.3", f"nor does it change {path}, {what}", status == 400 and "asswort" in answer.decode(), (status, answer))
        status, _, answer = p.ask("POST", f"/api/verwaltung/{path}", s["adam"], {**body, "passwort": p.passwords["adam"]}, X_JSSDB=None)
        check("3.5.1", f"nor does another page change {path}", status == 403, (status, answer))
    # The right password also ends the count of wrong ones, which would slow down what follows.
    status, _, answer = p.ask("POST", "/api/verwaltung/quellen", s["adam"], {"aktion": "einrichten", "name": "x", "adresse": "rest:http://x:geheim123@127.0.0.1:1/", "gesehen": "", "passwort": p.passwords["adam"]})
    kept = p.ask("GET", "/api/verwaltung/quellen", s["adam"])[2]
    check("14.2.6", "a source that does not answer is not stored, and its secret not shown", status == 400 and b"geheim123" not in answer + kept and b'"x"' not in kept, (status, answer, kept))
    time.sleep(2)
    status, _, answer = p.ask("POST", "/api/verwaltung/quellen", s["adam"], {"aktion": "einrichten", "name": "x", "adresse": "rest:http://127.0.0.1:1/", "gesehen": "", "passwort": p.passwords["adam"]})
    check("14.2.6", "nor without one", status == 400 and b"Gespeichert ist nichts" in answer, (status, answer))
    for address in ["odbc:Driver=/tmp/x.so", "rest:http://169.254.169.254/latest/", "rest:file:///etc/passwd"]:
        status, _, answer = p.ask("POST", "/api/verwaltung/quellen", s["adam"], {"aktion": "einrichten", "name": "x", "adresse": address, "gesehen": "", "passwort": p.passwords["adam"]})
        check("1.3.6 15.3.2", f"the browser sets no source {address}", status == 400 and b"die Aktion" not in answer, (status, answer))
    check("13.2.2", "and nobody has asked for an update", not list((p.folder / "update" / "anfrage").iterdir()))
    gone = {"tun": "loeschen", "wer": "nutzer=bo"}
    code = p.ask("POST", "/api/person", s["adam"], gone)[2].decode().split("--ja ")[-1].strip()
    for what, more in [("without a password", {}), ("with a wrong one", {"passwort": "nicht geraten"})]:
        status, _, answer = p.ask("POST", "/api/person", s["adam"], {**gone, "zustimmung": code, **more})
        check("7.5.3", f"a session of an administrator alone deletes nobody, {what}", status == 400 and b"Passwort" in answer, (status, answer))
    check("7.5.3", "and there is none", b"mallory" not in p.ask("GET", "/api/verwaltung/nutzer", s["adam"])[2])

    everything = "".join(p.ask("GET", x, s["nora"])[2].decode("utf-8", "replace") for x in [
        "/api/bericht?name=produkte_bericht", "/api/bericht?name=regionen", "/api/werte?name=regionen&merkmal=region", "/api/export?name=regionen&format=csv", "/api/planung?name=umsatzplan&version=plan",
        "/api/bericht?name=regionen&filter=region&wert=S%C3%BCd", "/api/bericht?name=regionen&zeile=region&sortiert=umsatz"])
    check("8.2.2", "nora sees only rows of her region, whatever she asks for", "Nord" in everything and "West" not in everything and '"Süd"' not in everything.replace('region: Süd', ''), everything)
    for path in ["/api/bericht?name=produkte_bericht&sortiert=marge", "/api/bericht?name=produkte_bericht&sortiert=quote", "/api/bericht?name=produkte_bericht"]:
        status, _, answer = p.ask("GET", path, s["nora"])
        check("8.2.3 15.3.1", f"a hidden figure stays hidden: {path[13:]}", status in (400, 403) or not re.search(r"(?i)marge|quote", answer.decode()), answer)
    # The single rows behind her numbers keep to the same limits.
    shown = json.loads(p.ask("GET", "/api/bericht?name=produkte_bericht", s["nora"])[2])
    rows = [f"/api/{x}?name=produkte_bericht{more}&beleg_zeile={line}&beleg_spalte=0&beleg_stand={shown['zustand']}" for line in range(len(shown["daten"]))
            for x, more in [("belege", ""), ("belege", "&filter=region&wert=S%C3%BCd"), ("belege", "&zeile=region"), ("belege_datei", "&format=csv")]]
    answers = [p.ask("GET", x, s["nora"]) for x in rows]
    seen = "".join(a[2].decode("utf-8", "replace") for a in answers)
    check("8.2.2 8.2.3", "nor does she see others among the rows behind a number, or a hidden figure", answers[0][0] == 200 and "Nord" in seen and not re.search(r'"Süd"|;Süd|(?i:marge|quote)', seen), seen)
    status, _, answer = p.ask("GET", rows[0].replace("produkte_bericht", "regionen"), s["bo"])
    check("8.2.2", "and who may not open a report gets no rows of it", status == 403, (status, answer))
    # Views belong to one person, too.
    view = {"art": "bericht", "seite": "regionen", "ansicht": "Geheimvorhaben", "filter": "region", "wert": "Nord"}
    status, _, answer = p.ask("POST", "/api/ansicht", s["anna"], view)
    check("8.2.2", "nobody else sees or deletes a view", status == 200 and b"Geheimvorhaben" in p.ask("GET", "/api/app", s["anna"])[2] and b"Geheimvorhaben" not in p.ask("GET", "/api/app", s["adam"])[2]
          and p.ask("POST", "/api/ansicht_loeschen", s["adam"], view)[0] == 400 and p.ask("POST", "/api/ansicht", s["bo"], view)[0] == 403, (status, answer))
    # Drafts belong to one person.
    draft = [(k, v) for k, v in full if k not in ("neu", "merkmal")] + [("merkmal", "Nord"), ("merkmal", "A"), ("merkmal", "202701"), ("neu", "424242"), ("entwurf", "ja")]
    status, _, answer = p.ask("POST", "/api/planung", s["anna"], draft)
    check("-", "anna can write a draft", status == 200 and b"424.242" in answer, (status, answer))
    for version in ["plan", "plan/anna", "plan%2Fanna", "plan%00", "plan/*"]:
        answer = p.ask("GET", f"/api/planung?name=umsatzplan&version={version}", s["ben"])[2]
        check("8.2.2", f"ben does not see it as version {version}", b"424.242" not in answer, answer)
    status, _, answer = p.ask("POST", "/api/hochladen?tabelle=umsatz_roh&name=umsatz_x.csv&groesse=30", s["bo"])
    waiting = json.loads(answer)["lieferung"]
    status, _, answer = p.ask("POST", f"/api/hochladen?lieferung={waiting}&ab=0", s["adam"], "x" * 30)
    check("8.2.2", "nobody gets at the file of somebody else, even with its number", status == 400, (status, answer))
    for name in ["../../zugang/nutzer.yaml", "umsatz_/../../x.csv", "umsatz_\\..\\x.csv", "umsatz_x.csv\0.yaml", "umsatz_x.yaml", ".umsatz_x.csv", "umsatz_x.csv:y"]:
        status, _, answer = p.ask("POST", f"/api/hochladen?tabelle=umsatz_roh&name={quote(name, safe='')}&groesse=5", s["bo"])
        check("5.3.2 5.2.2", f"refused as the name of a file: {name!r}", status == 400, (status, answer))


def watched(p, s):
    for who, cookie in {"a stranger": "", "anna": s["anna"]}.items():
        seen = [p.ask("GET", x, cookie) for x in ["/health", "/health/live"]]
        check("13.4.5", f"{who} learns only whether the platform is healthy", all(a[0] in (200, 503) and set(json.loads(a[2])) == {"status"} for a in seen), seen)
    check("13.4.5", "who may load sees what is wrong, and the numbers", "probleme" in json.loads(p.ask("GET", "/health", s["adam"])[2]) and p.ask("GET", "/metrics", s["adam"])[0] == 200)
    made = re.findall(r"\b[0-9a-f]{64}\b", p.app("ueberwachung", p.project, "--neu"))
    secret = made[0]
    bearer = lambda text, path="/metrics": p.ask("GET", path, Authorization=text)[0]
    check("13.2.1", "the secret opens the numbers", bearer(f"Bearer {secret}") == 200)
    kept = (p.project / "zugang" / "ueberwachung.txt").read_text()
    wrong = {"none": "Bearer", "empty": "Bearer ", "another": "Bearer " + "0" * 64, "part of it": f"Bearer {secret[:-1]}", "what is in the file": f"Bearer {kept.strip()}", "another scheme": f"Basic {secret}", "without scheme": secret}
    opened = [w for w, text in wrong.items() if bearer(text) != 401]
    check("13.2.1", f"and {len(wrong)} wrong ones do not", not opened and secret not in kept, opened)
    twice = p.raw(f"GET /metrics HTTP/1.1\r\nHost: {p.host}\r\nAuthorization: Bearer x\r\nAuthorization: Bearer {secret}\r\n\r\n".encode())
    check("4.2.1", "two of them are refused", b" 200 " not in twice[:20], twice[:80])
    others = [x for x in READ + ["/api/protokoll"] if x != "/metrics" and bearer(f"Bearer {secret}", x) != 401]
    check("8.2.1", "it opens nothing else", not others, others)
    new = re.findall(r"\b[0-9a-f]{64}\b", p.app("ueberwachung", p.project, "--neu"))[0]
    check("7.4.1", "a new one ends the old one", (bearer(f"Bearer {secret}"), bearer(f"Bearer {new}")) == (401, 200))
    numbers = p.ask("GET", "/metrics", s["adam"])[2].decode()
    check("14.2.6", "the numbers name no person and no value", not re.search(r"\b(anna|ben|nora|adam|Nord|Apfel)\b", numbers), numbers)
    return [secret, new]


def injection(p, s):
    nasty = ["' OR 1=1 --", "'; DROP TABLE umsatz; --", '" OR ""="', "\\", "%", "\0", "{{7*7}}", "${7*7}", "$(id)", "`id`", "../../etc/passwd", "<script>alert(1)</script>", "1e999", "-9223372036854775809", "ü" * 1000, "\u202e", "%s%n"]
    before = p.ask("GET", "/api/gesamt?name=regionen", s["adam"])[2]
    stand = json.loads(p.ask("GET", "/api/bericht?name=produkte_bericht", s["adam"])[2])["zustand"]
    bad = []
    places = ["/api/bericht?name={}", "/api/bericht?name=regionen&zeile={}", "/api/bericht?name=regionen&filter=region&wert={}", "/api/bericht?name=produkte_bericht&filter=monat&von={}&bis={}", "/api/bericht?name=regionen&filter={}&wert=x",
              "/api/bericht?name=regionen&sortiert={}", "/api/bericht?name=regionen&sortiert=umsatz&hoechstens={}", "/api/bericht?name=regionen&stichtag={}", "/api/bericht?name=regionen&in={}", "/api/werte?name=regionen&merkmal={}",
              "/api/planung?name={}&version=plan", "/api/planung?name=umsatzplan&version={}", "/api/laeufe?tabelle={}", "/api/laeufe?anzahl={}", "/api/aussortiert.xlsx?tabelle={}", "/api/protokoll?vor={}", "/api/protokoll?art={}", "/api/export?name=regionen&format={}",
              "/api/belege?name=produkte_bericht&beleg_zeile={}&beleg_spalte={}&beleg_stand=" + stand, "/api/belege?name=produkte_bericht&beleg_zeile=0&beleg_spalte=0&filter=region&wert={}&beleg_stand=" + stand]
    posts = [("/api/planung", [("name", "umsatzplan"), ("version", "plan"), ("merkmal", "{}"), ("merkmal", "{}"), ("merkmal", "{}"), ("gesehen", "{}"), ("neu", "{}")]),
             ("/api/funktion", [("name", "sortimentsplan"), ("version", "plan"), ("funktion", "ist_plus"), ("eingabe", "{}")]), ("/api/funktion", [("name", "sortimentsplan"), ("version", "plan"), ("funktion", "{}")]),
             ("/api/freigabe", [("name", "umsatzplan"), ("version", "plan"), ("schritt", "{}"), ("bemerkung", "{}")]), ("/api/ausfuehren", [("tabelle", "{}")]),
             ("/api/ansicht", [("art", "bericht"), ("seite", "regionen"), ("ansicht", "{}"), ("filter", "region"), ("wert", "{}")]), ("/api/ansicht", [("art", "{}"), ("seite", "{}"), ("ansicht", "x"), ("filter", "{}")])]
    jobs = [("GET", x.replace("{}", quote(n, safe="")), "") for x in places for n in nasty] + [("POST", x, [(k, v.replace("{}", n)) for k, v in b]) for x, b in posts for n in nasty]
    with ThreadPoolExecutor(8) as pool:
        for (method, path, body), (status, headers, answer) in zip(jobs, pool.map(lambda j: p.ask(j[0], j[1], s["adam"], j[2]), jobs)):
            leaks = re.search(rb"SELECT |panicked|src/|/tmp/|stack", answer)
            if status not in (200, 400, 403) or leaks:
                bad.append((status, method, path[:90], body and body[-1], answer[:160]))
    check("1.2.4 1.3.3 2.2.1 16.5.1", f"{len(jobs)} requests with strange values: no crash, no inner details", not bad, bad[:6])
    check("1.2.4", "and no number has changed", p.ask("GET", "/api/gesamt?name=regionen", s["adam"])[2] == before)
    status, headers, answer = p.ask("GET", "/api/export?name=produkte_bericht&format=csv", s["adam"])
    text = answer.decode("utf-8-sig")
    begins = [c.strip('"')[:1] for line in text.splitlines() for c in line.split(";")]
    check("1.2.10", "no text in a CSV file is a formula, and negative numbers are numbers", "'" + FORMULA in text and not {"=", "@", "+"} & set(begins) and ";-1,00" in text, text)
    shown = "".join(f"{k}: {v}\n" for k, v in headers)
    check("5.4.1 5.4.2 3.2.1", "it comes as a file with a harmless name", 'Content-Disposition: attachment; filename="produkte_bericht.csv"' in shown, shown)


def http(p, s):
    everywhere = {"X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer", "Cache-Control": "no-store", "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Resource-Policy": "same-origin"}
    missing = []
    for method, path, cookie in [("GET", "/", ""), ("GET", "/app.js", ""), ("GET", "/app.css", ""), ("GET", "/api/app", ""), ("GET", "/api/app", s["anna"]), ("GET", "/api/export?name=regionen&format=xlsx", s["anna"]),
                                 ("GET", "/api/gibtesnicht", s["anna"]), ("GET", "/health", ""), ("GET", "/metrics", ""), ("GET", "/metrics", s["adam"]), ("GET", "/anmeldung/zurueck", ""), ("PUT", "/", ""), ("POST", "/api/anmelden", "")]:
        status, headers, _ = p.ask(method, path, cookie)
        have = dict(headers)
        policy = have.get("Content-Security-Policy", "")
        missing += [(path, k) for k, v in everywhere.items() if have.get(k) != v]
        missing += [(path, part) for part in ["default-src 'none'", "base-uri 'none'", "frame-ancestors 'none'", "script-src 'self'"] if part not in policy]
        missing += [(path, k) for k in have if k.lower() in ("server", "x-powered-by", "access-control-allow-origin")]
        missing += [(path, "charset")] if have.get("Content-Type", "text/").startswith(("text/", "application/json")) and "charset=utf-8" not in have.get("Content-Type", "") else []
    check("3.4.2 to 3.4.6 3.4.8 3.5.8 4.1.1 13.4.6 14.3.2", "every answer has all headers, and none tells the program", not missing, missing)
    wrong = {"another page": {"Origin": "https://evil.test"}, "no page": {"Origin": "null"}, "the same name without encryption": {"Origin": f"http://{p.host}"}, "a form": {"X_JSSDB": None}}
    for what, headers in wrong.items():
        status = p.ask("POST", "/api/ausfuehren", s["adam"], **headers)[0]
        check("3.5.1 3.5.2", f"refused: a request from {what}", status == 403, status)
    for method in ["TRACE", "PUT", "DELETE", "OPTIONS", "HEAD", "CONNECT", "PROPFIND"]:
        status, headers, answer = p.ask(method, "/api/app", s["adam"], Origin=f"https://{p.host}")
        check("4.1.4 13.4.4", f"{method} does nothing", status in (400, 403, 404, 405), (status, answer))
    for path in ["/../zugang/nutzer.yaml", "/%2e%2e/zugang/nutzer.yaml", "/zugang/nutzer.yaml", "/..%5czugang%5cnutzer.yaml", "/.git/config", "/app.js/../../../etc/passwd", "//etc/passwd", "/app.js%00.css", "/web/"]:
        status, _, answer = p.ask("GET", path, s["adam"])
        check("5.3.2 13.4.1 13.4.3", f"no file at {path}", status == 404, (status, answer))
    good = f"Host: {p.host}\r\nX-JSSDB: 1\r\nCookie: {s['adam']}\r\n"
    for what, request in {
        "chunks beside a length": f"POST /api/abmelden HTTP/1.1\r\n{good}Content-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", "two lengths": f"POST /api/ausfuehren HTTP/1.1\r\n{good}Content-Length: 0\r\nContent-Length: 5\r\n\r\nabcde",
        "two hosts": f"GET /api/app HTTP/1.1\r\n{good}Host: evil.test\r\n\r\n", "a length with a sign": f"GET /api/app HTTP/1.1\r\n{good}Content-Length: +0\r\n\r\n", "a broken header": f"GET /api/app HTTP/1.1\r\n{good}Content-Length : 5\r\n\r\n",
        "a folded header": f"GET /api/app HTTP/1.1\r\n{good}X-A: b\r\n c\r\n\r\n", "no host": f"GET /api/app HTTP/1.1\r\nCookie: {s['adam']}\r\n\r\n",
    }.items():
        answer = p.raw(request.encode())
        check("4.2.1 4.2.2", f"refused: {what}", b" 200 " not in answer[:20], answer[:60])
    two = f"GET /api/app HTTP/1.1\r\n{good}\r\nGET /api/protokoll HTTP/1.1\r\n{good}\r\n"
    check("4.2.1", "one connection, one answer", p.raw(two.encode()).count(b"HTTP/1.1 ") == 1)
    answer = p.ask("GET", "/api/bericht?name=x%0d%0aSet-Cookie:%20a=b", s["adam"])
    check("1.2.1 4.2.4", "a line break in a value does not get into the head", not any(v == "a=b" for _, v in answer[1]), answer)
    check("2.4.1 5.2.1", "a head of 20 KB and a body of 1 MB from strangers are refused", not p.raw(b"GET /" + b"a" * 20000) and p.ask("POST", "/api/anmelden", body="a" * (1 << 20))[0] == 0)


def encryption(p):
    def speaks(*options):
        r = subprocess.run(["openssl", "s_client", "-connect", f"127.0.0.1:{p.port}", *options], input="", capture_output=True, text=True, timeout=20)
        return "Cipher is" in r.stdout and "Cipher is (NONE)" not in r.stdout
    low = ["-cipher", "ALL:@SECLEVEL=0"]
    check("12.1.1", "TLS 1.2 and 1.3, and nothing older", speaks("-tls1_3") and speaks("-tls1_2") and not speaks("-tls1_1", *low) and not speaks("-tls1", *low))
    weak = [c for c in ["AES128-SHA", "AES256-GCM-SHA384", "ECDHE-ECDSA-AES128-SHA", "ECDHE-ECDSA-AES256-SHA384", "DHE-RSA-AES128-GCM-SHA256", "NULL", "aNULL", "RC4", "3DES"] if speaks("-tls1_2", "-cipher", f"{c}:@SECLEVEL=0")]
    check("12.1.2 11.3.1 11.3.2", "no weak cipher, and none without forward secrecy", not weak, weak)
    with p.connect(encrypted=False) as s:
        s.sendall(f"GET / HTTP/1.1\r\nHost: {p.host}\r\n\r\n".encode())
        try:
            answer = s.recv(1000)
        except OSError:
            answer = b""
    check("12.2.1 4.1.2", "no answer without encryption", b"HTTP" not in answer, answer)


def floods(p, s):
    def legit(source=USUAL):
        begin = time.perf_counter()
        status = p.ask("GET", "/api/app", s["anna"], source=source)[0]
        return status, time.perf_counter() - begin
    for what, begin in {"say nothing": None, "stop in the middle of a request": b"GET / HTTP/1.1\r\nHost: "}.items():
        stop, opened = threading.Event(), []

        def hold(n):
            while not stop.is_set():
                try:
                    c = p.connect("127.0.0.66", encrypted=begin is not None, timeout=5)
                    if begin:
                        c.sendall(begin)
                    opened.append(c)
                    if len(opened) > 3000:
                        opened.pop(0).close()
                except OSError:
                    time.sleep(0.01)
        threads = [threading.Thread(target=hold, args=(n,), daemon=True) for n in range(8)]
        [t.start() for t in threads]
        time.sleep(3)
        seen = [legit() for _ in range(10)]
        stop.set()
        [t.join() for t in threads]
        [c.close() for c in opened]
        check("2.4.1 15.2.2 13.1.2", f"others get in while one address opens connections that {what} (at most {max(t for _, t in seen):.1f} s)", all(c == 200 and t < 6 for c, t in seen), seen)
    # Somebody sends a file slowly while strangers from everywhere take all places.
    waiting = json.loads(p.ask("POST", "/api/hochladen?tabelle=umsatz_roh&name=umsatz_x.csv&groesse=2000000", s["bo"])[2])["lieferung"]
    stop, opened = threading.Event(), []

    def crowd(n):
        while not stop.is_set():
            try:
                opened.append(p.connect(f"127.0.{20 + n}.{random.randrange(1, 250)}", encrypted=False, timeout=3))
                if len(opened) > 2500:
                    opened.pop(0).close()
            except OSError:
                time.sleep(0.01)
    threads = [threading.Thread(target=crowd, args=(n,), daemon=True) for n in range(8)]
    answer = b""
    try:
        with p.connect() as c:
            c.sendall(f"POST /api/hochladen?lieferung={waiting}&ab=0 HTTP/1.1\r\nHost: {p.host}\r\nX-JSSDB: 1\r\nCookie: {s['bo']}\r\nContent-Length: 2000000\r\n\r\n".encode())
            [t.start() for t in threads]
            for _ in range(20):
                c.sendall(b"x" * 100_000)
                time.sleep(0.25)
            answer = c.recv(1000)
    except OSError as e:
        answer = repr(e).encode()
    stop.set()
    [t.join() for t in threads]
    [c.close() for c in opened]
    check("2.4.1 15.2.2", "a file that takes 5 seconds arrives while strangers take all places", b" 200 " in answer[:20], answer[:80])
    p.ask("POST", "/api/verwerfen", s["bo"], {"lieferung": waiting})
    for _ in range(50):
        if legit()[0] == 200:
            break
        time.sleep(0.5)
    random.seed(7)
    parts = [b"GET ", b"POST ", b"/api/planung", b"/", b" HTTP/1.1\r\n", b"\r\n", b"\r\n\r\n", b"Content-Length: ", b"5", b"99999999999999999999", b"-1", b"Host: " + p.host.encode(), b"X-JSSDB: 1", b"Cookie: ", s["adam"].encode(),
             b"%", b"%zz", b"=", b"&", b"\0", b"\xff\xfe", b"?", b"name=umsatzplan", "ü".encode()]
    begin, count = time.time(), 0

    def noise(_):
        return p.raw(b"".join(random.choice(parts) if random.random() < .9 else os.urandom(random.randrange(40)) for _ in range(random.randrange(1, 40))) + b"\r\n\r\n")
    with ThreadPoolExecutor(8) as pool:
        while time.time() - begin < 8:
            answers = list(pool.map(noise, range(64)))
            count += len(answers)
    check("16.5.3 16.5.4 1.4.1", f"alive after {count} random requests", legit()[0] == 200 and p.server.poll() is None)


def secrets(p, s, more):
    p.log.flush()
    texts = (p.folder / "log").read_text() + (p.project / "zugang" / "protokoll.jsonl").read_text()
    tokens = [c.split("=")[1] for c in s["adam"].split("; ")] + list(p.passwords.values()) + more
    check("16.2.5 14.2.4", "no password and no session in any log", not any(t in texts for t in tokens))
    check("16.5.4 16.5.3", "no crash in the log", "panicked" not in texts, texts[-400:])
    open_ = [str(f) for f in (p.project / "zugang").iterdir() if f.stat().st_mode & 0o077 and f.suffix in (".yaml", ".schluessel", ".jsonl")]
    check("13.3.2", "only the owner can read the secrets", not open_ and not (p.project / "zugang").stat().st_mode & 0o077, open_)
    check("11.4.2", "passwords are stored as Argon2id", (p.project / "zugang" / "nutzer.yaml").read_text().count("$argon2id$v=19$m=19456,t=2,p=1$") >= len(ROLES))


with tempfile.TemporaryDirectory(prefix="jssdb-attack-") as folder:
    p = Platform(Path(folder))
    try:
        sessions = {name: p.enter(name)[0] for name in ROLES}
        rights(p, sessions)
        more = watched(p, sessions)
        injection(p, sessions)
        http(p, sessions)
        encryption(p)
        floods(p, sessions)
        sign_in(p)
        secrets(p, {n: p.enter(n)[0] or sessions[n] for n in ["adam"]}, more)
    finally:
        p.server.kill()
        p.server.wait()
print(f"\n{held} held, {len(failures)} failed" + "".join(f"\n  {f}" for f in failures))
sys.exit(bool(failures))
