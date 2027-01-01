# Testdaten vom Server

Läuft das Projekt auf einem Server, kommt von dort ein Ausschnitt der echten Daten auf diesen Rechner. Der Server ersetzt Vertrauliches, bevor er etwas schickt.

- Holen darf nur der Nutzer selbst: `jssdb app testdaten . https://SERVER --nutzer NAME` zeigt, was käme, und mit `--ja STAND` kommt es. Das Passwort gehört nie in den Chat.
- `jssdb app testdaten .` zeigt, welche Tabellen hier Testdaten sind. Solange sie das sind, liest `ausfuehren` ihre Dateien und Datenbanken nicht. `--loeschen` macht es rückgängig, frag vorher.
- Namen und Nummern sind erfunden, Beträge verfälscht. Nenn dem Nutzer Zahlen aus Testdaten nie als echte. Schlüssel passen zusammen, wo das Modell sie verbindet: gleiches Merkmal oder ein Join. Für einen ganz neuen Join zwischen Rohdaten muss das Modell erst ausgeliefert und neu geholt werden.
- Zeigt ein Bericht mit Testdaten weniger als erwartet, vergleicht das Modell vielleicht nach Größe oder Anfang, etwa `konto BETWEEN 5000 AND 6999`. Ersetzte Werte passen dann nicht. Schreib in SQL keine ersetzten Werte aus den Testdaten, die gibt es auf dem Server nicht.

Regeln stehen in `testdaten.yaml` im Projekt, alles darin ist freiwillig:

```yaml
hoechstens: 50000                   # Zeilen je Tabelle, sonst 100000
auswahl: {kunde: 10}                # von 10 % der Kunden alle Zeilen, in jeder Tabelle
felder: {konto: offen}              # Merkmal oder Spalte, für alle Tabellen
tabellen:
  kunden_roh: {bemerkung: leer}     # einzelne Spalten einer Tabelle
  gehaelter_roh: leer               # die ganze Tabelle ohne Zeilen
```

Umgang: `ersetzen`, `verfaelschen` (Zahlen), `jahr` (Datum, nur das Jahr bleibt), `leer`, `offen` (unverändert). Ohne Regel werden Texte und Nummern ersetzt, Beträge und Mengen verfälscht. Was eine Rolle mit `verborgen` verbirgt, kommt leer mit, in Testdaten fehlen diese Kennzahlen also. Werte, die im Modell stehen, etwa in einem `WHERE`, bleiben.

- **Frag, bevor du etwas auf `offen` setzt.** Dann verlassen echte Werte den Server.
- Die Regeln gelten erst, wenn der Nutzer das Modell ausgeliefert hat. Der Server nimmt seine eigene Fassung.
