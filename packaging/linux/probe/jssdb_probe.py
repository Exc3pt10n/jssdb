#!/usr/bin/env python3
"""Long run and power cuts on a real server. How to use it, in German: ANLEITUNG.md in this folder.

Needs nothing but Python from 3.6 on, as Red Hat 8 has it (/usr/libexec/platform-python).

How it notices wrong figures: every delivery raises the same rows by the same amount, so each figure of each report is
A + g * B, where g is the number of the last delivery that was taken in. One answer must have one g in all its figures,
and not an older one than was confirmed before the question. Plan values only grow, and each is between what was
confirmed before the question and what was sent until the answer.
"""
import argparse, bisect, csv, glob, http.client, io, json, math, os, random, re, shlex, shutil, signal, socket, ssl
import subprocess, sys, tarfile, tempfile, threading, time, traceback, urllib.parse

PRODUCTS, REGIONS, GROUPS = 200, 16, 12
MONTHS = [y * 100 + m for y in (2026, 2027) for m in range(1, 13)]
PLANNED = MONTHS[12:]
RAISED = range(12, 15)  # the months that a delivery changes
RAISING = 250  # and the customers
SOME = range(4)  # the regions that people with the role `teil` may see
CONFIG = 'jssdb-probe.json'
PROJECTS, BACKUPS, SETTINGS = '/var/lib/jssdb', '/var/backups/jssdb', '/etc/jssdb'
SERVER = '/usr/local/sbin/jssdb-server'
UNIT = 'jssdb-dauerlauf'
LOOK = 3  # seconds between two questions of an open page for changes, as in app.js


def say(text):
    print(time.strftime('%d.%m. %H:%M:%S ') + text, flush=True)


def fail(text):
    sys.exit('Fehler: ' + text)


def run(command, **more):
    """Run a command, and end with what it says if it fails."""
    done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **more)
    if done.returncode:
        raise RuntimeError('%s: %s' % (' '.join(command), done.stdout.decode('utf-8', 'replace').strip()))
    return done.stdout.decode('utf-8', 'replace')


# ---- The data, and what every report must say ----

def region(k): return 'R%02d' % (k % REGIONS)
def group(p): return 'G%02d' % (p % GROUPS)
def product(p): return 'P%03d' % p


def rows(customers, months, g=0):
    """`kunde` buys an eighth of all products in each month: customer, product, month, cents, pieces."""
    for k in customers:
        for i in months:
            for p in range(k % 8, PRODUCTS, 8):
                yield k, p, i, ((k * 7 + p * 13 + i * 31) % 900 + 10 + g) * 100 + k % 100, (k + p) % 9 + 1 + g


def write_rows(out, which):
    out.write('kunde,produkt,monat,umsatz,menge\n')
    for k, p, i, cents, pieces in which:
        out.write('K%05d,P%03d,%d,%d.%02d,%d\n' % (k, p, MONTHS[i], cents // 100, cents % 100, pieces))


class Truth:
    """What reports say after delivery g: for each region, product and month (cents, pieces, rows that g raises)."""
    def __init__(self, customers):
        self.cube = {}
        for k, p, i, cents, pieces in rows(range(customers), range(len(MONTHS))):
            of = self.cube.setdefault((k % REGIONS, p, i), [0, 0, 0])
            of[0] += cents
            of[1] += pieces
            of[2] += k < RAISING and i in RAISED
        self.kept, self.lock = {}, threading.Lock()

    def of(self, rows, regions=None, groups=None, products=None):
        """Sums by the traits `rows`, of these regions, groups and products only."""
        asked = (rows, regions, groups, products)
        with self.lock:
            if asked in self.kept:
                return self.kept[asked]
        name = {'region': lambda r, p, i: region(r), 'produkt': lambda r, p, i: product(p), 'gruppe': lambda r, p, i: group(p), 'monat': lambda r, p, i: str(MONTHS[i])}
        by = [name[n] for n in rows]
        out = {}
        for (r, p, i), add in self.cube.items():
            if (regions is None or r in regions) and (groups is None or p % GROUPS in groups) and (products is None or p in products):
                of = out.setdefault(tuple(b(r, p, i) for b in by), [0, 0, 0])
                for n in range(3):
                    of[n] += add[n]
        # Those with random products would fill the memory in the course of days.
        if products is None:
            with self.lock:
                self.kept[asked] = out
        return out


def number(shown):
    """What a figure on the page says, without the comma."""
    digits = ''.join(c for c in shown if c.isdigit())
    return (-1 if '-' in shown or '\u2212' in shown else 1) * int(digits) if digits else None


class Wrong(Exception):
    """The platform said something that cannot be."""


class Noticed(Exception):
    """Something else that must not happen, such as a restart."""


class Deliveries:
    """Finds out after which delivery figures were computed."""
    def __init__(self, least, most):
        self.least, self.most, self.g, self.at = least, most, None, ''

    def see(self, where, value, base, step):
        value = value or 0
        if step == 0:
            if value != base:
                raise Wrong('%s: %s statt %s' % (where, value, base))
            return
        g, rest = divmod(value - base, step)
        if rest or not self.least <= g <= self.most:
            raise Wrong('%s: %s passt zu keiner Lieferung von %s bis %s (%s + Nummer * %s)' % (where, value, self.least, self.most, base, step))
        if self.g is not None and g != self.g:
            raise Wrong('%s hat den Stand von Lieferung %s, aber %s in derselben Antwort den von %s' % (where, g, self.at, self.g))
        self.g, self.at = g, where


def check_report(answer, want, deliveries, column=False):
    """Compare each figure of a report with what it must be."""
    across = [w if isinstance(w, str) else w[0] for w in answer['werte']] if column else [None]
    seen, total = set(), [0, 0, 0]
    for of in want.values():
        total = [a + b for a, b in zip(total, of)]
    sums = 0
    for line in answer['daten']:
        keys, cells, is_sum = line[0], line[1], line[2]
        sums += is_sum
        for at, over in enumerate(across):
            if is_sum:
                of = [sum(v[n] for k, v in want.items() if not column or k[-1] == over) for n in range(3)]
            else:
                key = tuple(keys) + ((over,) if column else ())
                of = want.get(key)
                if of is None:
                    if any(number(c) for c in cells[2 * at:2 * at + 2]):
                        raise Wrong('%s dürfte es nicht geben' % (key,))
                    continue
                seen.add(key)
            where = '%s %s' % ('Summe' if is_sum else ' '.join(keys), over or '')
            deliveries.see(where + ' Umsatz', number(cells[2 * at]), of[0], of[2] * 100)
            deliveries.see(where + ' Menge', number(cells[2 * at + 1]), of[1], of[2])
    missing = set(want) - seen
    if missing:
        raise Wrong('es fehlen %d Zeilen, zum Beispiel %s' % (len(missing), sorted(missing)[0]))


class Ledger:
    """What was confirmed, and what was sent and perhaps stored. Plan values in cents, by (product, column)."""
    def __init__(self):
        self.lock = threading.Lock()
        self.sure, self.maybe = {}, {}
        self.g_sure = self.g_maybe = 0
        self.confirmed = self.loads = self.corrected = 0

    def now(self):
        with self.lock:
            return dict(self.sure), dict(self.maybe), self.g_sure, self.g_maybe

    def correct(self, mask, before, after, corrected):
        """Go on from what is there after something was wrong, so that it is not reported again and again."""
        with self.lock:
            if self.corrected != corrected:
                return  # somebody else has done it meanwhile
            self.corrected += 1
            for row, line in enumerate(mask['daten']):
                for at, cell in enumerate(line[1]):
                    value, of = number(cell[1]) or 0, (row, at)
                    off = min(0, value - before[0].get(of, 0)) + max(0, value - after[1].get(of, 0))
                    if off:
                        self.sure[of], self.maybe[of] = self.sure.get(of, 0) + off, self.maybe.get(of, 0) + off

    def begin(self, mask, g):
        """Take what is there as given."""
        with self.lock:
            self.sure = {(row, at): number(cell[1]) or 0 for row, line in enumerate(mask['daten']) for at, cell in enumerate(line[1]) if number(cell[1])}
            self.maybe = dict(self.sure)
            self.g_sure = self.g_maybe = g


def check_mask(mask, truth, before, after):
    """Compare all actual and plan values of the planning. Returns the delivery that the actual ones are of."""
    actual = truth.of(('produkt', 'monat'))
    # What people entered comes first, because losing it is the worst.
    if [w[1] for w in mask['werte']] != [str(m) for m in PLANNED] or [line[0][0][1] for line in mask['daten']] != [product(p) for p in range(PRODUCTS)]:
        raise Wrong('die Planung hat andere Zeilen oder Spalten')
    deliveries, total = Deliveries(before[2], after[3]), 0
    down = [0] * len(PLANNED)
    for p, line in enumerate(mask['daten']):
        across = 0
        for at, cell in enumerate(line[1]):
            value, least, most = number(cell[1]) or 0, before[0].get((p, at), 0), after[1].get((p, at), 0)
            if not least <= value <= most:
                what = 'BESTÄTIGTE EINGABE FEHLT' if value < least else 'zu hoher Planwert'
                raise Wrong('%s: %s %s ist %s, bestätigt waren %s, gesendet %s (Cent)' % (what, product(p), PLANNED[at], value, least, most))
            across += value
            down[at] += value
        if (number(line[2][1]) or 0) != across:
            raise Wrong('die Plansumme von %s ist %s statt %s' % (product(p), line[2][1], across))
        total += across
    if [number(c[1]) or 0 for c in mask['summen']] != down or (number(mask['gesamt'][1]) or 0) != total:
        raise Wrong('die Plansummen unten passen nicht zu den Zeilen')
    for p, line in enumerate(mask['daten']):
        for at, cell in enumerate(line[1]):
            of = actual[(product(p), str(PLANNED[at]))]
            deliveries.see('Ist %s %s' % (product(p), PLANNED[at]), number(cell[0]), of[0], of[2] * 100)
    return deliveries.g


# ---- Talking to the platform ----

class Refused(Exception):
    def __init__(self, status, text):
        Exception.__init__(self, '%s %s' % (status, text[:300]))
        self.status = status


class Place:
    """Where the platform is, and how to get there."""
    def __init__(self, config, ca=None, tunnel=None):
        url = urllib.parse.urlsplit(config['adresse'])
        self.host, self.port = url.hostname, url.port or (443 if url.scheme == 'https' else 80)
        # Through a tunnel the port is another one here, but the platform wants to hear its own.
        self.name = '%s:%s' % (self.host, self.port) if url.port else self.host
        self.tls = None
        if url.scheme == 'https':
            self.tls = ssl.create_default_context(cafile=ca)
        self.tunnel = None
        if tunnel:
            with socket.socket() as s:
                s.bind(('127.0.0.1', 0))
                here = s.getsockname()[1]
            self.tunnel = ['ssh', '-N', '-o', 'BatchMode=yes', '-o', 'ExitOnForwardFailure=yes', '-o', 'ConnectTimeout=5', '-o', 'ServerAliveInterval=2', '-o', 'ServerAliveCountMax=3',
                           '-L', '127.0.0.1:%d:%s:%d' % (here, self.host, self.port)] + shlex.split(tunnel)
            self.host, self.port = '127.0.0.1', here
            threading.Thread(target=self.keep_tunnel, daemon=True).start()

    def keep_tunnel(self):
        while True:
            self.process = subprocess.Popen(self.tunnel, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            self.process.wait()
            time.sleep(1)

    def close(self):
        if self.tunnel:
            self.process.kill()

    def ask(self, method, path, values=(), cookie='', body=None, patience=120):
        """Returns what came back and a cookie if one was set."""
        sent = urllib.parse.urlencode(values)
        if method == 'GET' or body is not None:
            path, sent = path + '?' + sent, body or b''  # files come in the body alone
        kind = http.client.HTTPConnection if self.tls is None else http.client.HTTPSConnection
        more = {} if self.tls is None else {'context': self.tls}
        c = kind(self.host, self.port, timeout=patience, **more)
        try:
            c.request(method, path, sent, {'Host': self.name, 'X-JSSDB': '1', 'Cookie': cookie, 'Connection': 'close'})
            r = c.getresponse()
            text = r.read()
            if r.status != 200:
                raise Refused(r.status, text.decode('utf-8', 'replace'))
            return json.loads(text.decode()), (r.getheader('Set-Cookie') or '').split(';')[0]
        finally:
            c.close()


class Person:
    """Somebody with a page open."""
    def __init__(self, place, name, password, stays=True):
        self.place, self.name, self.password, self.cookie = place, name, password, ''
        self.stays = stays  # signs in again when the session has ended
        self.entering = threading.Lock()

    def sign_in(self, ended=''):
        """Once, also if several tiles find out at the same time that the session has ended."""
        with self.entering:
            if self.cookie == ended:
                self.cookie = self.place.ask('POST', '/api/anmelden', [('name', self.name), ('passwort', self.password)])[1]

    def ask(self, method, path, values=(), body=None, patience=120):
        if not self.cookie:
            self.sign_in()
        used = self.cookie
        try:
            return self.place.ask(method, path, values, used, body, patience)[0]
        except Refused as e:
            if e.status != 401 or not self.stays:
                raise
        # A session ends after twelve hours. Nothing was done without one.
        self.sign_in(used)
        return self.place.ask(method, path, values, self.cookie, body, patience)[0]

    def mask(self):
        return self.ask('GET', '/api/planung', [('name', 'absatz'), ('version', 'plan')])


def load(person, ledger, times=None):
    """Upload the next delivery and take it in, as on the page."""
    with ledger.lock:
        g = ledger.g_maybe = ledger.g_maybe + 1
    out = io.StringIO()
    write_rows(out, rows(range(RAISING), RAISED, g))
    data = out.getvalue().encode()
    began = time.time()
    name = 'verkauf_%06d_%d.csv' % (g, began)
    sent = person.ask('POST', '/api/hochladen', [('tabelle', 'verkauf_roh'), ('name', name), ('groesse', len(data))], body=b'')['lieferung']
    for at in range(0, len(data), 1 << 20):
        person.ask('POST', '/api/hochladen', [('lieferung', sent), ('ab', at)], body=data[at:at + (1 << 20)])
    seen = person.ask('POST', '/api/lieferung', [('lieferung', sent)], patience=600)['stand']
    person.ask('POST', '/api/lieferung', [('lieferung', sent), ('zustimmung', seen)], patience=600)
    with ledger.lock:
        ledger.g_sure = g
        ledger.loads += 1
    if times:
        times.add('Lieferung laden', time.time() - began)


def enter(person, ledger, cell, more, seen):
    """Raise a plan value by `more` cents. Returns the planning after it, or None if somebody else was faster."""
    with ledger.lock:
        ledger.maybe[cell] = ledger.maybe.get(cell, 0) + more
    new = (number(seen) or 0) + more
    try:
        answer = person.ask('POST', '/api/planung', [('name', 'absatz'), ('version', 'plan'), ('gesehen', seen), ('neu', '%d,%02d' % (new // 100, new % 100)),
                                                     ('merkmal', product(cell[0])), ('merkmal', PLANNED[cell[1]])])
    except (Refused, ConnectionRefusedError) as e:
        refused = isinstance(e, Refused)
        # Neither got as far as storing it. After anything else nobody knows.
        if not refused or e.status in (401, 409):
            with ledger.lock:
                ledger.maybe[cell] -= more
        if refused and e.status == 409:
            return None
        raise
    with ledger.lock:
        ledger.sure[cell] = ledger.sure.get(cell, 0) + more
        ledger.confirmed += 1
    shown = number(answer['maske']['daten'][cell[0]][1][cell[1]][1]) or 0
    # Of a value that others raise too, only the limits are known.
    if shown < new:
        raise Wrong('BESTÄTIGTE EINGABE FEHLT: nach der Eingabe von %s in %s %s zeigt die Planung %s (Cent)' % (new, product(cell[0]), PLANNED[cell[1]], shown))
    return answer['maske']


def state_of(person, truth):
    """Which delivery the reports are of. All of them must agree."""
    deliveries = Deliveries(0, 1 << 40)
    for name, by in (('verlauf', 'monat'), ('regionen', 'region'), ('gruppen', 'gruppe')):
        check_report(person.ask('GET', '/api/bericht', [('name', name)]), truth.of((by,)), deliveries)
    return deliveries.g


# ---- The project ----

def model(root, customers):
    def file(name, text):
        os.makedirs(os.path.dirname(os.path.join(root, name)), exist_ok=True)
        with open(os.path.join(root, name), 'w') as f:
            f.write(text)
    for name, kind, more in [('kunde', 'text', 'stammdaten: kunden\n'), ('region', 'text', ''), ('produkt', 'text', 'stammdaten: produkte\n'), ('gruppe', 'text', ''), ('monat', 'ganzzahl', 'erlaubt: monate\n')]:
        file('merkmale/%s.yaml' % name, 'merkmal: %s\ntyp: %s\n%s' % (name, kind, more))
    file('daten/kunden.csv', 'kunde,region\n' + ''.join('K%05d,%s\n' % (k, region(k)) for k in range(customers)))
    file('daten/produkte.csv', 'produkt,gruppe\n' + ''.join('%s,%s\n' % (product(p), group(p)) for p in range(PRODUCTS)))
    with open(os.path.join(root, 'daten/verkauf_000000.csv'), 'w') as f:
        write_rows(f, rows(range(customers), range(len(MONTHS))))
    for one, many, field in [('kunde', 'kunden', 'region'), ('produkt', 'produkte', 'gruppe')]:
        file('tabellen/%s_roh.yaml' % many, 'tabelle: %s_roh\nart: rohdaten\ndatei: daten/%s.csv\nfelder:\n  %s: text\n  %s: text\n' % (many, many, one, field))
        file('tabellen/%s.yaml' % many, 'tabelle: %s\nart: bestand\nschluessel: [%s]\nfelder: [%s]\naus: umrechnungen/%s.sql\n' % (many, one, field, many))
        file('umrechnungen/%s.sql' % many, 'SELECT %s, %s FROM %s_roh' % (one, field, many))
    file('tabellen/verkauf_roh.yaml', 'tabelle: verkauf_roh\nart: rohdaten\ndatei: daten/verkauf_*.csv\nfelder:\n  kunde: text\n  produkt: text\n  monat: ganzzahl\n  umsatz: dezimal(15,2)\n  menge: ganzzahl\n')
    file('tabellen/verkauf.yaml', 'tabelle: verkauf\nart: bestand\nschluessel: [kunde, produkt, monat]\nfelder: []\nkennzahlen:\n  umsatz: {typ: "dezimal(15,2)", aktualisieren: ueberschreiben, einheit: EUR}\n  menge: {typ: ganzzahl, aktualisieren: ueberschreiben}\naus: umrechnungen/verkauf.sql\n')
    file('umrechnungen/verkauf.sql', 'SELECT kunde, produkt, monat, umsatz, menge FROM verkauf_roh')
    file('sichten/sicht.yaml', 'sicht: sicht\nvereint: [verkauf]\n')
    for name, by, end in [('verlauf', 'monat', 'diagramm: linien\n'), ('regionen', 'region', 'diagramm: balken\n'), ('gruppen', 'gruppe', 'diagramm: balken\n'), ('produkte_bericht', 'produkt', '')]:
        more = ', '.join(m for m in ('region', 'gruppe', 'produkt', 'monat') if m != by)
        file('berichte/%s.yaml' % name, 'bericht: %s\nsicht: sicht\nzeilen: [%s]\nkennzahlen: [umsatz, menge]\naufriss: [%s]\n%s' % (name, by, more, end))
    file('uebersichten/start.yaml', 'uebersicht: start\nfilter: [region]\nkacheln:\n  - {bericht: gruppen, als: zahl}\n  - verlauf\n  - regionen\n  - gruppen\n')
    file('planungen/absatz.yaml', 'planung: absatz\nbasis: sicht\nmerkmale: [produkt, monat]\nkennzahl: umsatz\nversionen: [plan]\nzeigen: {von: 202701, bis: 202712}\n')
    file('rollen/teil.yaml', 'rolle: teil\nberichte: [verlauf, regionen, gruppen, produkte_bericht]\nwerte: {region: [%s]}\n' % ', '.join(region(r) for r in SOME))


def is_part(i):
    """Whether person number i may see some regions only. Every fifth one plans, and sees everything."""
    return i % 5 in (1, 2)


def as_account(command, **more):
    # Never touch projects as root: a link in there could lead to files of the system.
    return run(['runuser', '-u', 'jssdb', '--'] + command, cwd=PROJECTS, **more)


def need_root():
    if not hasattr(os, 'geteuid') or os.geteuid() != 0:
        fail('dieser Befehl läuft nur als root auf dem Server')
    if not os.path.exists(SERVER):
        fail('%s fehlt. Installiere zuerst das Paket für Linux-Server' % SERVER)


def write_private(path, text):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), 'w') as f:
        f.write(text)


def set_up(a):
    need_root()
    name = a.projekt
    if not re.match('^[a-z0-9][a-z0-9_-]*$', name):
        fail('der Name eines Projekts besteht aus kleinen Buchstaben, Ziffern, - und _')
    home = os.path.join(PROJECTS, name)
    if os.path.lexists(home) or os.path.lexists('%s/%s.conf' % (SETTINGS, name)) or os.path.exists(a.zugang):
        fail("'%s' oder %s gibt es schon. Nimm mit --projekt einen anderen Namen, oder entferne es mit: entfernen" % (name, a.zugang))
    if a.kunden < RAISING or a.kunden > 99999:
        fail('--kunden geht von %d bis 99999' % RAISING)
    say('Erfundene Daten schreiben: %d Zeilen' % (a.kunden * 600))
    with tempfile.TemporaryDirectory() as made:
        model(made, a.kunden)
        as_account(['mkdir', '-m', '700', name])
        pack = os.path.join(made, 'probe.tar')
        with tarfile.open(pack, 'w') as t:
            for part in sorted(os.listdir(made)):
                if part != 'probe.tar':
                    t.add(os.path.join(made, part), part)
        with open(pack, 'rb') as t:
            as_account(['tar', '-x', '--no-same-owner', '-C', name], stdin=t)
    say('Laden')
    run([SERVER, 'app', 'ausfuehren', name])
    said = run([SERVER, 'app', 'nutzer', name, 'u0', '--rollen', 'alles'])
    password = re.search(r'Passwort: (\S+)', said).group(1)
    users = home + '/zugang/nutzer.yaml'
    text = as_account(['cat', users])
    line = next(l for l in text.splitlines() if '"u0"' in l)
    # The same password for all, because making one takes time on purpose.
    everybody = [line] + [line.replace('"u0"', '"u%d"' % i).replace('alles', 'teil' if is_part(i) else 'alles') for i in range(1, a.leute + 1)]
    as_account(['sh', '-c', 'umask 077; cat > "$0"', users], input=text.replace(line, '\n'.join(everybody)).encode())
    say(run([SERVER, 'projekt', name]).strip())
    port = re.search(r'--port (\d+)', open('%s/%s.conf' % (SETTINGS, name)).read()).group(1)
    write_private(a.zugang, json.dumps({'projekt': name, 'adresse': 'http://127.0.0.1:' + port, 'passwort': password, 'kunden': a.kunden, 'leute': a.leute}, indent=1) + '\n')
    # The model and the data were only copied. A power cut soon after this must not take them.
    os.sync()
    say('Fertig. Adresse und Passwort der erfundenen Nutzer stehen in %s' % a.zugang)


def remove(a):
    need_root()
    name = config_of(a)['projekt']
    if not a.ja:
        fail("das löscht das Projekt '%s' mit allen Daten und Sicherungen. Mit --ja geschieht es" % name)
    subprocess.call(['systemctl', 'disable', '-q', '--now', 'jssdb@' + name])
    as_account(['rm', '-rf', os.path.join(PROJECTS, name)] + all_backups(name, True) + all_series(name))
    os.remove('%s/%s.conf' % (SETTINGS, name))
    os.remove(a.zugang)
    say("'%s' ist gelöscht. Die Ergebnisse bleiben" % name)


def config_of(a):
    try:
        with open(a.zugang) as f:
            return json.load(f)
    except OSError as e:
        fail('%s. Die Datei schreibt: einrichten' % e)


# ---- People at work ----

class Times:
    """How long answers took, in steps of 10 %, so that days need no more room than minutes."""
    def __init__(self):
        self.lock, self.all = threading.Lock(), {}

    def add(self, what, seconds):
        step = int(math.log(max(seconds, 1e-4) * 1e4, 1.1))
        with self.lock:
            of = self.all.setdefault(what, [{}, 0.0])
            of[0][step] = of[0].get(step, 0) + 1
            of[1] = max(of[1], seconds)

    def table(self):
        out = ['%-22s%10s%10s%10s%10s  (Millisekunden)' % ('', 'Anzahl', 'Mitte', '95 %', 'längste')]
        with self.lock:
            for what, (steps, most) in sorted(self.all.items()):
                n = sum(steps.values())
                out.append('%-22s%10d%10.0f%10.0f%10.0f' % (what, n, share(steps, n * 0.5), share(steps, n * 0.95), most * 1000))
        return out


def share(steps, n):
    for step in sorted(steps):
        n -= steps[step]
        if n <= 0:
            return 1.1 ** (step + 0.5) / 10
    return 0.0


class Work:
    """What all people share."""
    def __init__(self, place, truth, ledger, folder):
        self.place, self.truth, self.ledger, self.folder = place, truth, ledger, folder
        self.times, self.stop, self.lock = Times(), threading.Event(), threading.Lock()
        self.wrong, self.errors, self.kinds = 0, 0, {}

    def note(self, what, error):
        """Write down something that went wrong."""
        wrong = isinstance(error, Wrong)
        text = '%s %s: %s: %s' % (time.strftime('%Y-%m-%d %H:%M:%S'), 'FALSCH' if wrong else 'Fehler', what, str(error) or type(error).__name__)
        if not isinstance(error, (Wrong, Noticed, Refused, RuntimeError, OSError, http.client.HTTPException)):
            text += '\n' + traceback.format_exc()
        with self.lock:
            self.wrong, self.errors = self.wrong + wrong, self.errors + (not wrong)
            kind = re.sub(r'\d+', '#', text[20:])[:160]
            self.kinds[kind] = n = self.kinds.get(kind, 0) + 1
            # A server that is down for hours must not fill the disk.
            if n <= 200:
                with open(os.path.join(self.folder, 'fehler.txt'), 'a') as f:
                    f.write(text + '\n')
        if n <= 3:
            say(text[20:])

    def timed(self, what, ask):
        began = time.time()
        answer = ask()
        self.times.add(what, time.time() - began)
        return answer

    def attempt(self, what, do):
        """Returns what `do` does, or None if that went wrong."""
        try:
            return do()
        except Exception as e:
            self.note(what, e)
            self.stop.wait(1)
            return None

    def rest(self, person, page, pause):
        """Wait until the next click, while the page goes on asking for changes."""
        end = time.time() + pause
        while not self.stop.is_set() and time.time() < end:
            if self.stop.wait(min(LOOK, max(0, end - time.time()))) or time.time() >= end:
                return
            self.attempt('nach Änderungen fragen', lambda: self.timed('nach Änderungen fragen', lambda: person.ask('GET', '/api/zustand', page)))


def click(mean):
    return min(max(random.expovariate(1 / mean), mean / 16), mean * 4)


def checked(work, person, what, path, values, want, column=False):
    """Ask for a report and compare it."""
    def do():
        least = work.ledger.now()[2]
        answer = work.timed(what, lambda: person.ask('GET', path, values))
        deliveries = Deliveries(least, work.ledger.now()[3])
        if path == '/api/gesamt':
            total = [sum(v[n] for v in want.values()) for n in range(3)]
            figures = [number(s[1]) for s in answer['summen']]
            # Of nothing there is no sum, for example if somebody may not see any row with these products.
            if not want and not figures:
                return
            if len(figures) != 2:
                raise Wrong('zwei Summen erwartet: %s' % answer)
            deliveries.see('Umsatz', figures[0], total[0], total[2] * 100)
            deliveries.see('Menge', figures[1], total[1], total[2])
        else:
            check_report(answer, want, deliveries, column)
    def said():
        try:
            do()
        except Wrong as e:
            raise Wrong('%s %s %s: %s' % (person.name, path, urllib.parse.unquote_plus(urllib.parse.urlencode(values)), e))
    work.attempt(what, said)


def reads(work, person, regions, pause):
    """Look at the overview and drill down. `regions` are those that this person may see, None for all."""
    work.stop.wait(random.uniform(0, pause))
    while not work.stop.is_set():
        filters, only, products = [], regions, None
        which = random.random()
        if which < 0.35:
            r = random.choice(regions or range(REGIONS))
            filters, only = [('filter', 'region'), ('wert', region(r))], (r,)
        elif which < 0.6:
            # Nobody else has asked for these, so the answer is not there yet.
            products = tuple(sorted(random.sample(range(PRODUCTS), 5)))
            filters = [('filter', 'produkt')] + [('wert', product(p)) for p in products]
        # The overview: all tiles at once, as a browser does.
        began = time.time()
        tiles = [threading.Thread(target=checked, args=(work, person, 'eine Kachel', path, [('name', name)] + filters, work.truth.of((by,), only, None, products)))
                 for path, name, by in (('/api/gesamt', 'gruppen', 'gruppe'), ('/api/bericht', 'verlauf', 'monat'), ('/api/bericht', 'regionen', 'region'), ('/api/bericht', 'gruppen', 'gruppe'))]
        for t in tiles:
            t.start()
        for t in tiles:
            t.join()
        work.times.add('ganze Übersicht', time.time() - began)
        work.rest(person, [('bericht', n) for n in ('gruppen', 'verlauf', 'regionen', 'gruppen')], click(pause))
        g = random.randrange(GROUPS)
        if not work.stop.is_set():
            checked(work, person, 'Bericht', '/api/bericht', [('name', 'produkte_bericht'), ('filter', 'gruppe'), ('wert', 'G%02d' % g)] + (filters if products is None else []), work.truth.of(('produkt',), only, (g,)))
            work.rest(person, [('bericht', 'produkte_bericht')], click(pause))
        if not work.stop.is_set():
            checked(work, person, 'Bericht', '/api/bericht', [('name', 'verlauf'), ('zeile', 'monat'), ('spalte', 'gruppe')] + filters, work.truth.of(('monat', 'gruppe'), only, None, products), True)
            work.rest(person, [('bericht', 'verlauf')], click(pause))


def plans(work, person, own, pause, shared):
    """Raise the values of a product of one's own, which nobody else changes, and some that many like."""
    work.stop.wait(random.uniform(0, pause))
    ledger = work.ledger

    def look():
        corrected, before = ledger.corrected, ledger.now()
        mask = work.timed('Planung öffnen', person.mask)
        after = ledger.now()
        try:
            check_mask(mask, work.truth, before, after)
        except Wrong:
            ledger.correct(mask, before, after, corrected)
            raise
        # Of an entry without an answer it shows now whether it was stored. Nobody else changes this product.
        with ledger.lock:
            for at in range(len(PLANNED)):
                if (own, at) in ledger.maybe:
                    ledger.sure[own, at] = ledger.maybe[own, at] = number(mask['daten'][own][1][at][1]) or 0
        return mask

    mask, looked = None, 0
    while not work.stop.is_set():
        # Every answer to an entry has all values too, but checking each takes time that the people need.
        if mask is None or time.time() > looked + 60:
            mask, looked = work.attempt('Planung öffnen', look), time.time()
            if mask is None:
                continue
        work.rest(person, [('planung', 'absatz')], click(pause))
        if work.stop.is_set():
            return
        common = shared and random.random() < 0.2
        cell = (random.randrange(2), random.randrange(2)) if common else (own, random.randrange(len(PLANNED)))

        def do():
            new = work.timed('Eingabe', lambda: enter(person, ledger, cell, random.randrange(100, 1000), mask['daten'][cell[0]][1][cell[1]][1]))
            if new is None and not common:
                raise Wrong('die Eingabe in %s wurde abgelehnt, obwohl niemand sonst diesen Wert ändert' % product(own))
            if new is None:
                work.times.add('(andere waren schneller)', 0)
            return new
        mask = work.attempt('Eingabe', do)


def start_people(work, config, count, pause, shared=True, planners=5, stays=True):
    """One of `planners` plans, the others read."""
    threads = []
    people = [i for i in range(1, config['leute'] + 1) if planners > 1 or not is_part(i)][:count]
    for at, i in enumerate(people):
        person = Person(work.place, 'u%d' % i, config['passwort'], stays)
        if (at + 1) % planners == 0:
            # The first products belong to everybody.
            do = lambda person=person, own=10 + at // planners: plans(work, person, own, pause, shared)
        else:
            do = lambda person=person, part=is_part(i): reads(work, person, tuple(SOME) if part else None, pause)
        threads.append(threading.Thread(target=do, daemon=True))
    for t in threads:
        t.start()
    return threads


def begin(place, config):
    """Sign in the one who loads, and take what is there as given."""
    say('Ausrechnen, was die Berichte zeigen müssen')
    truth, ledger = Truth(config['kunden']), Ledger()
    chief = Person(place, 'u0', config['passwort'])
    mask, g = chief.mask(), state_of(chief, truth)
    ledger.begin(mask, g)
    check_mask(mask, truth, ledger.now(), ledger.now())
    return truth, ledger, chief


# ---- Backups ----

def all_backups(name, unfinished=False):
    """Folders of backups of the project, the oldest first."""
    found = glob.glob('%s/%s-*' % (BACKUPS, glob.escape(name)))
    return sorted(f for f in found if re.match(r'^-\d{4}-\d\d-\d\d-\d{6}' + (r'(\.unfertig)?$' if unfinished else '$'), os.path.basename(f)[len(name):]))


def all_series(name):
    """Folders with the states that JSSDB saves every few minutes. There are several if the project was set up anew."""
    found = glob.glob('%s/%s-laufend*' % (BACKUPS, glob.escape(name)))
    return sorted(f for f in found if re.match(r'^-laufend(-\d+)?$', os.path.basename(f)[len(name):]))


def all_points(name):
    """These states, the oldest first."""
    found = [p for s in all_series(name) for p in glob.glob(glob.escape(s) + '/staende/*.stand')]
    return sorted((p for p in found if re.match(r'^\d{4}-\d\d-\d\d-\d{6}\.stand$', os.path.basename(p))), key=os.path.basename)


def label(backup):
    return ('Stand %s' if backup.endswith('.stand') else 'Sicherung %s') % os.path.basename(backup).replace('.stand', '')


def made_at(backup):
    import calendar
    return calendar.timegm(time.strptime(re.search(r'\d{4}-\d\d-\d\d-\d{6}', os.path.basename(backup)).group(0), '%Y-%m-%d-%H%M%S'))


def try_backup(backup, config, truth, least=None, most=None):
    """Restore a backup beside the project, start it and compare its figures. Without limits it must only agree with itself."""
    name = '%s-aus-sicherung-%d' % (config['projekt'], os.getpid())
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        port = s.getsockname()[1]
    process = None
    try:
        if backup.endswith('.stand'):
            moment = time.strftime('%Y-%m-%d %H:%M:%S', time.localtime(made_at(backup)))
            run([SERVER, 'app', 'wiederherstellen', os.path.dirname(os.path.dirname(backup)), name, '--zeitpunkt', moment])
        else:
            run([SERVER, 'app', 'wiederherstellen', backup, name])
        process = subprocess.Popen(['runuser', '-u', 'jssdb', '--', '/opt/jssdb/aktuell/bin/jssdb', 'app', 'starten', name, '--port', str(port)], cwd=PROJECTS, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        place = Place({'adresse': 'http://127.0.0.1:%d' % port})
        for _ in range(600):
            if process.poll() is not None:
                raise Wrong('die Sicherung startet nicht: ' + process.stdout.read().decode('utf-8', 'replace')[-500:])
            try:
                socket.create_connection(('127.0.0.1', port), 1).close()
                break
            except OSError:
                time.sleep(0.2)
        person = Person(place, 'u0', config['passwort'])
        mask, g = person.mask(), state_of(person, truth)
        if least is None:
            own = Ledger()
            own.begin(mask, g)
            least = most = own.now()
        check_mask(mask, truth, least, most)
        if not least[2] <= g <= most[3]:
            raise Wrong('die Sicherung hat den Stand von Lieferung %s, erwartet waren %s bis %s' % (g, least[2], most[3]))
        return g
    except Wrong as e:
        raise Wrong('%s: %s' % (label(backup), e))
    finally:
        if process is not None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            process.stdout.close()
        as_account(['rm', '-rf', os.path.join(PROJECTS, name)])


def try_backups(a):
    need_root()
    config = config_of(a)
    points = all_points(config['projekt'])
    # Some of them, from the first to the last. There may be hundreds.
    found = all_backups(config['projekt']) + sorted({points[i * (len(points) - 1) // 11] for i in range(12)} if points else [])
    if not found:
        fail("von '%s' gibt es in %s noch keine Sicherung" % (config['projekt'], BACKUPS))
    truth, bad = Truth(config['kunden']), 0
    for backup in found:
        try:
            say('%s: in Ordnung, mit Lieferung %s' % (label(backup), try_backup(backup, config, truth)))
        except Exception as e:
            bad += 1
            say('FEHLER: %s' % e)
    say('%d Sicherungen wiederhergestellt und nachgerechnet, %d davon falsch. Laufende Stände gibt es %d, geprüft sind höchstens 12' % (len(found), bad, len(points)))
    sys.exit(bad > 0)


# ---- The long run ----

class Watch:
    """Looks after the service: memory, restarts, messages, backups."""
    def __init__(self, work, config, every, oldest_point, test_every):
        self.work, self.config, self.every, self.oldest_point, self.test_every = work, config, every, oldest_point, test_every
        self.name = config['projekt']
        self.began = time.time()
        self.first = self.service()
        self.samples, self.restarts, self.limits, self.snapshots = [], 0, {}, []
        self.old = set(all_backups(self.name) + all_points(self.name))
        # The longest time without a new state, and the kinds that are late just now.
        self.longest, self.late = 0, set()
        self.made, self.tested, self.messages = set(), [], []
        self.last_pid = self.first[0]
        if not self.last_pid:
            fail("der Dienst jssdb@%s läuft nicht" % self.name)

    def service(self):
        said = run(['systemctl', 'show', '-p', 'MainPID', '-p', 'NRestarts', 'jssdb@' + self.name])
        value = dict(l.split('=', 1) for l in said.split())
        return int(value.get('MainPID') or 0), int(value.get('NRestarts') or 0)

    def sample(self):
        """Write down memory and so on. Notices when the process is another one."""
        pid = self.service()[0]
        if pid != self.last_pid:
            if pid:
                self.restarts += 1
                self.work.note('Dienst', Noticed('JSSDB ist neu gestartet, Prozess %s statt %s' % (pid, self.last_pid)))
                self.last_pid = pid
            else:
                return
        try:
            with open('/proc/%d/status' % pid) as f:
                of = dict(l.split(':', 1) for l in f)
            files = len(os.listdir('/proc/%d/fd' % pid))
        except OSError:
            return  # ended just now, and noticed next time
        mb = lambda n: int(of[n].split()[0]) / 1024 if n in of else 0.0
        disk = int(as_account(['du', '-sk', os.path.join(PROJECTS, self.name)]).split()[0]) / 1024
        free = shutil.disk_usage(PROJECTS).free / (1 << 20)
        one = (time.time() - self.began, mb('RssAnon'), mb('VmRSS'), mb('VmHWM'), int(of['Threads']), files, disk, free)
        self.samples.append(one)
        w = self.work
        with open(os.path.join(w.folder, 'messwerte.csv'), 'a') as f:
            line = csv.writer(f, delimiter=';', lineterminator='\n')
            if len(self.samples) == 1:
                line.writerow(['Zeit', 'Speicher MB', 'mit Dateien MB', 'höchstens MB', 'Threads', 'offene Dateien', 'Projekt MB', 'frei MB', 'Eingaben', 'Lieferungen', 'falsch', 'Fehler'])
            line.writerow([time.strftime('%Y-%m-%d %H:%M:%S')] + [round(x) for x in one[1:]] + [w.ledger.confirmed, w.ledger.loads, w.wrong, w.errors])

    def growth(self):
        """Memory in the second and in the last third of the time. In the first one the caches fill."""
        if len(self.samples) < 9:
            return None
        end = self.samples[-1][0]
        middle = lambda a, b: sorted(s[1] for s in self.samples if a * end <= s[0] <= b * end)
        one, two = middle(1 / 3, 2 / 3), middle(2 / 3, 1)
        if not one or not two:
            return None
        one, two = one[len(one) // 2], two[len(two) // 2]
        return one, two, two > one * 1.1 and two > one + 20

    def look_at_backups(self):
        """Remember for each new backup what it has to hold, as soon as it begins."""
        now = time.time()
        self.snapshots = [s for s in self.snapshots if s[0] > now - 3600] + [(now, self.work.ledger.now())]
        for path in all_backups(self.name, True) + all_points(self.name):
            path = path.replace('.unfertig', '')
            if path in self.old or path in self.limits:
                continue
            at = [s[0] for s in self.snapshots]
            # The name is in whole seconds.
            before, after = bisect.bisect_right(at, made_at(path) - 2) - 1, bisect.bisect_left(at, made_at(path) + 3)
            if after < len(at):
                self.limits[path] = (self.snapshots[before][1], self.snapshots[after][1]) if before >= 0 else None

    def look_for_late(self):
        now, backups, points = time.time(), all_backups(self.name), all_points(self.name)
        self.made |= set(backups + points) - self.old
        ages = {}
        for found, most, what in ((backups, self.every + 10, 'die letzte tägliche Sicherung'), (points, self.oldest_point, 'der letzte laufende Stand')):
            ages[what] = now - max([self.began] + [made_at(b) for b in found[-1:]])
            late = most > 0 and ages[what] > most * 60
            if late and what not in self.late:
                self.work.note('Sicherung', Noticed('%s ist älter als %d Minuten, obwohl Leute planen' % (what, most)))
            (self.late.add if late else self.late.discard)(what)
        self.longest = max(self.longest, ages['der letzte laufende Stand'])

    def test_backup(self, found):
        """Try the newest of these, if that was not done yet. Says whether it was done now."""
        path = found[-1] if found else None
        limits = self.limits.get(path)
        if path in self.tested or not limits:
            return False
        say('%s probeweise wiederherstellen' % label(path))
        began = time.time()
        if self.work.attempt('Sicherung', lambda: try_backup(path, self.config, self.work.truth, *limits)) is not None:
            self.work.times.add('Stand zurückholen' if path.endswith('.stand') else 'Sicherung zurückholen', time.time() - began)
            self.tested.append(path)
        # Older ones are not tried any more.
        self.limits = {p: l if p in found[-1:] or p not in found else None for p, l in self.limits.items()}
        return True

    def read_messages(self):
        said = run(['journalctl', '-u', 'jssdb@' + self.name, '--since', '@%d' % self.began, '-o', 'cat', '--no-pager'])
        self.messages = [l for l in said.splitlines() if re.search('fehl|fehler|beschädigt|panick|abgestürzt|killed|core', l, re.I)]

    def keep(self):
        next_sample = next_report = 0
        next_test = {all_backups: 0, all_points: 0}
        while not self.work.stop.is_set():
            try:
                now = time.time()
                self.look_at_backups()
                if now >= next_sample:
                    self.sample()
                    self.look_for_late()
                    next_sample = now + 60
                for kind in next_test:
                    if now >= next_test[kind] and self.test_backup(kind(self.name)):
                        next_test[kind] = now + self.test_every * 3600
                if now >= next_report:
                    self.read_messages()
                    self.report(None)
                    next_report = now + 300
            except Exception as e:
                self.work.note('Aufsicht', e)
            self.work.stop.wait(3)

    def report(self, ended):
        """Write the report. `ended` says whether all planned time has passed, None while it runs."""
        w, hours = self.work, (time.time() - self.began) / 3600
        whole = lambda paths: sum(not p.endswith('.stand') for p in paths)
        grown = self.growth()
        faults = []
        if w.wrong:
            faults.append('%d falsche Antworten' % w.wrong)
        if self.restarts:
            faults.append('%d Neustarts' % self.restarts)
        if w.errors:
            faults.append('%d Fehler' % w.errors)
        if self.messages:
            faults.append('%d auffällige Meldungen im Log' % len(self.messages))
        if grown and grown[2]:
            faults.append('der Speicher wächst')
        if ended is not None and not self.tested:
            faults.append('keine Sicherung wurde geprüft')
        if ended is False:
            faults.append('vorzeitig beendet')
        verdict = 'NICHT BESTANDEN: ' + ', '.join(faults) if faults else 'BESTANDEN' if ended else 'bisher in Ordnung'
        if ended is None:
            verdict = 'Läuft noch. ' + (verdict if not faults else 'BEFUND: ' + ', '.join(faults))
        out = [verdict, '', 'Begonnen %s, Stand %s, %.1f Stunden' % (time.strftime('%d.%m.%Y %H:%M', time.localtime(self.began)), time.strftime('%d.%m.%Y %H:%M'), hours),
               run(['/opt/jssdb/aktuell/bin/jssdb', 'version']).strip(),
               '%d Eingaben bestätigt, %d Lieferungen geladen' % (w.ledger.confirmed, w.ledger.loads),
               '%d tägliche Sicherungen gemacht, %d davon wiederhergestellt und nachgerechnet' % (whole(self.made), whole(self.tested)),
               '%d laufende Stände gemacht, %d davon wiederhergestellt und nachgerechnet, längster Abstand %.0f Minuten' % (
                   len(self.made) - whole(self.made), len(self.tested) - whole(self.tested), self.longest / 60)]
        if grown:
            out.append('Speicher in der Mitte des Laufs %.0f MB, am Ende %.0f MB' % grown[:2])
        out += ['', 'Stunde   Speicher MB  höchstens  Threads  Dateien  Projekt MB  frei MB']
        hour = {}
        for s in self.samples:
            hour.setdefault(int(s[0] // 3600), []).append(s)
        for h, of in sorted(hour.items()):
            m = of[len(of) // 2]
            out.append('%6d%14.0f%11.0f%9d%9d%12.0f%9.0f' % (h + 1, sorted(s[1] for s in of)[len(of) // 2], max(s[2] for s in of), m[4], m[5], of[-1][6], of[-1][7]))
        out += [''] + w.times.table()
        if w.kinds:
            out += ['', 'Was schiefging (Einzelheiten in fehler.txt):'] + ['%6d mal %s' % (n, k) for k, n in sorted(w.kinds.items(), key=lambda x: -x[1])[:20]]
        if self.messages:
            out += ['', 'Meldungen von JSSDB:'] + self.messages[-20:]
        path = os.path.join(w.folder, 'bericht.txt')
        with open(path + '.neu', 'w') as f:
            f.write('\n'.join(out) + '\n')
        os.replace(path + '.neu', path)
        return not faults, out


def results(a, kind):
    folder = os.path.join(a.ergebnisse, kind + time.strftime('-%Y-%m-%d-%H%M%S'))
    os.makedirs(folder)
    return folder


def enough_files(people):
    try:
        import resource
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        resource.setrlimit(resource.RLIMIT_NOFILE, (min(hard, max(soft, people * 8 + 100)), hard))
    except (ImportError, ValueError):
        pass  # Windows has no such limit
    threading.stack_size(1 << 19)


def long_run(a):
    need_root()
    config = config_of(a)
    people = a.leute or config['leute']
    if people > config['leute'] or people // 5 > PRODUCTS - 10:
        fail('so viele Nutzer gibt es nicht, höchstens %d' % min(config['leute'], (PRODUCTS - 10) * 5))
    if a.dienst:
        more = ['--stunden', str(a.stunden), '--leute', str(people), '--laden-minuten', str(a.laden_minuten), '--sicherung-minuten', str(a.sicherung_minuten), '--stand-minuten', str(a.stand_minuten), '--pruefen-stunden', str(a.pruefen_stunden), '--pause', str(a.pause)]
        run(['systemd-run', '--unit', UNIT, '--collect', sys.executable, '-u', os.path.abspath(__file__), '--zugang', os.path.abspath(a.zugang), '--ergebnisse', os.path.abspath(a.ergebnisse), 'dauerlauf'] + more)
        say('Der Dauerlauf läuft jetzt im Hintergrund, auch wenn du dich abmeldest.\nStand zeigen: %s %s stand\nVorzeitig beenden: systemctl stop %s' % (sys.executable, os.path.abspath(__file__), UNIT))
        return
    enough_files(people)
    place = Place(config)
    truth, ledger, chief = begin(place, config)
    work = Work(place, truth, ledger, results(a, 'dauerlauf'))
    watch = Watch(work, config, a.sicherung_minuten, a.stand_minuten, a.pruefen_stunden)
    signal.signal(signal.SIGTERM, lambda *_: work.stop.set())
    signal.signal(signal.SIGINT, lambda *_: work.stop.set())
    say('%d Leute arbeiten %s Stunden lang. Ergebnisse: %s' % (people, a.stunden, work.folder))
    threads = start_people(work, config, people, a.pause)
    keeper = threading.Thread(target=watch.keep, daemon=True)
    keeper.start()
    end, next_load = watch.began + a.stunden * 3600, time.time() + min(30, a.laden_minuten * 60)
    while time.time() < end and not work.stop.wait(min(1, max(0, end - time.time()))):
        if time.time() >= next_load:
            work.attempt('Lieferung laden', lambda: load(chief, ledger, work.times))
            next_load = max(time.time(), next_load + a.laden_minuten * 60)
    complete = time.time() >= end
    work.stop.set()
    say('Alle hören auf, letzte Prüfung')
    for t in threads:
        t.join(150)
    # A backup may be on trial just now. Long enough for big ones, but systemd kills after 90 seconds if stopped.
    keeper.join(900 if complete else 45)

    def last():
        now = ledger.now()
        check_mask(chief.mask(), truth, now, now)
        g = state_of(chief, truth)
        if not now[2] <= g <= now[3]:
            raise Wrong('die Berichte haben den Stand von Lieferung %s, bestätigt ist %s' % (g, now[2]))
    work.attempt('letzte Prüfung', last)
    watch.read_messages()
    fine, out = watch.report(complete)
    print('\n'.join(out), flush=True)
    sys.exit(not fine)


def show(a):
    found = sorted(glob.glob(os.path.join(a.ergebnisse, '*', 'bericht.txt')), key=os.path.getmtime)
    if not found:
        fail('in %s gibt es noch keinen Bericht' % a.ergebnisse)
    print(found[-1] + '\n')
    with open(found[-1]) as f:
        print(f.read(), end='')


# ---- Power cuts ----

def reachable(place):
    """Whether the platform answers. Ready only if it does so to a question, not just to a connection."""
    try:
        place.ask('GET', '/api/anmeldung', patience=5)
        return True
    except (OSError, http.client.HTTPException, Refused, ValueError):
        return False


def wait_until(what, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if what():
            return True
        time.sleep(0.5)
    return False


class Cut(Exception):
    """The run cannot go on."""


def one_cut(a, number_, config, place, truth, ledger, folder):
    """People work, the power goes, and then everything confirmed must be there. Returns a line for the report."""
    work = Work(place, truth, ledger, folder)
    # What the platform says while the power goes is no fault of it. The figures before and afterwards count.
    said, work.note = [], lambda what, e: (said.append((what, e)), work.stop.wait(0.2))
    # Sessions end with the process of the platform. Nobody goes on after that, or it would be unclear what was there.
    chief = Person(place, 'u0', config['passwort'], False)
    chief.sign_in(chief.cookie)
    confirmed, loads = ledger.confirmed, ledger.loads
    threads = start_people(work, config, a.leute, a.pause, shared=False, planners=1, stays=False)

    def loading():
        while not work.stop.wait(random.uniform(0.2, 1) * a.laden_sekunden):
            work.attempt('Lieferung laden', lambda: load(chief, ledger))
    threads.append(threading.Thread(target=loading, daemon=True))
    threads[-1].start()
    time.sleep(random.uniform(a.von, a.bis))
    if ledger.confirmed == confirmed:
        work.stop.set()
        raise Cut('niemand konnte etwas eingeben. %s' % (said[0][1] if said else ''))
    early = [e for _, e in said if isinstance(e, Refused)]
    if early:
        raise Cut('schon vor dem Ausfall hat der Server Anfragen abgelehnt: %s' % early[0])
    if a.aus or a.neustart:
        say('%d. Ausfall: %s' % (number_, a.aus or 'sofortiger Neustart'))
        # The kernel starts the machine anew at once, without writing what is still in memory.
        command = a.aus or ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5'] + shlex.split(a.tunnel) + ['echo b > /proc/sysrq-trigger']
        off = subprocess.Popen(command, shell=bool(a.aus), stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        gone = wait_until(lambda: not reachable(place) or not still_in(chief), 120)
        if off.poll() is None:
            off.terminate()
    else:
        say('%d. Ausfall: JETZT DEN STROM TRENNEN. Ich warte, bis der Server weg ist.\a' % number_)
        gone = wait_until(lambda: not reachable(place), 3600)
    down = time.time()
    if not gone:
        work.stop.set()
        raise Cut('der Server ist nicht ausgefallen')
    time.sleep(1)
    work.stop.set()
    if a.an:
        time.sleep(a.aus_sekunden)
        subprocess.call(a.an, shell=True, stdin=subprocess.DEVNULL)
    elif not a.aus and not a.neustart:
        say('Der Server ist weg. Warte 10 Sekunden und schalte den Strom wieder ein')
    say('Warten, bis er wieder antwortet, höchstens %g Minuten' % a.warten)
    for t in threads:
        t.join(150)
    if any(t.is_alive() for t in threads):
        raise Cut('Anfragen von vor dem Ausfall enden nicht')
    if not wait_until(lambda: reachable(place), a.warten * 60):
        raise Cut('der Server antwortet nach %d Minuten nicht. Steht er noch, sieh nach mit: journalctl -u jssdb@%s' % (a.warten, config['projekt']))
    back = time.time() - down
    if still_in(chief):
        raise Cut('der Server lief weiter, nur die Verbindung war weg. Das zählt nicht')
    before = ledger.now()
    chief.stays = True
    wrong = [e for _, e in said if isinstance(e, Wrong)]
    worked, loaded = ledger.confirmed - confirmed, ledger.loads - loads
    mask, g = None, None
    try:
        mask = chief.mask()
        check_mask(mask, truth, before, before)
        # One person raises each value, so it is the confirmed one or the one that was under way.
        for (p, at), least in before[1].items():
            value = number(mask['daten'][p][1][at][1]) or 0
            if value not in (before[0].get((p, at), 0), least):
                raise Wrong('halbe Eingabe: %s %s ist %s' % (product(p), PLANNED[at], value))
    except Wrong as e:
        wrong.append(e)
    try:
        g = state_of(chief, truth)
        if not before[2] <= g <= before[3]:
            wrong.append(Wrong('BESTÄTIGTE LIEFERUNG FEHLT: die Berichte haben den Stand von Lieferung %s, bestätigt war %s' % (g, before[2])))
    except Wrong as e:
        wrong.append(e)
    stored = 0
    if mask is not None:
        stored = sum(1 for cell, most in before[1].items() if most != before[0].get(cell, 0) and (number(mask['daten'][cell[0]][1][cell[1]][1]) or 0) == most)
    under_way = sum(1 for cell, most in before[1].items() if most != before[0].get(cell, 0))
    sent = before[3]
    ledger.begin(mask, sent if g is None else g)
    with ledger.lock:
        # A file that was under way may lie there already, and the next run takes it in.
        ledger.g_maybe = sent
    try:
        load(chief, ledger)
        state_of(chief, truth)
    except Exception as e:
        wrong.append(Wrong('nach dem Ausfall lässt sich nichts laden: %s' % e))
    for e in wrong:
        with open(os.path.join(folder, 'fehler.txt'), 'a') as f:
            f.write('%d. Ausfall: %s\n' % (number_, e))
    for what, e in said[:50]:
        with open(os.path.join(folder, 'meldungen.txt'), 'a') as f:
            f.write('%d. Ausfall: %s: %s\n' % (number_, what, e))
    line = '%3d. Ausfall: %5d Eingaben und %2d Lieferungen bestätigt, %2d Eingaben blieben ohne Antwort, davon %2d gespeichert, nach %4.0f s zurück: %s' % (
        number_, worked, loaded, under_way, stored, back, 'alles da' if not wrong else 'FALSCH: %s' % wrong[0])
    return not wrong, line


def still_in(person):
    """Whether the session from before is valid. It ends with the process of the platform."""
    try:
        person.place.ask('GET', '/api/zustand', cookie=person.cookie, patience=5)
        return True
    except Refused as e:
        return e.status != 401
    except (OSError, http.client.HTTPException, ValueError):
        return True  # not known


def power_cuts(a):
    config = config_of(a)
    if a.adresse:
        config['adresse'] = a.adresse
    if a.neustart and not a.tunnel:
        fail('--neustart geht nur mit --tunnel')
    most = min(sum(not is_part(i) for i in range(1, config['leute'] + 1)), PRODUCTS - 10)
    if not 0 < a.leute <= most:
        fail('1 bis %d Leute' % most)
    enough_files(a.leute)
    place = Place(config, a.ca, a.tunnel)
    # A tunnel needs a moment.
    if not wait_until(lambda: reachable(place), 20 if a.tunnel else 2):
        try:
            place.ask('GET', '/api/anmeldung', patience=5)
        except (OSError, http.client.HTTPException, Refused, ValueError) as e:
            fail('%s antwortet nicht: %s' % (config['adresse'], e))
    truth, ledger, _ = begin(place, config)
    folder = results(a, 'stromausfall')
    say('%d Ausfälle, bei denen %d Leute planen und laufend geladen wird. Ergebnisse: %s' % (a.anzahl, a.leute, folder))
    lines, good, broken = [], 0, None
    try:
        for n in range(1, a.anzahl + 1):
            fine, line = one_cut(a, n, config, place, truth, ledger, folder)
            good += fine
            lines.append(line)
            say(line.strip())
            write_cuts(folder, a, lines, good, ledger, None)
    except (Cut, KeyboardInterrupt) as e:
        broken = str(e) or 'von Hand beendet'
    except (OSError, http.client.HTTPException, Refused) as e:
        broken = str(e) or type(e).__name__
        lines.append('%3d. Ausfall: FALSCH: der Server ist wieder da, antwortet aber mit: %s' % (len(lines) + 1, broken))
    print('\n' + write_cuts(folder, a, lines, good, ledger, broken))
    place.close()
    sys.exit(good < a.anzahl)


def write_cuts(folder, a, lines, good, ledger, broken):
    done = len(lines)
    if good < done:
        verdict = 'NICHT BESTANDEN: nach %d von %d Ausfällen stimmte etwas nicht' % (done - good, done)
    elif done < a.anzahl:
        verdict = 'Bisher %d von %d Ausfällen, nach jedem war alles da' % (done, a.anzahl)
    else:
        verdict = 'BESTANDEN: nach %d Ausfällen fehlte keine von %d bestätigten Eingaben' % (done, ledger.confirmed)
    text = '\n'.join([verdict] + (['Abgebrochen: ' + broken] if broken else []) + [''] + lines) + '\n'
    with open(os.path.join(folder, 'bericht.txt'), 'w') as f:
        f.write(text)
    return text


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    top = argparse.ArgumentParser(description='Prüft JSSDB im Dauerlauf und bei Stromausfall. Anleitung: ANLEITUNG.md')
    top.add_argument('--zugang', default=os.path.join(here, CONFIG), help='Datei mit Adresse und Passwort, die einrichten schreibt')
    top.add_argument('--ergebnisse', default=os.path.join(here, 'ergebnisse'), help='Ordner für die Berichte')
    sub = top.add_subparsers(dest='befehl', metavar='BEFEHL')
    sub.required = True

    def command(name, do, text):
        c = sub.add_parser(name, help=text, description=text, formatter_class=argparse.ArgumentDefaultsHelpFormatter)
        c.set_defaults(do=do)
        return c
    c = command('einrichten', set_up, 'auf dem Server: ein Projekt mit erfundenen Daten und Nutzern anlegen')
    c.add_argument('--projekt', default='probe')
    c.add_argument('--kunden', type=int, default=5000, help='je Kunde 600 Zeilen')
    c.add_argument('--leute', type=int, default=200)
    c = command('dauerlauf', long_run, 'auf dem Server: Leute lesen und planen lassen, laden, sichern, alles nachrechnen')
    c.add_argument('--stunden', type=float, default=72)
    c.add_argument('--leute', type=int, default=0, help='0 heißt alle')
    c.add_argument('--pause', type=float, default=8, help='mittlere Sekunden zwischen zwei Klicks')
    c.add_argument('--laden-minuten', type=float, default=5)
    c.add_argument('--sicherung-minuten', type=float, default=1440, help='so oft soll JSSDB ganz sichern')
    c.add_argument('--stand-minuten', type=float, default=15, help='so alt darf der letzte laufende Stand werden, 0 ohne diese Prüfung')
    c.add_argument('--pruefen-stunden', type=float, default=6, help='so oft die neueste Sicherung probeweise wiederherstellen')
    c.add_argument('--dienst', action='store_true', help='im Hintergrund, auch nach dem Abmelden')
    command('stand', show, 'den neuesten Bericht zeigen')
    command('sicherungen', try_backups, 'auf dem Server: jede Sicherung wiederherstellen und nachrechnen')
    c = command('stromausfall', power_cuts, 'auf einem ZWEITEN Rechner: eingeben und laden, während der Server den Strom verliert')
    c.add_argument('--anzahl', type=int, default=20)
    c.add_argument('--leute', type=int, default=30)
    c.add_argument('--pause', type=float, default=0.5, help='mittlere Sekunden zwischen zwei Eingaben')
    c.add_argument('--laden-sekunden', type=float, default=15, help='höchstens so lange zwischen zwei Lieferungen')
    c.add_argument('--von', type=float, default=20, help='frühestens nach so vielen Sekunden Arbeit')
    c.add_argument('--bis', type=float, default=90, help='spätestens')
    c.add_argument('--tunnel', help='über SSH verbinden, zum Beispiel root@server')
    c.add_argument('--adresse', help='stattdessen https://server.firma.de')
    c.add_argument('--ca', help='Zertifikat der Stelle, die das des Servers ausgestellt hat')
    c.add_argument('--neustart', action='store_true', help='den Server über SSH sofort neu starten, ohne dass er etwas zu Ende schreibt')
    c.add_argument('--aus', help='Befehl, der dem Server den Strom nimmt. Ohne ihn sagt das Programm, wann du den Stecker ziehst')
    c.add_argument('--an', help='Befehl, der ihn wieder einschaltet, falls das nicht von selbst geschieht')
    c.add_argument('--aus-sekunden', type=float, default=10, help='so lange bleibt der Strom mit --an weg')
    c.add_argument('--warten', type=float, default=15, help='Minuten, bis der Server wieder da sein muss')
    c = command('entfernen', remove, 'auf dem Server: das Projekt mit seinen Sicherungen löschen')
    c.add_argument('--ja', action='store_true')
    a = top.parse_args()
    a.do(a)


if __name__ == '__main__':
    main()
