<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Rohdaten aus einer Datenbank

Gehört zu `SKILL.md` im selben Ordner.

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
