# Bauen mit AICA

Für alle, die Daten laden und daraus Berichte, Dashboards und Planungen machen. Du beschreibst in AICA, was du sehen willst. AICA schreibt die Dateien des Modells und ruft die Befehle auf, die du auch selbst eingeben kannst. Dieser Teil zeigt beides, damit du verstehst und prüfen kannst, was AICA tut.

## Einrichten

1. Installiere JSSDB und [AICA](https://github.com/Exc3pt10n/ai-code-assistant) ab Version 0.60.0, mit einem Sprachmodell. Starte AICA danach neu, sonst findet es den Befehl `jssdb` nicht.
2. Öffne in AICA den Ordner des Projekts, im Beispiel `JSSDB-Beispiel`. Wie du mit eigenen Daten anfängst, steht unter [Ein eigenes Projekt beginnen](eigenes-projekt.md).
3. AICA fragt, ob es die Anleitungen von JSSDB verwenden darf. Erlaube es, denn ohne sie kennt das Sprachmodell das Format nicht.

Läuft dein Sprachmodell in der Cloud, gehen alle Daten, die es liest, dorthin. Mit einem Modell auf dem eigenen Rechner bleiben sie dort.

## Vom Wunsch zum Dashboard

Im Beispiel gibt es Umsätze, aber noch keine Kosten. Die Datei `daten/Kosten_2026.csv` liegt bereit. Schreib in AICA zum Beispiel:

> Nimm daten/Kosten_2026.csv in das Modell auf und bau mir ein Dashboard mit Umsatz, Wareneinsatz, Kosten und Ergebnis je Monat für 2026.

Je genauer der Satz, desto besser: Nenne die Dateien, die Kennzahlen, wonach sie aufgeteilt werden, und die Formel von allem, was in keiner Spalte steht.

### 1. Nachsehen, was es schon gibt

```console
$ jssdb app suche JSSDB-Beispiel Umsatz Kosten Region
Schon da:
  Umsatz: Kennzahl 'umsatz' in auftraege
  Region: Merkmal 'region' in kunden
Fehlt:
  Kosten
Grundlage für einen Bericht:
  Sicht 'vertrieb' hat alles, was schon da ist
```

So baut AICA auf dem Vorhandenen auf, statt daneben ein zweites Modell anzulegen.

### 2. Die Datei aufnehmen

```console
$ jssdb app vorschlag JSSDB-Beispiel JSSDB-Beispiel/daten/Kosten_2026.csv
Angelegt:
  tabellen/kosten.yaml
Bitte klären, bevor Daten geladen werden:
  1. Alle Dateien, deren Name auf daten/Kosten_*.csv passt, gelten als Lieferungen derselben Art, …
  2. Eine Zeile ist eindeutig durch: monat, kostenart. Kommt sie noch einmal, ersetzt sie die alte. Stimmt das?
```

JSSDB errät Typen, Merkmale und Schlüssel aus den Werten. Was sich daraus nicht erkennen lässt, fragt es. AICA gibt diese Fragen an dich weiter. **Beantworte sie sorgfältig:** Ein falscher Schlüssel führt zu falschen Summen, ohne dass ein Fehler erscheint.

### 3. Verbinden und zeigen

Der Vorschlag legt für die Kosten eine eigene Sicht und einen Bericht an. Hier sollen Umsatz und Kosten aber in denselben Bericht. Also kommen die Kosten in die vorhandene Sicht, und die zwei Dateien sind überflüssig:

<!-- löschen: sichten/kosten_sicht.yaml berichte/kosten_bericht.yaml -->

```yaml
# sichten/vertrieb.yaml
sicht: vertrieb
vereint: [auftraege, kosten]
```

```yaml
# berichte/ergebnis.yaml
bericht: ergebnis
titel: Ergebnis je Monat
sicht: vertrieb
zeilen: [monat]
filter: {monat: {von: 202601, bis: 202612}}
kennzahlen: [umsatz, einsatz, kosten]
berechnet:
  ergebnis: {formel: umsatz - einsatz - kosten, nachkommastellen: 2, einheit: "€", bezeichnung: Ergebnis}
diagramm: {art: linien, kennzahlen: [ergebnis]}
```

```yaml
# uebersichten/ergebnis.yaml
uebersicht: ergebnis
titel: Ergebnis 2026
kacheln:
  - {bericht: ergebnis, als: zahl, breite: ganz, titel: Gesamt}
  - {bericht: ergebnis, breite: ganz}
  - {bericht: ergebnis, als: tabelle, breite: ganz}
```

Die Farben aller Seiten wählst du mit einer weiteren Datei, oder du sagst AICA „Nimm Grün als Farbe“. Zur Wahl stehen `blau` (wie ohne die Datei), `gruen`, `violett`, `orange` und `kontrast`. Ob die Seiten hell oder dunkel sind, bestimmt das Gerät des Lesers:

```yaml
# aussehen.yaml
farben: gruen
```

### 4. Prüfen, ansehen, laden

```console
$ jssdb app pruefen JSSDB-Beispiel
In Ordnung: 11 Merkmale, 4 Rohdaten, 4 Tabellen, 1 Sichten, 4 Berichte, 2 Übersichten, 1 Planungen
```

`pruefen` findet Fehler im Modell und nennt Datei und Zeile. `vorschau` zeigt, was ein Lauf ändern würde, ohne etwas zu ändern:

```console
$ jssdb app vorschau JSSDB-Beispiel
kosten_roh: 48 Zeilen (neu), Lieferung 1: daten/Kosten_2026.csv
auftraege: 1313 Zeilen (vorher 1313), unverändert
Das ist nur eine Vorschau, es wurde nichts geändert.
```

```console
$ jssdb app ausfuehren JSSDB-Beispiel
kosten: 48 Zeilen (neu), neu berechnet
Gespeichert.
```

Ein Lauf speichert alles oder nichts. Bricht er ab, sind alle Tabellen wie vorher.

### 5. Zahlen vergleichen

```console
$ jssdb app bericht JSSDB-Beispiel ergebnis
monat     umsatz   einsatz    kosten   ergebnis
202601  7.156,50  3.221,16  4.264,66    -329,32
Gesamt: umsatz 87.452,40, einsatz 39.363,88, kosten 51.418,79, ergebnis -3.330,27
```

Vergleiche mindestens eine Summe mit der Quelle. Hier ergibt die Spalte „Kosten €“ der CSV-Datei ebenfalls 51.418,79 €. So findest du Zeilen, die fehlen oder doppelt zählen.

`jssdb app starten JSSDB-Beispiel` zeigt das Dashboard im Browser:

![Dashboard mit Umsatz, Wareneinsatz, Kosten und Ergebnis](bilder/ergebnis.png)

Solange die Seite läuft, gehört ihr die Datenbank. Lade dann mit **Modell und Daten laden** auf der Seite, oder beende sie vorher.

## Das Modell erweitern

Neue Wünsche erweitern, was da ist. Du bekommst zum Beispiel eine Datei `Kundenarten.csv` und willst den Umsatz auch danach aufteilen:

<!-- datei: Kundenarten.csv -->
```csv
Kunde;Kundenart
K01;Gastronomie
K02;Gastronomie
K03;Hotel
K04;Büro
K05;Gastronomie
K06;Büro
K07;Hotel
K08;Gastronomie
```

```console
$ jssdb app vorschlag JSSDB-Beispiel Kundenarten.csv
Ergänzt:
  tabellen/kunden.yaml
    - felder: [kundenname, region]
    + felder: [kundenname, region, kundenart]
Bitte klären, bevor Daten geladen werden:
  1. Die Datei beschreibt das Merkmal 'kunde', zu dem es in 'kunden' schon Stammdaten gibt. Ich habe kundenart dort ergänzt, …
```

JSSDB hat erkannt, dass die Datei die vorhandenen Kunden beschreibt, und hängt die Spalte an deren Stammdaten. Danach steht `kundenart` in jedem Bericht zur Verfügung, der Kunden kennt:

```yaml
# berichte/umsatz_kundenart.yaml
bericht: umsatz_kundenart
titel: Umsatz nach Kundenart
sicht: vertrieb
zeilen: [kundenart]
aufriss: [region, kunde, monat]
filter: {monat: {von: 202601, bis: 202612}}
kennzahlen: [umsatz]
diagramm: balken
sortierung: umsatz
```

```console
$ jssdb app ausfuehren JSSDB-Beispiel
kunden: 8 Zeilen (vorher 8), neu berechnet
Gespeichert.
$ jssdb app bericht JSSDB-Beispiel umsatz_kundenart
Gastronomie  42.403,50
Gesamt: umsatz 87.452,40
```

Bevor etwas geändert oder gelöscht wird, zeigt `verwendung`, was davon abhängt:

```console
$ jssdb app verwendung JSSDB-Beispiel auftraege.umsatz
Davon hängt ab:
  Bericht ergebnis: berichte/ergebnis.yaml:7 (über vertrieb)
  Planung umsatzplanung: planungen/umsatzplanung.yaml:4 (über vertrieb)
```

## Neue Daten laden

Leg eine neue Datei zu den alten in `daten/`. Passt ihr Name zum Muster in der Tabelle, hier `Auftraege_*.csv`, lädt der nächste Lauf nur sie:

<!-- datei: JSSDB-Beispiel/daten/Auftraege_2027.csv -->
```csv
Auftrag;Position;Datum;Kunde;Artikel-Nr;Menge;Umsatz €
2027;1;04.01.2027;K01;A01;10;89,00
```

```console
$ jssdb app ausfuehren JSSDB-Beispiel
auftraege_roh: 1314 Zeilen (vorher 1313), Lieferung 3: daten/Auftraege_2027.csv
auftraege: 1314 Zeilen (vorher 1313), 1 Zeilen neu, 0 geändert
Gespeichert.
```

- **Eine Datei, die schon geladen ist, wird nicht noch einmal geladen.** Es zählt der Inhalt, nicht der Name.
- **Kommt ein Schlüssel wieder,** hier Auftrag und Position, ersetzt die neue Zeile die alte.
- **Enthält eine Datei jedes Mal alles,** gehört `lieferung: vollstaendig` in die Tabelle. Sonst bleiben gelöschte Zeilen stehen, und Summen zählen alte Zeilen doppelt. Davor warnen Vorschau und Lauf.
- **Datenbanken und Datenströme** gehen auch, siehe [Ein eigenes Projekt beginnen](eigenes-projekt.md#eine-datenbank-dazunehmen). Adresse und Passwort gibst du selbst ein, nie im Chat.

Mit einem Zeitplan läuft das von selbst, solange `jssdb app starten` läuft:

```yaml
# zeitplan.yaml
taeglich: ["06:30"]
```

Statt fester Uhrzeiten geht `alle_minuten: 15`.

## Eine Planung bauen

Eine Planung baut auf einer Sicht auf. Diese hier plant 2027, zeigt 2026 daneben, kennt ein Szenario und wird am Ende freigegeben:

```yaml
# planungen/umsatzplanung.yaml
planung: umsatzplanung
titel: Umsatzplanung 2027
basis: vertrieb
merkmale: [region, warengruppe, monat]
kennzahl: umsatz
versionen: [plan]
szenarien: {vorsichtig: plan}
freigabe: ja
zeigen: {von: 202601, bis: 202712}
planen: {von: 202701, bis: 202712}
prognose: {je: [warengruppe]}
```

Mit `prognose` bekommt die Planung einen Knopf, der aus dem bisherigen Verlauf Werte vorschlägt und auffällige Ist-Werte zeigt. Hier wird jede Warengruppe für sich vorhergesagt und dann auf die Regionen verteilt, weil einzelne Zeilen zu stark schwanken. `prognose: ja` sagt jede Zeile für sich vorher. Was dabei herauskommt und wie gut es an bekannten Monaten gepasst hätte, zeigt auch ein Befehl:

```console
$ jssdb app prognose JSSDB-Beispiel umsatzplanung
Prognose für Umsatzplanung 2027, Umsatz (€): 202701 bis 202712
Grundlage sind Ist-Werte bis 202612.
Im Test an bekannten Werten lag die Prognose um 24,5 % daneben, der Vorjahreswert um 28,9 %.
…
Espresso | Trend | 27,8 % | 30,0 % | 33.973,16 | ± 1.659,93
```

Eine Funktion füllt sie mit dem Vorjahr plus einem Prozentsatz, den man auf der Seite eingibt:

```yaml
# funktionen/vorjahr_plus.yaml
funktion: vorjahr_plus
planung: umsatzplanung
bezeichnung: Vorjahr plus Prozent
eingaben:
  prozent: {typ: "dezimal(5,2)", vorgabe: 5, bezeichnung: Prozent}
aus: funktionen/vorjahr_plus.sql
```

```sql
-- funktionen/vorjahr_plus.sql
SELECT region, warengruppe, monat + 100 AS monat, umsatz * (100 + :prozent) / 100 AS umsatz
FROM ist WHERE monat BETWEEN 202601 AND 202612
```

```console
$ jssdb app pruefen JSSDB-Beispiel
In Ordnung: 12 Merkmale, 5 Rohdaten, 5 Tabellen, 1 Sichten, 5 Berichte, 2 Übersichten, 1 Planungen
```

Auch wenn schon Werte eingegeben sind, kannst du die `merkmale` einer Planung noch ändern. `jssdb app vorschau` zeigt vorher, was mit den Eingaben geschieht:

- **Merkmal ergänzen:** Die bisherigen Eingaben stehen dort unter `(leer)`. Mit `bisher: {kunde: K01}` bekommen sie stattdessen einen festen Wert.
- **Merkmal entfernen:** Fallen dabei mehrere Werte zu einem zusammen, lehnt JSSDB das zuerst ab und nennt ein Beispiel. Ist es so gewollt, ergänze `entfallen: [warengruppe]`. Dann werden die Werte addiert.
- **Zurück:** Nimm das Merkmal wieder auf, dann ist auch die alte Aufteilung wieder da.

Danach müssen die Daten einmal geladen werden. Bis dahin zeigt die Seite statt der Planung nur diesen Hinweis. Neue Werte zählen zusätzlich zu dem, was unter `(leer)` steht. Willst du einen alten Wert aufteilen, verringere ihn dort.

## Mehrere Themen in einem Projekt

Kommt zum Vertrieb die Logistik dazu, gehört sie in dasselbe Projekt, denn zwei Projekte können keine Kunden und Artikel teilen. Jedes Thema wird ein Bereich:

```yaml
# bereiche/vertrieb.yaml
bereich: vertrieb
bezeichnung: Vertrieb
freigabe: []
```

Eine Zeile `bereich: vertrieb` in einer Datei des Modells ordnet sie zu, zum Beispiel:

```yaml
# berichte/umsatz_kundenart.yaml
bericht: umsatz_kundenart
bereich: vertrieb
titel: Umsatz nach Kundenart
sicht: vertrieb
zeilen: [kundenart]
aufriss: [region, kunde, monat]
filter: {monat: {von: 202601, bis: 202612}}
kennzahlen: [umsatz]
diagramm: balken
sortierung: umsatz
```

```console
$ jssdb app pruefen JSSDB-Beispiel
In Ordnung: 12 Merkmale, 5 Rohdaten, 5 Tabellen, 1 Sichten, 5 Berichte, 2 Übersichten, 1 Planungen
```

- Ohne die Zeile ist ein Teil gemeinsam, und alle Bereiche dürfen es benutzen. So sollte es bei Kunden, Artikeln und Organisation bleiben.
- Was unter `freigabe` steht, dürfen andere Bereiche benutzen, sonst nichts. `pruefen` meldet Verstöße.
- Jeder Bereich kann eigene Ladezeiten, Rollen und Auslieferungen haben. Mehr dazu unter [Areas](../platform.md#areas).

## Was AICA dich fragt, und warum

| Frage | Warum |
|---|---|
| Darf ich die Anleitung verwenden? | Sie enthält das Format und die Regeln. Nach einem Update von JSSDB fragt AICA wieder |
| Was macht eine Zeile eindeutig? | Davon hängt ab, ob eine neue Zeile dazukommt oder eine alte ersetzt |
| Ersetzen oder dazuzählen? | Eine Korrektur ersetzt den alten Wert, eine Nachbuchung kommt dazu |
| Ist diese Spalte dasselbe wie das Merkmal …? | Nur bei gleichem Namen erscheinen beide Quellen in einem Bericht |
| Enthält die Datei jedes Mal alles? | Sonst bleiben Zeilen stehen, die in der Quelle gelöscht sind |
| Wie rechnest du …? | Eine Formel, die in keiner Spalte steht, kann niemand erraten |
| Soll ich laden? | Erst nach der Vorschau, denn ein Lauf ändert die Datenbank |

Gib AICA nie ein Passwort. Es braucht keines.

## Zurücknehmen und aufbewahren

- **Rückgängig in AICA** nimmt Änderungen am Modell zurück, nicht die Daten. Der nächste Lauf rechnet dann mit dem alten Modell.
- **Mit Git** behältst du jeden Stand des Modells. Die Datenbank und die Nutzer gehören nicht hinein. JSSDB legt dafür passende `.gitignore`-Dateien an. Auch echte Daten gehören nicht hinein, siehe [Das Projekt in Git legen](pc-und-server.md#einmal-das-projekt-in-git-legen).

## Grenzen

- Ein Sprachmodell kann sich irren. Fehler im Format findet `pruefen`, eine falsche Formel nicht. Vergleiche deshalb Summen mit der Quelle.
- Die Befehle oben sind geprüft. Mit AICA unter Windows und einem lokalen Sprachmodell wurden bisher andere erfundene Aufgaben probiert: Personal, eine Bibliothek und Maschinenstillstände. Die verglichenen Zahlen stimmten. Andere Modelle können schlechter abschneiden.
- Arbeite nicht in einem Projekt, in dem andere gerade planen. Baue in einem eigenen und [liefere es aus](betreiben.md#ein-modell-ausliefern).
