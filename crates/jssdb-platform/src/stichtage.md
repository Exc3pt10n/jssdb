<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Stichtage und Beziehungen

Gehört zu `SKILL.md` im selben Ordner.

**Gültig von bis:** Gilt eine Zeile nur für eine Zeit, etwa eine Beziehung, ein Vertrag oder ein Preis, bekommt der Bestand `gilt: {von: gueltig_ab, bis: gueltig_bis}`, beides Merkmale vom Typ `datum`, `gueltig_ab` im Schlüssel und `gueltig_bis` in `felder`. Sichten, Stammdaten und Hierarchien sehen dann nur, was am Stichtag gilt. Umrechnungen sehen alles.

```yaml
# tabellen/beziehungen.yaml
tabelle: beziehungen
art: bestand
schluessel: [objekt, ziel, gueltig_ab]
felder: [gueltig_bis]
gilt: {von: gueltig_ab, bis: gueltig_bis}   # beide Tage zählen mit, leer heißt ohne Ende
aus: umrechnungen/beziehungen.sql
```

**Stammdaten und Hierarchien** können sich auch ohne `gilt` ändern: Dann ist der Schlüssel `[produkt, gueltig_ab]` mit `gueltig_ab` als Merkmal vom Typ `datum`, und jede Zeile gilt bis zur nächsten. Bei einer Hierarchie aus einer Tabelle ist es `[knoten, gueltig_ab]`. Berichte nehmen den Stand von heute oder den von `stichtag: 2027-01-31`.

**Dateien aus SAP HR** (HRP1000, HRP1001, HRPAD31, PA0002): Leg sie in einen Ordner und ruf `jssdb app vorschlag` für eine davon auf. Das legt für alle zusammen Modell, Berichte und Übersicht an. Ändere danach nur, was der Nutzer anders will.

**Ketten von Beziehungen** (Abteilung, Stelle, Person) verbindet eine Sicht mit Abfrage. Bedingungen für die Gültigkeit gehören nicht hinein, die setzt die Plattform:

```yaml
# sichten/besetzung.yaml
sicht: besetzung
aus: sichten/besetzung.sql   # liefert genau die Merkmale und Kennzahlen; :stichtag ist der Tag
merkmale: [abteilung, stelle, person]
kennzahlen:
  stellen: {typ: ganzzahl}
  personen: {typ: ganzzahl, zusammenfassen: {verschiedene: person}}   # im SQL: 1 AS personen
```

```sql
-- sichten/besetzung.sql
SELECT a.objekt AS abteilung, a.ziel AS stelle, p.ziel AS person, 1 AS stellen, 1 AS personen
FROM beziehungen AS a JOIN beziehungen AS p ON p.objekt = a.ziel
```

Beliebig viele Ebenen (Einheit unter Einheit) verfolgt `WITH RECURSIVE ... UNION ...` in derselben Abfrage. Hat eine Person zwei Stellen, sind das zwei Zeilen. Deshalb zählt `verschiedene` sie einmal.

Im Bericht lässt `stichtag: waehlbar` den Leser den Tag wählen, ebenso in einer Übersicht, deren Berichte das alle haben. `verlauf: {schritt: monat, anzahl: 12}` statt `spalten` zeigt denselben Bericht an mehreren Tagen, auch mit `quartal` oder `jahr`:

```yaml
# berichte/besetzung_verlauf.yaml
bericht: besetzung_verlauf
sicht: besetzung
stichtag: waehlbar
verlauf: {schritt: monat, anzahl: 12}
zeilen: [abteilung]
aufriss: [person]
kennzahlen: [stellen, personen]
```

Auf der Befehlszeile: `jssdb app bericht . besetzung_verlauf --stichtag 2026-06-30`.

**Übersicht zu jedem Zeitpunkt:** `stichtag: waehlbar` gehört in die Übersicht und in jeden ihrer Berichte. Nimm einen Bericht mit `verlauf`, `diagramm: linien` und einer einzigen Kennzahl für die Entwicklung, und je Frage einen ohne `verlauf` für den Stand am Tag. Gibt es Einheiten unter Einheiten, leg eine Hierarchie mit `tabelle` an und nimm sie in `zeilen`, dann zählt jede Einheit alles darunter mit.

Steht eine Beziehung in den Daten zweimal, einmal von jeder Seite, nimm nur eine Richtung. Zähl in `vorschau` die Zeilen jeder Tabelle nach: 0 Zeilen heißt meist, dass eine Bedingung nicht zu den Daten passt.

**Einheit am Tag des Ereignisses:** Eine Sicht nimmt die Einheit vom Stichtag. Soll eine Buchung oder Schicht dort zählen, wo die Person an dem Tag war, dann leg die Zuordnung einmal als Bestand mit `gilt` an und verbinde sie in der Umrechnung über den Tag, für jede weitere Tabelle dieselbe. Das zeigt auch, ob an dem Tag ein Schein oder Vertrag galt.

```sql
SELECT s.datum, s.person, z.abteilung, s.stunden
FROM schichten_roh AS s LEFT JOIN zuordnung AS z ON z.person = s.person AND s.datum BETWEEN z.gueltig_ab AND z.gueltig_bis
```

Hat jemand am selben Tag zwei Zuordnungen, verdoppelt das die Zeile. Frag dann, welche zählt oder wie geteilt wird, und vergleiche die Summe mit der Quelle. Fehlt das Ende, nimm `COALESCE(gueltig_bis, DATE '9999-12-31')`. Schreibt ein anderes System Nummern ohne führende Nullen, hilft `LPAD(person, 8, '0')`.

**Rollen:** `werte: {organisation: {aus: zustaendig}}` nimmt die Werte aus einer Tabelle oder Sicht mit den Merkmalen `nutzer` und dem genannten, etwa wer welche Abteilung leitet. Rechte gelten immer nach dem Stand von heute, auch für alte Stichtage. Kommen sie aus Tabellen, auch über eine Hierarchie mit `tabelle`, kann eine neue Lieferung ändern, wer was sieht. Sag das dem Nutzer.
