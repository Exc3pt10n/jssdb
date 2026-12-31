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
