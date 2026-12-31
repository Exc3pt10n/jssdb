---
name: jssdb-modell
description: Datenmodell, Berichte und Planungen dieses JSSDB-Projekts anlegen oder ändern (YAML und SQL), Daten laden, Fehler von "jssdb app" beheben
---
<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei, eigene Regeln gehören nach .aica/regeln.md oder AGENTS.md. -->
# Ein JSSDB-Projekt bearbeiten

Ein Projekt ist ein Ordner mit Textdateien. JSSDB prüft sie, lädt damit Daten und zeigt Berichte und Planungen.

## So gehst du vor

1. Lies zuerst die Dateien, die es schon gibt. Verwende vorhandene Merkmale wieder.
2. Für eine neue Datei mit Daten: `jssdb app vorschlag . PFAD/datei.csv`. Das legt ein passendes Modell an und überschreibt nichts. Stell dem Nutzer die Fragen, die der Befehl ausgibt, und rate die Antworten nicht. Fragt er, ob eine Spalte dasselbe ist wie ein Merkmal, dann ändere die Namen erst nach einem Ja.
3. Ändere die Dateien. Nach jeder Änderung: `jssdb app pruefen .`. Die Meldungen nennen Datei und Zeile. Behebe alle.
4. `jssdb app vorschau .` zeigt, was ein Lauf ändern würde. Zeig dem Nutzer das Ergebnis.
5. `jssdb app ausfuehren .` lädt die Daten. Tu das erst, wenn der Nutzer zugestimmt hat.
6. `jssdb app bericht . NAME` zeigt einen Bericht. Vergleiche eine Summe mit der Quelle.

Gibt es die Werkzeuge `modell` und `datei` des MCP-Servers `jssdb`, zeigen sie das Modell auf einen Blick, auch wenn es Fehler hat. `bericht`, `tabellen` und `abfrage` gibt es nur, wenn der Nutzer Daten freigegeben hat. Trag `--rollen` nie selbst in `.mcp.json` ein, denn damit gingen echte Daten an das Sprachmodell.

Lautet die Meldung "the database is open elsewhere", läuft gerade `jssdb app starten`. Dann lädt der Nutzer mit "Modell und Daten laden" auf der Seite.

Ändere nie etwas im Ordner `datenbank/`. Erfinde keine Schlüssel in den YAML-Dateien, es gibt nur die hier gezeigten.

## Dateien

Jede Datei heißt wie das, was sie beschreibt. Namen bestehen aus Kleinbuchstaben ohne Umlaute, Ziffern und `_`.
Typen: `text`, `ganzzahl`, `gleitkomma`, `dezimal(15,2)`, `datum`, `zeitpunkt`, `ja_nein`. Für Geld `dezimal`, nie `gleitkomma`. Nummern wie `0010` sind `text`.

**Merkmal:** wonach man Werte unterscheidet, einmal für alle Tabellen.

```yaml
# merkmale/produkt.yaml
merkmal: produkt
typ: text
bezeichnung: "Produkt"
stammdaten: produkte         # freiwillig: Tabelle mit schluessel: [produkt]
text: produktname            # freiwillig: Feld daraus, das neben dem Wert steht
erlaubt: stammdaten          # freiwillig, verhindert Tippfehler: monate, eine Liste oder {von: 2020, bis: 2040} gehen auch
```

```yaml
# merkmale/monat.yaml
merkmal: monat
typ: ganzzahl
bezeichnung: "Monat (JJJJMM)"
erlaubt: monate              # nur Werte wie 202701
```

```yaml
# merkmale/produktname.yaml
merkmal: produktname
typ: text
```

```yaml
# merkmale/produktgruppe.yaml
merkmal: produktgruppe
typ: text
```

Haben zwei Stammdaten eine gleichnamige Spalte, etwa `land` bei `kunde` und `lieferant`, dann meint `land` nur eine davon, und `pruefen` gibt einen Hinweis. Für die andere: Merkmal `lieferland` mit `attribut: {von: lieferant, feld: land}`, ohne `typ`, `stammdaten` und `text`.

**Jahr und Quartal** folgen aus dem Monat oder einem Datum. Rechne sie nicht in jeder Umrechnung aus:

```yaml
# merkmale/jahr.yaml
merkmal: jahr
zeit: {aus: monat, teil: jahr}   # teil: jahr, quartal (20271), monat (nur aus einem Datum), kalenderquartal (1 bis 4), kalendermonat (1 bis 12)
                                 # aus einem Zeitpunkt auch tag, stunde (0 bis 23) und wochentag (1 = Montag)
```

Ein Geschäftsjahr ab April ist `zeit: {aus: monat, teil: jahr, beginnt: 4}`, dazu `benannt_nach: ende`, wenn es nach dem Jahr heißt, in dem es endet. Frag den Nutzer danach. `monat` braucht `erlaubt: monate`. Danach kennen Berichte, Filter, Rollen und Planungen auf jeder Sicht mit `monat` auch `jahr`. Eine Planung nach `monat` lässt sich so nach `jahr` neben dem Ist zeigen.

**Rohdaten:** jede Lieferung, wie sie kam. Eine Datei, eine Tabelle.

```yaml
# tabellen/absatz_roh.yaml
tabelle: absatz_roh
art: rohdaten
datei: daten/absatz.csv
trennzeichen: ";"            # sonst ","
dezimalzeichen: ","          # sonst "."
datumsformat: TT.MM.JJJJ     # sonst JJJJ-MM-TT, liest auch 20270131; auch TT/MM/JJJJ, MM/TT/JJJJ
zeichensatz: windows-1252    # sonst utf-8
falsche_zeilen: aussortieren # sonst abbrechen; aussortierte stehen in plattform_fehler
felder:
  datum: datum
  produkt: {typ: text, spalte: "Produkt-Nr"}   # spalte: Überschrift in der Datei
  menge: ganzzahl
```

```yaml
# tabellen/produkte_roh.yaml
tabelle: produkte_roh
art: rohdaten
datei: daten/produkte.csv
felder:
  produkt: text
  produktname: text
  produktgruppe: text
```

**Mehrere Dateien einer Art:** `datei: daten/absatz_*.csv` lädt jede passende Datei als eigene Lieferung, in der Reihenfolge der Namen. Neue Dateien legt der Nutzer nur in den Ordner. `jahr: {typ: ganzzahl, aus_dateiname: ja}` in `felder` nimmt den Text, für den `*` steht.

**Enthält eine Datei jedes Mal alles**, etwa ein Tabellenabzug, gehört `lieferung: vollstaendig` dazu. Sonst bleiben gelöschte Zeilen stehen.

**Monate nebeneinander** werden beim Lesen zu Zeilen, also kein `UNION ALL`. Beide Felder stehen auch in `felder`:

```yaml
spalten_zu_zeilen: {feld: monat, wert: betrag, spalten: {Jan: 202701, Feb: 202702}}
```

**Rohdaten aus einer Datenbank** (PostgreSQL, andere über ihren ODBC-Treiber; die Abfrage steht im SQL der Quelle, Eingabeparameter von SAP-HANA-Views als `(PLACEHOLDER."$$P_JAHR$$" => '2027')` hinter dem Namen): `quelle` und `abfrage` statt `datei`. Beginne mit `jssdb app vorschlag . SCHEMA.TABELLE --quelle erp`; welche Tabellen es gibt, zeigt `jssdb app quelle . erp`.

```yaml
tabelle: auftrag_roh
art: rohdaten
quelle: erp                         # nur der Name
abfrage: abfragen/auftrag_roh.sql   # ein SELECT im SQL der Quelle
neu_ab: geaendert_am                # freiwillig: nur neue Zeilen laden, Spalte aus felder, die nur wächst
ueberlappung: 30                    # freiwillig dazu: so viele Minuten (Tage, Nummern) zurückgehen
felder:
  auftrag: {typ: ganzzahl, spalte: "id"}
  geaendert_am: zeitpunkt
```

Ohne `neu_ab` ist die Tabelle ein Abbild der Quelle, auch bei gelöschten Zeilen. Mit `neu_ab` fallen gelöschte Zeilen nicht auf, und mit `addieren` zählen geänderte doppelt. Frag den Nutzer, bevor du es verwendest.
Eine Quelle richtet nur der Nutzer selbst ein, mit `jssdb app quelle . erp postgresql://NUTZER@SERVER:5432/DATENBANK`. Adresse und Passwort gehören weder in das Modell noch in den Chat.

Bei Excel (`.xlsx`, `.xls`, `.ods`) und `.parquet` entfallen `trennzeichen`, `dezimalzeichen`, `datumsformat` und `zeichensatz`. Excel kennt dafür `blatt: "Name"` und `kopfzeile: 3`.

**Bestand:** eine Zeile je Schlüssel. Kommt der Schlüssel in einer neuen Lieferung wieder, wird die Kennzahl ersetzt (`ueberschreiben`, der Normalfall) oder dazugezählt (`addieren`). Welches von beiden stimmt, weiß nur der Nutzer.

```yaml
# tabellen/absatz.yaml
tabelle: absatz
art: bestand
schluessel: [produkt, monat]
felder: []                   # weitere Merkmale, die vom Schlüssel abhängen
kennzahlen:
  menge: {typ: ganzzahl, aktualisieren: addieren, einheit: "Stück", bezeichnung: Menge}
regeln:                      # freiwillig: SQL-Bedingungen für jede Zeile
  monat_gueltig: monat BETWEEN 200001 AND 209912
  menge_positiv: {bedingung: menge >= 0, bei_verstoss: warnen}   # sonst abbrechen
aus: umrechnungen/absatz.sql
```

Kennzahlen werden summiert. Bei Beständen, Preisen, Temperaturen und Spitzenwerten ist das falsch, dort steht `zusammenfassen`: `durchschnitt`, `maximum` oder `minimum` über alle Zeilen, oder über ein Merkmal, etwa `{letzter: tag}` für einen Bestand und `{maximum: zeitpunkt}` für die Spitze einer Anlage aus mehreren Zählern. `{verschiedene: person}` zählt jede Person einmal, im SQL steht dann `1 AS personen`. Frag den Nutzer, wenn es nicht klar ist. Planen und `kumuliert` gehen damit nicht.

Haben die Zeilen einer Kennzahl verschiedene Einheiten oder Währungen, dann steht dort `einheit: {merkmal: mengeneinheit}` mit dem Merkmal, das sie nennt, auch aus Stammdaten. Im Bericht steht dann `*`, wo sonst verschiedene Einheiten summiert würden. Umgerechnet wird nur im SQL der Tabelle.

```yaml
# tabellen/produkte.yaml
tabelle: produkte
art: bestand
schluessel: [produkt]
felder: [produktname, produktgruppe]
aus: umrechnungen/produkte.sql
```

**Bewegungen** (`art: bewegungen`) behalten alle Zeilen und haben `merkmale: [...]` statt `schluessel` und `felder`.

**Umrechnung:** ein `SELECT` je Tabelle. Es liefert genau deren Spalten und liest höchstens eine Rohdaten-Tabelle.

```sql
-- umrechnungen/absatz.sql
SELECT produkt, EXTRACT(YEAR FROM datum) * 100 + EXTRACT(MONTH FROM datum) AS monat, SUM(menge) AS menge
FROM absatz_roh GROUP BY 1, 2
```

```sql
-- umrechnungen/produkte.sql
SELECT produkt, produktname, produktgruppe FROM produkte_roh
```

`COALESCE` und `NULLIF` gibt es nicht. Nimm `CASE WHEN x IS NULL THEN 0 ELSE x END`.

**Sicht:** stellt Tabellen für Berichte und Planungen untereinander und speichert nichts.

```yaml
# sichten/absatz_sicht.yaml
sicht: absatz_sicht
vereint: [absatz]            # mehrere möglich; fehlende Spalten bleiben leer
```

Ändern sich Stammdaten, Hierarchien oder Beziehungen (Abteilung, Stelle, Person) mit der Zeit, zeigt ein Bericht verschiedene Stichtage oder nimmt eine Rolle ihre Werte aus einer Tabelle, dann lies zuerst `stichtage.md` in diesem Ordner.

**Hierarchie** (freiwillig): Knoten in beliebiger Tiefe über den Werten eines Merkmals. Frag den Nutzer nach der Gliederung.

```yaml
# hierarchien/sortiment.yaml
hierarchie: sortiment
merkmal: produkt
baum:
  Lebensmittel:
    - Obst: [A]              # Knoten mit Werten
    - B                      # Wert direkt unter Lebensmittel
```

Statt `baum` geht `tabelle: NAME`: ein Bestand mit `schluessel: [knoten]` und `felder: [eltern]` oder `[eltern, bezeichnung]`, alle `text`.
Im Bericht steht die Hierarchie statt des Merkmals in den Zeilen: `zeilen: [sortiment]`. In einer Rolle erlaubt `werte: {sortiment: [Obst]}` alles unter dem Knoten. Was fehlt, steht unter `(nicht zugeordnet)`.

**Bericht:** Felder der Stammdaten stehen zur Verfügung, als stünden sie in der Sicht.

```yaml
# berichte/absatz_bericht.yaml
bericht: absatz_bericht
sicht: absatz_sicht
zeilen: [produktgruppe, produkt]
spalten: monat               # freiwillig, genau ein Merkmal
kennzahlen: [menge]
zwischensummen: ja           # freiwillig: Summe je äußerem Merkmal
titel: Absatz nach Produkt   # freiwillig, auch bei Planungen: Name auf der Seite
aufriss: [produktname]       # freiwillig: weitere Merkmale, nach denen Leser aufteilen und filtern dürfen
filter:                      # freiwillig: gilt immer, Leser können nur weiter einschränken
  monat: {von: 202601, bis: 202712}   # oder eine Liste: region: [Nord, West]
plan:                        # freiwillig: Planung mit Versionen neben ihrer Kennzahl
  absatzplanung: [plan]
abweichung: ja               # freiwillig: Ist minus Plan
sortierung: {nach: menge, richtung: absteigend, hoechstens: 10}   # freiwillig: nach einer Kennzahl; der Rest wird die Zeile "Übrige"
berechnet:                   # freiwillig: rechnet mit den Summen des Berichts, nicht je Zeile der Tabelle
  erreicht: {formel: 100 * menge / menge.plan, nachkommastellen: 1, einheit: "%", bezeichnung: Planerfüllung}
  menge_kumuliert: {kumuliert: menge}   # über die Spalten, sonst über das letzte Merkmal der Zeilen
```

**Diagramm** (freiwillig): `diagramm: linien` in einem Bericht, auch `saeulen` oder `balken`. Für Verläufe `linien` mit der Zeit in `spalten`, zum Vergleichen `balken`. `diagramm: {art: linien, kennzahlen: [menge]}` zeigt nur diese Kennzahlen.

**Übersicht** (freiwillig): mehrere Berichte auf einer Seite. Die erste nach dem Namen ist die Startseite.

```yaml
# uebersichten/vertrieb.yaml
uebersicht: vertrieb
titel: Vertrieb
filter: [monat]              # freiwillig: Leser filtern alle Kacheln zugleich. Jeder Bericht braucht das Merkmal in zeilen, spalten oder aufriss
kacheln:
  - {bericht: absatz_bericht, als: zahl, breite: ganz}   # nur die Gesamtsummen
  - absatz_bericht           # sein Diagramm, sonst seine Tabelle
  - {bericht: absatz_bericht, als: tabelle}              # oder linien, saeulen, balken
```

**Planung:** eine Maske im Browser. Das letzte Merkmal steht in den Spalten. `ist` gibt es immer.

```yaml
# planungen/absatzplanung.yaml
planung: absatzplanung
basis: absatz_sicht
merkmale: [produkt, monat]
kennzahl: menge
versionen: [plan, forecast]
zeigen: {von: 202601, bis: 202712}   # freiwillig: nur diese Spalten, eine Grenze genügt
planen: {von: 202701, bis: 202712}   # freiwillig: nur diese lassen sich ändern
hierarchie: sortiment        # freiwillig: Knoten mit Summen, die man verteilen kann
szenarien:                   # freiwillig: speichert nur die Abweichung von einer Version
  optimistisch: plan
freigabe: vier_augen         # freiwillig: Versionen werden eingereicht und freigegeben, mit ja auch von derselben Person
```

**Funktion** (freiwillig): rechnet auf Knopfdruck neue Planwerte aus, etwa Vorjahr plus Prozent.

```yaml
# funktionen/vorjahr_plus.yaml
funktion: vorjahr_plus
planung: absatzplanung
bezeichnung: Vorjahr plus Prozent
eingaben:                    # freiwillig: Felder auf der Seite, in der Abfrage :name
  prozent: {typ: "dezimal(5,2)", vorgabe: 5, bezeichnung: Prozent}
aus: funktionen/vorjahr_plus.sql
```

```sql
-- funktionen/vorjahr_plus.sql
SELECT produkt, monat + 100 AS monat, menge * (100 + :prozent) / 100 AS menge FROM ist
```

Die Abfrage liefert genau die Merkmale der Planung und ihre Kennzahl, höchstens eine Zeile je Kombination. `ist`, `aktuell` (die gerade bearbeitete Version) und jede Version unter ihrem Namen sind Tabellen mit diesen Spalten. Andere Tabellen des Modells gehen auch, aber ohne die Rechte des Nutzers.
Was die Abfrage nicht liefert, bleibt. Ergebnisse werden gerundet. Ganzzahl durch Ganzzahl schneidet ab, teile dann durch `100.0`.

**Zeitplan** (freiwillig): `zeitplan.yaml` mit `taeglich: ["06:30"]` oder `alle_minuten: 15`. Er wirkt nur, solange `jssdb app starten .` läuft.

**Rolle** (freiwillig): was jemand sehen und tun darf. Was keine Rolle erlaubt, ist verboten. Die Rolle `alles` gibt es immer.

```yaml
# rollen/vertrieb.yaml
rolle: vertrieb
berichte: [absatz_bericht]   # oder alle
planungen: [absatzplanung]   # oder alle: ansehen und ändern
ansehen: []                  # Planungen nur zum Ansehen, oder alle
verborgen: []                # etwa [marge]: fehlt überall, auch was daraus berechnet ist
werte:                       # freiwillig: nur Zeilen mit diesen Werten
  produktgruppe: [Obst]
laden: nein                  # ja: darf Daten laden
freigeben: nein              # ja: Planungen, die die Rolle ganz sieht
sperren: nein                # ebenso
```

Nutzer legt nur der Nutzer selbst an, mit `jssdb app nutzer . NAME --rollen vertrieb`. Der Befehl zeigt ein Passwort, das nicht in den Chat gehört. Lies nie den Ordner `zugang/`.

## Vorsicht

- Eine Spalte aus Rohdaten zu entfernen oder ihren Typ zu ändern, wird abgelehnt, solange alte Lieferungen nur noch in der Datenbank stehen. Lösche dafür nie die Datenbank, sondern frag den Nutzer.
- Ein anderer Schlüssel oder eine andere Umrechnung berechnet die Tabelle aus allen Lieferungen neu. Sag das vorher.
- Eine Rolle zu erweitern oder ihre `werte` oder `verborgen` zu entfernen, zeigt Menschen mehr Daten. Frag vorher.
- Planwerte stehen nur in der Datenbank. Eine Planung umzubenennen oder ihre Merkmale zu ändern, betrifft eingegebene Werte. Frag vorher.
- Auf einen Server bringt `jssdb app ausliefern . https://SERVER --nutzer NAME` den letzten Commit. Ohne `--ja` zeigt er nur die Änderungen. Mit `--ja` erst, wenn der Nutzer sie gesehen und zugestimmt hat. Das Passwort gibt nur er selbst ein, nie im Chat.
- Zeig einem Cloud-Modell keine echten Daten, wenn der Nutzer das nicht erlaubt hat.
