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
3. Ändere die Dateien. Nach jeder Änderung: `jssdb app pruefen .`. Die Meldungen nennen Datei und Zeile. Behebe alle. Ein `Hinweis` ist kein Fehler, macht das Ergebnis aber lesbarer.
4. `jssdb app vorschau .` zeigt, was ein Lauf ändern würde. Zeig es dem Nutzer.
5. `jssdb app ausfuehren .` lädt die Daten. Tu das erst, wenn der Nutzer zugestimmt hat.
6. `jssdb app bericht . NAME` zeigt einen Bericht. Vergleiche eine Summe mit der Quelle.

Die Werkzeuge `modell` und `datei` des MCP-Servers `jssdb` zeigen das Modell auf einen Blick, auch mit Fehlern. `bericht`, `tabellen` und `abfrage` gibt es nur, wenn der Nutzer Daten freigegeben hat. Trag `--rollen` nie selbst in `.mcp.json` ein, denn damit gingen echte Daten an das Sprachmodell.

Lautet die Meldung "the database is open elsewhere", läuft gerade `jssdb app starten`. Dann lädt der Nutzer mit "Modell und Daten laden" auf der Seite.

Ändere nie etwas im Ordner `datenbank/`. Erfinde keine Schlüssel in den YAML-Dateien, es gibt nur die hier gezeigten.

## Vom Wunsch zum Dashboard

1. Übernimm jede Tabelle mit `jssdb app vorschlag`. Stell alle Fragen gesammelt, auch nach der Formel jeder Kennzahl ohne eigene Spalte.
2. **Verbinden:** Gleiche Namen verbinden Tabellen. Hat eine zu jedem Kunden eine Zeile, trag sie in `merkmale/kunde.yaml` als `stammdaten` ein.
3. **Rechnen je Zeile** (Menge mal Preis aus den Stammdaten) gehört in die Umrechnung, mit `LEFT JOIN` auf den Bestand, nicht auf dessen Rohdaten. Sag dem Nutzer, bei wie vielen Zeilen der Preis fehlt.
4. **Teil einer Summe** (nur Energiekosten): eigene Kennzahl in der Umrechnung, `SUM(CASE WHEN kostenart = '4200' THEN betrag ELSE 0 END)`.
5. **Verhältnisse** (Marge in Prozent, Kosten je Stunde) gehören in `berechnet` des Berichts. Gespeichert würden sie falsch summiert.
6. Stehen Zähler und Nenner in verschiedenen Tabellen, vereint eine Sicht beide. Teile dann nur nach Merkmalen auf, die beide haben, oder nach deren Stammdaten.
7. **Ein Bericht je Frage**, mit nur den Kennzahlen, die gewünscht sind. Für ein Diagramm ohne `spalten`:
   - Verlauf: `zeilen: [monat]` und `diagramm: linien`
   - Vergleich: `zeilen: [produktgruppe]` und `diagramm: balken`, ab 10 Balken mit `sortierung`
8. In die Übersicht: oben eine Kachel `als: zahl, breite: ganz, titel: Gesamt`, darunter die Diagramme. Gib jedem Bericht einen kurzen `titel` und jeder Kennzahl `bezeichnung` und `einheit`.
9. Lösche vorgeschlagene Berichte und Planungen, die niemand wollte, solange noch keine Daten geladen sind.
10. Nach dem Laden: Vergleiche die Zeile `Gesamt` aus `jssdb app bericht` mit einer Summe, die du aus der Quelldatei rechnest. Nenne dem Nutzer beide und `jssdb app starten .`, das die Seite öffnet.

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

**Jahr und Quartal** folgen aus Monat oder Datum, nicht aus der Umrechnung:

```yaml
# merkmale/jahr.yaml
merkmal: jahr
zeit: {aus: monat, teil: jahr}   # teil: jahr, quartal (20271), monat (nur aus einem Datum), kalenderquartal (1 bis 4), kalendermonat (1 bis 12)
```

`monat` braucht dafür `erlaubt: monate`. Danach kennen Berichte, Filter, Rollen und Planungen auf jeder Sicht mit `monat` auch `jahr`.

**Rohdaten:** jede Lieferung, wie sie kam.

```yaml
# tabellen/absatz_roh.yaml
tabelle: absatz_roh
art: rohdaten
datei: daten/absatz.csv
trennzeichen: ";"            # sonst ","
dezimalzeichen: ","          # sonst "."
datumsformat: TT.MM.JJJJ     # sonst JJJJ-MM-TT; auch TT/MM/JJJJ, MM/TT/JJJJ; Monate: MM.JJJJ, MM/JJJJ, JJJJ-MM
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

**Mehrere Dateien einer Art:** `datei: daten/absatz_*.csv` lädt jede passende Datei als eigene Lieferung, in der Reihenfolge der Namen. `jahr: {typ: ganzzahl, aus_dateiname: ja}` in `felder` nimmt den Text, für den `*` steht.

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
neu_ab: geaendert_am                # freiwillig: nur neue Zeilen, Spalte aus felder, die nur wächst
ueberlappung: 30                    # dazu: so viele Minuten (Tage, Nummern) zurück
felder:
  auftrag: {typ: ganzzahl, spalte: "id"}
  geaendert_am: zeitpunkt
```

Ohne `neu_ab` ist die Tabelle ein Abbild der Quelle, auch bei gelöschten Zeilen. Mit `neu_ab` fallen gelöschte Zeilen nicht auf, und mit `addieren` zählen geänderte doppelt. Frag den Nutzer, bevor du es verwendest.
Eine Quelle richtet nur der Nutzer selbst ein, mit `jssdb app quelle . erp postgresql://NUTZER@SERVER:5432/DATENBANK`. Adresse und Passwort gehören weder in das Modell noch in den Chat.

Bei Excel (`.xlsx`, `.xls`, `.ods`) und `.parquet` entfallen `trennzeichen`, `dezimalzeichen`, `datumsformat` und `zeichensatz`. Excel kennt dafür `blatt: "Name"` und `kopfzeile: 3`.

**Bestand:** eine Zeile je Schlüssel. Kommt der Schlüssel in einer neuen Lieferung wieder, wird die Kennzahl ersetzt (`ueberschreiben`, der Normalfall) oder dazugezählt (`addieren`). Was stimmt, weiß nur der Nutzer.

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

Text wird auch mit `CAST` nicht zur Zahl oder zum Datum. Gib der Spalte in den Rohdaten den richtigen Typ. Monate wie `01.2027` sind dort `typ: datum` mit `datumsformat: MM.JJJJ`, `EXTRACT` wie oben macht daraus 202701.

**Sicht:** stellt Tabellen für Berichte und Planungen untereinander und speichert nichts.

```yaml
# sichten/absatz_sicht.yaml
sicht: absatz_sicht
vereint: [absatz]            # mehrere möglich; fehlende Spalten bleiben leer
```

**Hierarchie** (freiwillig): Knoten über den Werten eines Merkmals. Frag den Nutzer nach der Gliederung.

```yaml
# hierarchien/sortiment.yaml
hierarchie: sortiment
merkmal: produkt
baum:
  Lebensmittel:
    - Obst: [A]              # Knoten mit Werten
    - B                      # Wert direkt unter Lebensmittel
```

Statt `baum` geht `tabelle: NAME`, ein Bestand mit `schluessel: [knoten]` und `felder: [eltern]` oder `[eltern, bezeichnung]`, alle `text`. Ändert sich der Baum mit der Zeit, ist der Schlüssel `[knoten, gueltig_ab]` mit einem `datum`.
Im Bericht steht die Hierarchie statt des Merkmals in den Zeilen: `zeilen: [sortiment]`. In einer Rolle erlaubt `werte: {sortiment: [Obst]}` alles unter dem Knoten, nur mit `baum`. Was fehlt, steht unter `(nicht zugeordnet)`.

**Bericht:** Felder der Stammdaten stehen zur Verfügung, als stünden sie in der Sicht.

```yaml
# berichte/absatz_bericht.yaml
bericht: absatz_bericht
sicht: absatz_sicht
zeilen: [produktgruppe, produkt]
spalten: monat               # freiwillig, genau ein Merkmal
kennzahlen: [menge]
zwischensummen: ja           # freiwillig: Summe je äußerem Merkmal
titel: Absatz nach Produkt   # freiwillig, auch bei Planungen
aufriss: [produktname]       # freiwillig: danach dürfen Leser aufteilen und filtern
filter:                      # freiwillig: gilt immer
  monat: {von: 202601, bis: 202712}   # oder eine Liste: region: [Nord, West]
plan:                        # freiwillig: Planung mit Versionen neben ihrer Kennzahl
  absatzplanung: [plan]
abweichung: ja               # freiwillig: Ist minus Plan
sortierung: {nach: menge, richtung: absteigend, hoechstens: 10}   # freiwillig; der Rest wird die Zeile "Übrige"
berechnet:                   # freiwillig: rechnet mit den Summen des Berichts
  erreicht: {formel: 100 * menge / menge.plan, nachkommastellen: 1, einheit: "%", bezeichnung: Planerfüllung}
  menge_kumuliert: {kumuliert: menge}   # über die Spalten, sonst über das letzte Merkmal der Zeilen
```

**Diagramm** (freiwillig): `diagramm: linien` in einem Bericht, auch `saeulen` oder `balken`. Mit `spalten` gibt es eine Linie je Zeile, höchstens 8, lesbar bis etwa 5. `diagramm: {art: linien, kennzahlen: [menge]}` zeigt nur diese Kennzahlen.

**Übersicht** (freiwillig): mehrere Berichte auf einer Seite. Die erste nach dem Namen ist die Startseite.

```yaml
# uebersichten/vertrieb.yaml
uebersicht: vertrieb
titel: Vertrieb
filter: [monat]              # freiwillig: für alle Kacheln. Jeder Bericht braucht es in zeilen, spalten oder aufriss
kacheln:
  - {bericht: absatz_bericht, als: zahl, breite: ganz, titel: Gesamt}   # nur die Summen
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
freigabe: vier_augen         # freiwillig: einreichen und freigeben, mit ja auch durch dieselbe Person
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

Die Abfrage liefert genau die Merkmale der Planung und ihre Kennzahl, höchstens eine Zeile je Kombination. `ist`, `aktuell` (die Version, die der Nutzer gerade bearbeitet) und jede Version unter ihrem Namen sind Tabellen mit diesen Spalten. Andere Tabellen des Modells gehen auch, aber ohne die Rechte des Nutzers.
Was die Abfrage nicht liefert, bleibt. Gerundet wird auf die Stellen der Kennzahl. Ganzzahl durch Ganzzahl schneidet ab, teile dann durch `100.0`.

**Zeitplan** (freiwillig): `zeitplan.yaml` mit `taeglich: ["06:30"]` oder `alle_minuten: 15`. Er wirkt nur, solange `jssdb app starten .` läuft.

**Rolle** (freiwillig): was jemand sehen und tun darf. Was keine Rolle erlaubt, ist verboten. Die Rolle `alles` gibt es immer.

```yaml
# rollen/vertrieb.yaml
rolle: vertrieb
berichte: [absatz_bericht]   # oder alle
planungen: [absatzplanung]   # oder alle
werte:                       # freiwillig: nur Zeilen mit diesen Werten
  produktgruppe: [Obst]
laden: nein                  # ja: darf Daten laden
freigeben: nein              # ja: darf Planungen freigeben, die sie ganz sieht
sperren: nein                # ebenso
```

Nutzer legt nur der Nutzer selbst an, mit `jssdb app nutzer . NAME --rollen vertrieb`. Das Passwort, das er zeigt, gehört nicht in den Chat. Lies nie den Ordner `zugang/`.

Gelten Stammdaten nur für eine Zeit, ist der Schlüssel `[produkt, gueltig_ab]` mit `gueltig_ab` als Merkmal vom Typ `datum`. Berichte nehmen den Stand von heute oder den von `stichtag: 2027-01-31`.

## Vorsicht

- Stehen alte Lieferungen nur noch in der Datenbank, lässt sich eine Spalte der Rohdaten weder entfernen noch im Typ ändern. Lösche dafür nie die Datenbank, sondern frag den Nutzer.
- Ein anderer Schlüssel oder eine andere Umrechnung berechnet die Tabelle aus allen Lieferungen neu. Sag das vorher.
- Frag, bevor du eine Rolle erweiterst oder ihre `werte` entfernst: Dann sehen Menschen mehr Daten.
- Frag, bevor du eine Planung umbenennst oder ihre Merkmale änderst: Das betrifft eingegebene Werte.
- Auf einen Server bringt `jssdb app ausliefern . https://SERVER --nutzer NAME` den letzten Commit. Ohne `--ja` ist das nur eine Vorschau. Mit `--ja` erst, wenn der Nutzer sie gesehen und zugestimmt hat. Das Passwort gibt nur er selbst ein, nie im Chat.
- Zeig einem Cloud-Modell keine echten Daten, wenn der Nutzer das nicht erlaubt hat.
