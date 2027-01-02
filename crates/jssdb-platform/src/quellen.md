<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Rohdaten aus einer Datenbank, einem Strom oder einem SAP-Dienst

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

**Nur Änderungen aus dem Log** (PostgreSQL ab 14, SQL Server ab 2016): `jssdb app vorschlag . SCHEMA.TABELLE --quelle erp --aus-log`. Der erste Lauf liest alles, jeder weitere nur neue, geänderte und gelöschte Zeilen, auch mit `alle_sekunden`. Gut für große Tabellen, in denen sich wenig ändert, und wenn Gelöschtes auffallen muss.

```yaml
tabelle: auftrag_roh
art: rohdaten
quelle: erp
aenderungen_von: vertrieb.auftrag                 # statt abfrage
felder:
  id: ganzzahl
  nummer: {typ: ganzzahl, aus_nachricht: nummer}        # für 'reihenfolge' im bestand
  geloescht: {typ: ja_nein, aus_nachricht: geloescht}   # für 'geloescht' im bestand; auch: zeit
```

Jede Änderung ist eine Zeile der `rohdaten`. Den Stand ergibt erst ein `bestand` mit `reihenfolge` und `geloescht`, den der Vorschlag anlegt; werte nie die `rohdaten` selbst aus. Fehlt in der Datenbank etwas, nennt die Meldung die Befehle dafür. Gib sie dem Nutzer für den Verwalter der Datenbank, führe sie nicht selbst aus. Sag ihm bei PostgreSQL auch: Lädt JSSDB lange nicht, hebt die Datenbank ihr Log auf, bis dort die Platte voll ist. Vor dem Aufgeben eines Projekts deshalb `jssdb app quelle . erp --loeschen`.

Eine Quelle richtet nur der Nutzer selbst ein, mit `jssdb app quelle . erp postgresql://NUTZER@SERVER:5432/DATENBANK`. Adresse und Passwort gehören weder in das Modell noch in den Chat.
Welche Quellen, Nachrichten und Geheimnisse auf diesem Rechner noch fehlen, zeigt `jssdb app einrichten .`, etwa nach dem Wiederherstellen oder einem `git clone`. Die Befehle darin gibt der Nutzer selbst ein.

## Nachrichten aus Kafka oder MQTT

Beginne mit `jssdb app quelle . halle` (Themen) und `jssdb app vorschlag . THEMA --quelle halle`. Einrichten kann die Quelle nur der Nutzer: `jssdb app quelle . halle mqtt://NUTZER@SERVER:8883` oder `kafka://NUTZER@SERVER:9093`.

```yaml
tabelle: messwerte_roh
art: rohdaten
quelle: halle
thema: "halle/+/messwert"        # Kafka: Name des Themas. MQTT: + ist eine Ebene, # alle weiteren
zeilen_aus: werte                # freiwillig: jeder Eintrag dieser Liste in der Nachricht wird eine Zeile
felder:
  nummer: {typ: ganzzahl, aus_nachricht: nummer}   # Reihenfolge, in der die Zeilen kamen
  maschine: {typ: text, aus_nachricht: thema/2}    # auch: thema, zeit, schluessel (nur Kafka), inhalt
  zeit: {typ: zeitpunkt, spalte: kopf.zeit}        # Pfad im JSON
  wert: dezimal(12,3)
```

- Nachrichten sind JSON. Steht nur ein Wert darin, nimm `aus_nachricht: inhalt`.
- Falsche Nachrichten werden aussortiert (`plattform_fehler`), wenn nichts anderes dasteht.
- Soll nur der letzte Stand gelten, mach daraus einen `bestand` mit `reihenfolge: nummer` und nimm `nummer` in die Umrechnung auf. `geloescht: weg` nennt dazu eine Spalte der Umrechnung, die sagt, dass der Schlüssel weg ist, in Kafka meist `inhalt IS NULL AS weg`.
- Ein Strom wird nie neu gelesen. Deshalb darf eine Spalte dazukommen, aber keine wegfallen oder ihren Typ ändern. Sonst braucht die Tabelle einen neuen Namen.
- `alle_sekunden: 5` in `zeitplan.yaml` holt neue Nachrichten laufend. MQTT: Nur mit QoS 2 kommt jede genau einmal; mit QoS 1 kann nach einer Unterbrechung eine doppelt kommen. Sag das dem Nutzer, wenn gezählt oder addiert wird.

## Änderungen aus SAP

**Über einen OData-Dienst** (SAP Gateway, ODP): `entitaet` statt `thema`, sonst wie oben. Beginne mit `jssdb app vorschlag . AttrOf0CUSTOMER --quelle sap`. Der Vorschlag wertet `ODQ_CHANGEMODE` und `ODQ_ENTITYCNTR` schon aus. Der erste Lauf liest alles, jeder weitere nur Änderungen, aber nicht mit `alle_sekunden`. Kennt SAP den Merker nicht mehr, liest `jssdb app ausfuehren . --tabelle NAME_roh` neu.

**Über eine Datenbank, in die SLT schreibt:** eine gewöhnliche Datenbank als Quelle. Steht beim Löschen nur ein Kennzeichen in der Zeile (etwa `IUUC_OPERATION` oder `ZZSLTFLAG` mit I, U, D), erkennt der Vorschlag es und setzt `geloescht: weg`.

Weise den Nutzer darauf hin: SAP verbietet Programmen anderer Hersteller ODP über RFC, und die API-Richtlinie begrenzt auch, was über OData gelesen werden darf. Ob sein Vertrag es deckt, muss er mit SAP klären. Beides wurde nie an einem echten SAP-System versucht.
