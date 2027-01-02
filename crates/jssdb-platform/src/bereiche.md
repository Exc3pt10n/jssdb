<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Bereiche: mehrere Themen in einem Projekt, und was Läufe startet

Gehört zu `SKILL.md` im selben Ordner.

Ein Projekt kann mehrere Themen haben, etwa Vertrieb und Logistik, die dieselben Kunden, Werke und Mitarbeiter benutzen. Jedes Thema ist ein Bereich. Leg dafür kein zweites Projekt an, denn zwei Projekte können nichts teilen.

```yaml
# bereiche/logistik.yaml
bereich: logistik
bezeichnung: Logistik
beschreibung: Transporte und Lager
freigabe: [bestaende]        # nur das dürfen andere Bereiche benutzen; ohne Angabe nichts
alle_minuten: 15             # freiwillig: eigene Ladezeit, siehe "Was Läufe startet"
```

Jede andere Datei des Modells sagt mit einer Zeile, wohin sie gehört. Ohne sie ist das Teil gemeinsam, und alle dürfen es benutzen:

```yaml
# tabellen/bestaende.yaml
tabelle: bestaende
bereich: logistik
```

## Regeln

- **Gemeinsam** sind Merkmale und Stammdaten, die mehrere Themen brauchen: Organisation, Mitarbeiter, Material, Zeit, Währungen. Sie stehen nur einmal im Modell. Gemeinsames darf nichts benutzen, was zu einem Bereich gehört.
- **Ein Bereich benutzt vom anderen nur, was dieser freigibt.** Mit einer Tabelle oder Sicht sind auch ihre Merkmale freigegeben, mit einem Merkmal seine Stammdaten.
- Meldet `pruefen`, dass etwas nicht freigegeben ist, dann bau es nicht nach. Frag den Nutzer, ob der andere Bereich es freigibt oder ob es gemeinsam wird (Zeile `bereich` weg).
- Bevor du etwas Freigegebenes oder Gemeinsames änderst, zeigt `jssdb app verwendung . NAME`, welche Bereiche es trifft. Sag das dem Nutzer.
- In einer Rolle mit `bereich` heißt `alle`: alle Berichte oder Planungen dieses Bereichs, auch künftige.

## Befehle

- `jssdb app vorschlag . datei.csv --bereich logistik` legt Tabellen, Sicht und Bericht im Bereich an und den Bereich selbst, falls er fehlt. Neue Merkmale und Stammdaten bleiben gemeinsam, damit andere sie finden.
- `jssdb app ausfuehren . --bereich logistik` lädt nur dessen Quellen und rechnet alles neu, was darauf beruht, auch in anderen Bereichen. `gemeinsam` steht für alles ohne Bereich.
- `jssdb app ausliefern . https://SERVER --nutzer NAME --bereich logistik` bringt nur diesen Bereich auf den Server. Passt er nicht zu dem, was dort steht, ändert sich nichts. Gemeinsames zuerst: `--bereich gemeinsam`.

## Was Läufe startet

`zeitplan.yaml` gilt für das ganze Projekt, dieselben Angaben in `bereiche/NAME.yaml` nur für diesen Bereich. Sie wirken, solange `jssdb app starten .` läuft.

```yaml
# bereiche/logistik.yaml, zusätzlich zu den Zeilen oben
taeglich: ["05:00", "13:00"]
wochentage: [mo, di, mi, do, fr]   # oder monatstage: [1, letzter]; beide nur mit taeglich
bei_datei: ja                      # auch, sobald eine neue oder geänderte Datei einer Tabelle da ist
nach: [vertrieb, gemeinsam]        # aber erst, wenn diese seit dem letzten Lauf neu geladen sind
wiederholen: {hoechstens: 3, nach_minuten: 5}   # wenn ein Lauf scheitert, der von selbst begann
```

```yaml
# zeitplan.yaml, wenn Gemeinsames (alles ohne Bereich) eigene Ladezeiten braucht
gemeinsam:
  taeglich: ["04:00"]
```

- `taeglich`, `alle_minuten` und `bei_datei` sind Auslöser, einer genügt. `nach` ist eine Bedingung, die immer gilt. Steht nur `nach` da, beginnt der Lauf, sobald alle genannten fertig sind. `nach` gibt es nicht für das ganze Projekt.
- Nimm `nach` nur, wenn die Quellen eine Reihenfolge brauchen. Was auf geladenen Tabellen beruht, rechnet jeder Lauf von selbst nach, auch in anderen Bereichen.
- `bei_datei: daten/fertig.txt` wartet auf diese eine Datei. Nimm das, wenn mehrere Dateien zusammengehören: Der Absender schreibt sie als letzte. `bei_datei` sieht nur Dateien im Projekt, nicht in der Cloud; dafür gibt es `alle_minuten`.
- `alle_sekunden: 10` in `zeitplan.yaml` holt zwischen den Läufen neue Zeilen für Tabellen mit `neu_ab`.
- `jssdb app laeufe .` zeigt am Ende, was von selbst startet und wann.
