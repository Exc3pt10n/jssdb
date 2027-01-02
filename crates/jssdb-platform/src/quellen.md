<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Rohdaten aus einer Datenbank, InfluxDB, der Cloud, einer REST-Schnittstelle, einem Strom oder einem SAP-Dienst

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

## Messwerte aus InfluxDB

Wie eine Datenbank. Beginne mit `jssdb app quelle . messung` (Messungen) und `jssdb app vorschlag . MESSUNG --quelle messung`. Einrichten kann die Quelle nur der Nutzer: `jssdb app quelle . messung influxdb:https://SERVER:8086/DATENBANK` (Version 2 und 3, fragt nach dem Token) oder mit `NUTZER@` vor dem Server (Version 1, fragt nach dem Passwort).

- Die Abfrage steht bei Version 1 und 2 in InfluxQL, bei Version 3 in SQL. Flux geht nicht. Tags hinter `GROUP BY` sind auch Spalten: `SELECT mean("temp") AS "temp" FROM "luft" WHERE time <= now() GROUP BY time(1h), "halle" fill(none)`.
- `neu_ab: time` lädt nur Neues, `ueberlappung` sind Minuten für verspätete Werte. Frag den Nutzer, wie lange Geräte ohne Verbindung sein können. Bei Gruppen nach Zeit mindestens so lang wie eine Gruppe, und mach daraus einen `bestand` mit `ueberschreiben`, damit die letzte, unvollständige ersetzt wird.
- Mit `neu_ab` gehen in InfluxQL nur `COUNT`, `SUM`, `MEAN`, `MEDIAN`, `MODE`, `SPREAD`, `STDDEV`, `MIN`, `MAX`, `FIRST`, `LAST`, `PERCENTILE` und `DISTINCT`, und nur mit `GROUP BY time(...)`. Anderes (`DIFFERENCE`, `INTEGRAL`, `TOP`, `fill(previous)`, `LIMIT`) rechne in der Umrechnung.
- Lass `WHERE time <= now()` stehen: Ein Gerät mit falscher Uhr würde sonst alles Neue verdecken.
- Zeiten sind in UTC, nicht in Ortszeit. Sag das dem Nutzer, wenn nach Tagen oder Schichten ausgewertet wird.
- Kommazahlen schlägt `vorschlag` als `durchschnitt` vor. Bei Zählern und Mengen ist das falsch: frag nach.
- Ein falsch geschriebenes Feld meldet InfluxQL nicht, die Spalte bleibt leer.

## Dateien aus S3 oder Azure

Beginne mit `jssdb app quelle . ablage` (zeigt Muster für die Dateien dort) und `jssdb app vorschlag . "ORDNER/*.csv" --quelle ablage`. Einrichten kann die Quelle nur der Nutzer: `jssdb app quelle . ablage s3://SCHLUESSEL@s3.eu-central-1.amazonaws.com/BUCKET` oder `azure://KONTO@KONTO.blob.core.windows.net/CONTAINER`.

```yaml
tabelle: lager_roh
art: rohdaten
quelle: ablage
datei: "lager/jahr=*/monat=*/*.parquet"   # Pfad unter der Adresse der Quelle, je Teil höchstens ein *
felder:
  jahr: {typ: ganzzahl, aus_dateiname: 1}      # das erste *
  monat_nr: {typ: ganzzahl, aus_dateiname: 2}
  filiale: text
  menge: ganzzahl
```

CSV, Excel und Parquet, mit denselben Angaben wie bei Dateien im Projekt (`trennzeichen`, `blatt`, `lieferung: vollstaendig`). Ein Lauf holt nur neue und geänderte Dateien. Dort gelöschte Dateien bleiben hier geladen. Steht ein Wert nur im Ordner, gehört er meist in den Schlüssel, sonst ersetzt ein Monat den anderen.

## REST-Schnittstellen (Shop, CRM und andere, Antworten in JSON)

Lies zuerst die Beschreibung der Schnittstelle: Pfad, Seiten, Parameter für „geändert seit“, Art der Anmeldung. Einrichten kann die Quelle nur der Nutzer: `jssdb app quelle . shop rest:https://SERVER/api/v1`, das Geheimnis gibt er als Passwort ein. Mit Nutzer: `rest:https://NUTZER@SERVER/...`. Ohne Nutzer geht es als Bearer-Token mit, sonst `--anmeldung "kopfzeile X-Api-Key"`, `"parameter api_key"` oder `"oauth https://SERVER/token BEREICH"` (mit der ID der Anwendung als Nutzer). Beginne dann mit `jssdb app vorschlag . "orders?limit=100" --quelle shop --name bestellung`.

```yaml
tabelle: bestellung_roh
art: rohdaten
quelle: shop
abruf: orders?status=any&limit=100   # Pfad hinter der Adresse der Quelle
eintraege: orders                    # wo in der Antwort die Liste steht; ohne: die Antwort ist die Liste
zeilen_aus: positionen               # freiwillig: Liste in jedem Eintrag, jede Position wird eine Zeile
seiten: {verweis: kopfzeile}         # Adresse der nächsten Seite in der Kopfzeile Link
neu_ab: {feld: geaendert, parameter: updated_since}   # freiwillig: spätere Läufe fragen nur nach Neuem
ueberlappung: 10                     # dazu: so viele Minuten (Tage, Nummern) zurück
felder:
  id: ganzzahl
  kunde: {typ: text, spalte: customer.name}
  geaendert: {typ: zeitpunkt, spalte: updated_at}
  nummer: {typ: ganzzahl, aus_nachricht: nummer}
```

- `seiten` ist eines davon: `{verweis: kopfzeile}`, `{verweis: links.next}` (Adresse in der Antwort), `{merker: paging.next.after, parameter: after}`, `{letzte: id, parameter: starting_after, solange: has_more}`, `{nummer: page, ab: 1}`, `{versatz: offset}`. Ohne `seiten` kommt nur die erste Seite.
- Verlange in `abruf` eine feste Reihenfolge, am besten aufsteigend nach der Nummer. Sonst können beim Blättern Einträge fehlen. Der Lauf warnt davor.
- `neu_ab` sieht keine gelöschten Einträge. Ohne `neu_ab` ist die Tabelle ein Abbild. Mehr dazu: `form` (datum, zeitpunkt, ortszeit, sekunden, millisekunden), `beginn` (ab wann beim ersten Mal), `wert` mit `{wert}` darin, etwa `"modified gt {wert}"`.
- `kopfzeilen: {Notion-Version: "2022-06-28"}` für feste Angaben, nie für Geheimnisse.
- Abfragen per POST: `sende: '{"limit": 100}'` oder `graphql: |` mit der Abfrage darunter. Parameter sind dann Pfade darin, etwa `variables.after`. Der Nutzer muss das bei der Quelle mit `--darf-senden` erlauben. Nimm nur Abfragen, die nichts ändern.
- Haben die Einträge Namen statt Plätze (`{"2026-12-01": {...}}`), nimmt `aus_nachricht: schluessel` den Namen auf.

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

## Unsaubere Dateien aus SAP und Excel

In Tabellen mit `datei` gehen außerdem `summenzeilen: weglassen` (Zeilen wie `Summe`, `Nord Ergebnis` oder `**` werden nachgerechnet und nicht geladen; `behalten` schaltet nur den Hinweis ab) und `leerzeichen: weglassen` (Leerzeichen am Rand von Texten). `vorschlag` schreibt beides selbst, wenn es nötig ist. Filtere Summenzeilen nicht im SQL. Meldet ein Lauf, dass eine Summe nicht stimmt, frag den Nutzer, ob in der Datei Zeilen fehlen, und schalte die Prüfung nicht ab.

## Änderungen aus SAP

**Über einen OData-Dienst** (SAP Gateway, ODP): `entitaet` statt `thema`, sonst wie oben. Beginne mit `jssdb app vorschlag . AttrOf0CUSTOMER --quelle sap`. Der Vorschlag wertet `ODQ_CHANGEMODE` und `ODQ_ENTITYCNTR` schon aus. Der erste Lauf liest alles, jeder weitere nur Änderungen, aber nicht mit `alle_sekunden`. Kennt SAP den Merker nicht mehr, liest `jssdb app ausfuehren . --tabelle NAME_roh` neu.

**Über eine Datenbank, in die SLT schreibt:** eine gewöhnliche Datenbank als Quelle. Steht beim Löschen nur ein Kennzeichen in der Zeile (etwa `IUUC_OPERATION` oder `ZZSLTFLAG` mit I, U, D), erkennt der Vorschlag es und setzt `geloescht: weg`.

Weise den Nutzer darauf hin: SAP verbietet Programmen anderer Hersteller ODP über RFC, und die API-Richtlinie begrenzt auch, was über OData gelesen werden darf. Ob sein Vertrag es deckt, muss er mit SAP klären. Beides wurde nie an einem echten SAP-System versucht.
