<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Bereiche: mehrere Themen in einem Projekt

Gehört zu `SKILL.md` im selben Ordner.

Ein Projekt kann mehrere Themen haben, etwa Vertrieb und Logistik, die dieselben Kunden, Werke und Mitarbeiter benutzen. Jedes Thema ist ein Bereich. Leg dafür kein zweites Projekt an, denn zwei Projekte können nichts teilen.

```yaml
# bereiche/logistik.yaml
bereich: logistik
bezeichnung: Logistik
beschreibung: Transporte und Lager
freigabe: [bestaende]        # nur das dürfen andere Bereiche benutzen; ohne Angabe nichts
alle_minuten: 15             # freiwillig: eigene Ladezeit, auch taeglich: ["05:00"]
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
