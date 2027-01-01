---
name: jssdb-modell
description: Datenmodell, Berichte und Dashboards dieses JSSDB-Projekts anlegen oder ändern (YAML und SQL), Daten laden, Fehler von "jssdb app" beheben
---
<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei, eigene Regeln gehören nach .aica/regeln.md oder AGENTS.md. -->
# Ein JSSDB-Projekt bearbeiten

**Geht es um Planung, Planwerte, Prognosen, auffällige Werte, Szenarien, Rechenfunktionen, Rollen, Nutzer oder einen Server, dann lade zuerst auch die Anleitung `jssdb-planung`** (`.agents/skills/jssdb-planung/SKILL.md`).

## So gehst du vor

1. Such zuerst, was es schon gibt: `jssdb app suche . Umsatz Region Monat` mit den Wörtern des Wunsches (alles zeigt `jssdb app katalog .`). Erweitere das Vorhandene nach den Schritten, die sie nennt, statt daneben Neues zu bauen. Heißt eine Kennzahl oder ein Merkmal beim Nutzer anders, schreib das Wort in dessen `beschreibung` (`beschreibung: Auch Tonnage genannt`), dann findet die Suche es. Bevor du etwas änderst oder löschst, zeigt `jssdb app verwendung . NAME`, was davon abhängt.
2. Für eine neue Datei mit Daten: `jssdb app vorschlag . PFAD/datei.csv`. Bei SAP-Dateien wie HRP1001 im selben Ordner genügt ein Aufruf. Das legt ein Modell an, auch mit Gültigkeit, Hierarchien und Beziehungen. Passt die Datei zu dem, was es gibt, erweitert es das. Stell dem Nutzer die Fragen des Befehls. Fragt er, ob eine Spalte dasselbe ist wie ein Merkmal, dann ändere die Namen erst nach einem Ja.
3. Ändere die Dateien. Nach jeder Änderung: `jssdb app pruefen .`. Behebe alle Meldungen. Ein `Hinweis` ist kein Fehler, macht das Ergebnis aber lesbarer.
4. `jssdb app vorschau .` zeigt, was ein Lauf ändern würde und welche Berichte das trifft. Zeig es dem Nutzer.
5. `jssdb app ausfuehren .` lädt die Daten. Tu das erst, wenn der Nutzer zugestimmt hat.
6. `jssdb app bericht . NAME` zeigt einen Bericht. Vergleiche eine Summe mit der Quelle.

Die Werkzeuge `modell`, `suche`, `verwendung` und `datei` des MCP-Servers `jssdb` zeigen dasselbe. `bericht`, `tabellen` und `abfrage` gibt es nur, wenn der Nutzer Daten freigegeben hat. Trag `--rollen` nie selbst in `.mcp.json` ein, denn damit gingen echte Daten an das Sprachmodell.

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
9. Lösche vorgeschlagene Berichte, die niemand wollte, solange noch keine Daten geladen sind. Lege Planungen nur an, wenn der Nutzer planen will.
10. Nach dem Laden: Vergleiche die Zeile `Gesamt` aus `jssdb app bericht` mit einer Summe, die du aus der Quelldatei rechnest. Nenne dem Nutzer beide und `jssdb app starten .`, das die Seite öffnet.

## Dateien

Jede Datei heißt wie das, was sie beschreibt. Namen bestehen aus Kleinbuchstaben ohne Umlaute, Ziffern und `_`.
Typen: `text`, `ganzzahl`, `gleitkomma`, `dezimal(15,2)`, `datum`, `zeitpunkt`, `ja_nein`. Für Geld `dezimal`, nie `gleitkomma`. Nummern wie `0010` sind `text`. `nachkommastellen: 1` neben `typ` rundet nur die Anzeige. Kacheln mit `als: zahl` zeigen ab 10.000 nur dann Nachkommastellen, wenn die Kennzahl `nachkommastellen: 2` hat.

**Merkmal:** wonach man Werte unterscheidet, einmal für alle Tabellen.

```yaml
# merkmale/produkt.yaml
merkmal: produkt
typ: text
bezeichnung: "Produkt"
beschreibung: Verkaufte Ware   # freiwillig, auch bei Tabellen, Kennzahlen, Berichten: Bedeutung und andere Namen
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

**Jahr und Quartal** folgen aus Monat oder Datum, nicht aus der Umrechnung:

```yaml
# merkmale/jahr.yaml
merkmal: jahr
zeit: {aus: monat, teil: jahr}   # teil: jahr, quartal (20271), monat (nur aus einem Datum), kalenderquartal (1 bis 4), kalendermonat (1 bis 12)
                                 # aus einem Zeitpunkt auch tag, stunde (0 bis 23) und wochentag (1 = Montag)
```

Ein Geschäftsjahr ab April ist `zeit: {aus: monat, teil: jahr, beginnt: 4}`, dazu `benannt_nach: ende`, wenn es nach dem Jahr heißt, in dem es endet. Frag den Nutzer danach. `monat` braucht `erlaubt: monate`. Danach kennen Berichte, Filter, Rollen und Planungen auf jeder Sicht mit `monat` auch `jahr`.

**Rohdaten:** jede Lieferung, wie sie kam.

```yaml
# tabellen/absatz_roh.yaml
tabelle: absatz_roh
art: rohdaten
datei: daten/absatz.csv
trennzeichen: ";"            # sonst ","
dezimalzeichen: ","          # sonst "."
datumsformat: TT.MM.JJJJ     # sonst JJJJ-MM-TT oder 20270131; auch TT/MM/JJJJ, MM/TT/JJJJ; Monate: MM.JJJJ, MM/JJJJ, JJJJ-MM
zeichensatz: windows-1252    # sonst utf-8
falsche_zeilen: aussortieren # sonst abbrechen; aussortierte stehen in plattform_fehler
hoechstens_alt: 26 Stunden    # freiwillig: meldet, wenn so lange nichts Neues kam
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

**Enthält eine Datei jedes Mal alles**, etwa ein Tabellenabzug, gehört `lieferung: vollstaendig` dazu. Sonst bleiben gelöschte Zeilen stehen und Summen zählen doppelt.

**Monate nebeneinander** werden beim Lesen zu Zeilen, also kein `UNION ALL`. Beide Felder stehen auch in `felder`:

```yaml
spalten_zu_zeilen: {feld: monat, wert: betrag, spalten: {Jan: 202701, Feb: 202702}}
```

**Rohdaten aus einer Datenbank** (PostgreSQL, SAP, andere über ODBC) oder **einem Strom** (Kafka, MQTT): lies zuerst `quellen.md` in diesem Ordner. Adresse und Passwort gibt nur der Nutzer selbst ein, nie im Chat.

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

Kennzahlen werden summiert. Bei Beständen, Preisen, Temperaturen und Spitzenwerten ist das falsch, dort steht `zusammenfassen`: `durchschnitt`, `maximum` oder `minimum` über alle Zeilen, oder über ein Merkmal, etwa `{letzter: tag}` für einen Bestand und `{maximum: zeitpunkt}` für die Spitze einer Anlage aus mehreren Zählern. `{verschiedene: person}` zählt jede Person einmal, im SQL steht dann `1 AS personen`. Frag den Nutzer, wenn es nicht klar ist. Planen und `kumuliert` gehen damit nicht.

Haben die Zeilen einer Kennzahl verschiedene Einheiten oder Währungen, dann steht dort `einheit: {merkmal: mengeneinheit}` mit dem Merkmal, das sie nennt, auch aus Stammdaten. Im Bericht steht dann `*`, wo sonst verschiedene Einheiten summiert würden. Umrechnen kann ein Bericht mit `umrechnung: {kurse: geld, in: EUR, zum: monat}`, wenn eine Datei sagt, wo die Kurse stehen. `zum` ist das Merkmal der Sicht, dessen Wert den Kurs bestimmt, vom selben Typ wie `ab`.

```yaml
kurse: geld                  # kurse/geld.yaml
merkmal: waehrung            # die Einheit der Zeilen
tabelle: kurse               # ein Bestand mit schluessel: [von, nach, ab]
von: von                     # 1 von = kurs nach
nach: nach
faktor: kurs
ab: ab                       # freiwillig: gilt ab hier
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

`COALESCE(x, 0)` ersetzt leere Werte, `a || '-' || b` verbindet Texte, Zahlen und Daten zu einem Text, `LPAD(nr, 4, '0')` füllt auf.

Den häufigsten Wert je Gruppe gibt `MODE(text)`, etwa die übliche Beschreibung je Artikel, `ARG_MAX(text, datum)` den zum neuesten Datum. Dazu `MEDIAN(x)` und `SUM(x) FILTER (WHERE bedingung)`.

Dauer zwischen zwei Zeitpunkten: `EXTRACT(EPOCH FROM ende - beginn) / 3600` in Stunden. `DATE_DIFF('day', beginn, ende)` zählt Kalendertage.

Gib Zahlen und Daten schon in den Rohdaten den richtigen Typ. Geht das nicht, macht `CAST(x AS BIGINT)`, `DECIMAL(18, 2)` oder `DATE` sie aus Text, `TRY_CAST` lässt Unlesbares leer. Monate wie `01.2027` sind dort `typ: datum` mit `datumsformat: MM.JJJJ`, `EXTRACT` wie oben macht daraus 202701.

**Sicht:** stellt Tabellen für Berichte und Planungen untereinander und speichert nichts.

```yaml
# sichten/absatz_sicht.yaml
sicht: absatz_sicht
vereint: [absatz]            # mehrere möglich; fehlende Spalten bleiben leer
```

Ändern sich Stammdaten, Hierarchien oder Beziehungen (Abteilung, Stelle, Person) mit der Zeit, zeigt ein Bericht verschiedene Stichtage oder nimmt eine Rolle ihre Werte aus einer Tabelle, dann lies zuerst `stichtage.md` in diesem Ordner. Mehrere Themen in einem Projekt: `bereiche.md`.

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

Statt `baum` geht `tabelle: NAME`, ein Bestand mit `schluessel: [knoten]` und `felder: [eltern]` oder `[eltern, bezeichnung]`, alle `text`.
Im Bericht steht die Hierarchie statt des Merkmals in den Zeilen: `zeilen: [sortiment]`. In einer Rolle erlaubt `werte: {sortiment: [Obst]}` alles unter dem Knoten. Was fehlt, steht unter `(nicht zugeordnet)`.

**Struktur** (freiwillig): Zeilen oder Spalten in eigener Reihenfolge, mit Zwischensummen und Formeln, etwa eine Gewinn- und Verlustrechnung. Lies dann zuerst `strukturen.md` in diesem Ordner.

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
  # alle außer Nord: region: {ausser: [Nord]}. Nie alle anderen aufzählen, sonst fehlen neue
  # {zeitraum: monat} ist dieser Monat, {zeitraum: jahr, bis: stichtag} das laufende Jahr, mit vor: 1 das Vorjahr, {zeitraum: monat, letzte: 12} zwölf Monate
plan:                        # freiwillig: Planung mit Versionen neben ihrer Kennzahl
  absatzplanung: [plan]
abweichung: ja               # freiwillig: Ist minus Plan
sortierung: {nach: menge, richtung: absteigend, hoechstens: 10}   # freiwillig; der Rest wird die Zeile "Übrige", im Diagramm fehlt sie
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

**Farben** (freiwillig): `aussehen.yaml` mit `farben: gruen`, `blau`, `violett`, `orange` oder `kontrast`, keine anderen. Hell oder dunkel folgt dem Gerät.

**Zeitplan** (freiwillig): `zeitplan.yaml` mit `taeglich: ["06:30"]` oder `alle_minuten: 15`. `alle_sekunden: 10` holt dazwischen neue Zeilen für Tabellen mit `neu_ab`. Er wirkt nur, solange `jssdb app starten .` läuft.

## Vorsicht

- Stehen alte Lieferungen nur noch in der Datenbank, lässt sich eine Spalte der Rohdaten weder entfernen noch im Typ ändern. Lösche dafür nie die Datenbank, sondern frag den Nutzer.
- Ein anderer Schlüssel oder eine andere Umrechnung berechnet die Tabelle aus allen Lieferungen neu. Sag das vorher.
- Zeig einem Cloud-Modell keine echten Daten, wenn der Nutzer das nicht erlaubt hat.
