---
name: jssdb-planung
description: Planungen mit Eingabemaske, Prognosen, auffällige Werte, Rechenfunktionen, Szenarien, Rollen und Rechte dieses JSSDB-Projekts anlegen oder ändern, Projekt auf einen Server bringen
---
<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei, eigene Regeln gehören nach .aica/regeln.md oder AGENTS.md. -->
# Planungen und Rechte in einem JSSDB-Projekt

Tabellen, Sichten und Berichte und wie du vorgehst, beschreibt die Anleitung `jssdb-modell`. Lies sie zuerst. Auch hier gilt: nach jeder Änderung `jssdb app pruefen .`, und keine Schlüssel erfinden.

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
filter: {produktgruppe: [Obst, Gemüse]}   # freiwillig: nur diese Werte gehören zur Planung
hierarchie: sortiment        # freiwillig: Knoten mit Summen, die man verteilen kann
# statt hierarchie: struktur: ergebnis, dann plant man in den Zeilen einer Struktur mit `einzeln`
szenarien:                   # freiwillig: speichert nur die Abweichung von einer Version
  optimistisch: plan
aktiv: nein                  # freiwillig: abgeschaltet, niemand sieht sie; Eingaben bleiben, statt die Datei zu löschen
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

**Prognose** (freiwillig): `prognose: ja` in der Datei der Planung. Das letzte Merkmal muss ein Monat oder Quartal sein.

```yaml
prognose: ja                 # je Zeile der Planung eine Reihe
# oder prognose: {je: [produkt]}   # eine Reihe je Produkt, verteilt auf die Zeilen wie im letzten Jahr
```

- Auf der Seite gibt es dann den Knopf **Prognose**. JSSDB rechnet selbst, ohne dich: Es prüft vier Verfahren an bekannten Monaten und nimmt eines nur, wenn es den Vorjahreswert schlägt. Schreib dafür keine eigene Funktion und rechne keine Prognose im Chat aus.
- Nimm `je`, wenn einzelne Zeilen wenige oder sehr schwankende Werte haben, etwa jeder Artikel bei jedem Kunden.
- Sieh das Ergebnis mit `jssdb app prognose . PLANUNG` an (die Seite darf dabei nicht laufen) und erklär es: bis zu welchem Monat Werte zählen, den Fehler im Test neben dem des Vorjahreswerts, und die auffälligen Werte. Ist der Fehler kaum kleiner, sag das.
- Ein angefangener letzter Monat zählt nicht mit. Das erkennt JSSDB, wenn die Sicht oder ihre Rohdaten den Tag haben. Gibt es nur den Monat, frag, ob der letzte vollständig ist. Wenn nicht: `--bis 202611`, auf der Seite „Ist-Werte zählen bis“.
- Auffällige Werte sind Hinweise, keine Fehler. Ändere deshalb nie Daten.
- In die Planung übernimmt sie der Nutzer auf der Seite. Die Werte lassen sich dort anpassen.
- Ab anderthalb Jahren gibt es einen Test und eine Spanne, ab zwei Jahren zählt die Jahreszeit mit.

**Rolle** (freiwillig): was jemand sehen und tun darf. Was keine Rolle erlaubt, ist verboten. Die Rolle `alles` gibt es immer.

```yaml
# rollen/vertrieb.yaml
rolle: vertrieb
berichte: [absatz_bericht]   # oder alle, zu denen `werte` passt
planungen: [absatzplanung]   # oder alle: ansehen und ändern
ansehen: []                  # Planungen nur zum Ansehen, oder alle
verborgen: []                # etwa [marge]: fehlt überall, auch was daraus berechnet ist
werte:                       # freiwillig: nur Zeilen mit diesen Werten
  produktgruppe: [Obst]
laden: nein                  # ja: darf Daten laden
freigeben: nein              # ja: darf Planungen freigeben, die sie ganz sieht
hochladen: [absatz_roh]      # oder alle: Rohdaten, für die sie auf der Seite Dateien hochladen darf
sperren: nein                # ebenso
```

Nutzer legt nur der Nutzer selbst an, mit `jssdb app nutzer . NAME --rollen vertrieb`. Das Passwort, das er zeigt, gehört nicht in den Chat. Lies nie den Ordner `zugang/`.

## Vorsicht

- Frag, bevor du eine Rolle erweiterst oder ihre `werte` oder `verborgen` entfernst: Dann sehen Menschen mehr Daten.
- Frag, bevor du eine Planung umbenennst oder ihre Merkmale änderst: Das betrifft eingegebene Werte. Umbenannt beginnt sie leer.
- Merkmale einer Planung mit Eingaben ändern: zeig zuerst `jssdb app vorschau .`. Ein neues Merkmal ist bei alten Eingaben `(leer)`, außer du nennst `bisher: {region: Nord}`. Fallen beim Entfernen Werte zusammen, lehnt JSSDB das ab. Erst wenn der Nutzer das Zusammenzählen will, ergänze `entfallen: [region]`.
- Nach einer solchen Änderung zeigt die Seite die Planung erst wieder, wenn die Daten geladen sind. Biete `jssdb app ausfuehren .` an, und lädt der Nutzer nicht, sag ihm, dass es noch nötig ist. Sag vorher nicht, die alten Werte stünden schon unter `(leer)`. Neue Werte zählen zusätzlich zum alten `(leer)`-Wert: Wer ihn aufteilt, muss ihn dort verringern.
- Auf einen Server bringt `jssdb app ausliefern . https://SERVER --nutzer NAME` den letzten Commit. Ohne `--ja` ist das nur eine Vorschau. Mit `--ja` erst, wenn der Nutzer sie gesehen und zugestimmt hat. Das Passwort gibt nur er selbst ein, nie im Chat.
- Zahlen in diesem Projekt können Testdaten vom Server sein: `jssdb app testdaten .` sagt es. Was dann gilt und wie der Nutzer sie holt, steht in `.agents/skills/jssdb-modell/testdaten.md`.
- Planwerte stehen nur in der Datenbank. Ändere nie etwas im Ordner `datenbank/`.

**Kurse für Geplantes** (freiwillig): In der `umrechnung` eines Berichts nimmt `plankurse: NAME` für Geplantes andere Kurse, `NAME` ist eine Datei in `kurse/`. Stehen mehrere Kursarten in einer Tabelle, wählt `filter: {kurstyp: M}` in dieser Datei eine.
