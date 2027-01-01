<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Berichte mit eigenen Zeilen

Gehört zu `SKILL.md` im selben Ordner.

Zeilen in eigener Reihenfolge, jede mit einer Auswahl oder einer Formel, etwa eine Gewinn- und Verlustrechnung. Im Bericht: `zeilen: [ergebnis]` oder `spalten: ergebnis`.

```yaml
struktur: ergebnis           # strukturen/ergebnis.yaml
umfang: {kontoart: [E, A]}   # freiwillig: nur diese Zeilen. Was darin keine Auswahl trifft, steht unter (nicht zugeordnet)
einzeln: konto               # freiwillig: aufklappbar unter jeder Zeile
zeilen:
  umsatz: {bezeichnung: Umsatz, auswahl: {konto: {von: 4000, bis: 4999}}, vorzeichen: umgekehrt}
  kosten: {auswahl: [{konto: 5000}, {konto: 6000, bereich: IT}]}   # eine der Auswahlen genügt
  marge: {formel: 100 * (umsatz - kosten) / umsatz, nachkommastellen: 1, einheit: "%"}
```

**Monat, seit Jahresbeginn und Vorjahr nebeneinander:** eine Struktur in den Spalten, deren Auswahl dem Stichtag folgt.

```yaml
struktur: vergleich          # strukturen/vergleich.yaml, im Bericht: spalten: vergleich
zeilen:
  dieser_monat: {bezeichnung: Monat, auswahl: {monat: {zeitraum: monat}}}
  jahr: {bezeichnung: Seit Jahresbeginn, auswahl: {monat: {zeitraum: jahr, bis: stichtag}}}
  vorjahr: {bezeichnung: Vorjahr bis dahin, auswahl: {monat: {zeitraum: jahr, bis: stichtag, vor: 1}}}
  mehr: {bezeichnung: Veränderung, formel: 100 * (jahr - vorjahr) / vorjahr, nachkommastellen: 1, einheit: "%"}
```

`zeitraum` ist `tag`, `woche`, `monat`, `quartal` oder `jahr`, für ein Geschäftsjahr das Merkmal mit `beginnt`. `vor: 1` geht einen Zeitraum zurück, `{zeitraum: monat, letzte: 12}` nimmt zwölf Monate. Das geht genauso im `filter` eines Berichts oder einer Kachel: `{bericht: umsatz, als: zahl, filter: {monat: {zeitraum: monat}}}`. Ein Bericht mit so einer Struktur in den Spalten zeigt in einer Kachel mit `als: zahl` jede Spalte als große Zahl. Schreib dort nie feste Monate, wenn der Nutzer „dieser Monat“ oder „laufendes Jahr“ sagt. `sortierung: {nach: umsatz, spalte: mehr}` sortiert einen Bericht nach einer dieser Spalten, `richtung` und `hoechstens` gehen dazu. Mit `stichtag: waehlbar` im Bericht wählt der Leser den Tag.

## Umrechnen mit Kursen

Umrechnen kann ein Bericht mit `umrechnung: {kurse: geld, in: EUR, zum: monat}`, wenn eine Datei sagt, wo die Kurse stehen. `zum` ist das Merkmal der Sicht, dessen Wert den Kurs bestimmt, vom selben Typ wie `ab`.

```yaml
kurse: geld                  # kurse/geld.yaml
merkmal: waehrung            # die Einheit der Zeilen
tabelle: kurse               # ein Bestand mit schluessel: [von, nach, ab]
von: von                     # 1 von = kurs nach
nach: nach
faktor: kurs
ab: ab                       # freiwillig: gilt ab hier
```
