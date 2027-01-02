<!-- Geschrieben von "jssdb app anleitung". Dieser Befehl ersetzt die Datei. -->
# Rohdaten aus einer Datenbank, einer REST-Schnittstelle, einem Strom oder einem SAP-Dienst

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
Welche Quellen, Nachrichten und Geheimnisse auf diesem Rechner noch fehlen, zeigt `jssdb app einrichten .`, etwa nach dem Wiederherstellen oder einem `git clone`. Die Befehle darin gibt der Nutzer selbst ein.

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

## Änderungen aus SAP

**Über einen OData-Dienst** (SAP Gateway, ODP): `entitaet` statt `thema`, sonst wie oben. Beginne mit `jssdb app vorschlag . AttrOf0CUSTOMER --quelle sap`. Der Vorschlag wertet `ODQ_CHANGEMODE` und `ODQ_ENTITYCNTR` schon aus. Der erste Lauf liest alles, jeder weitere nur Änderungen, aber nicht mit `alle_sekunden`. Kennt SAP den Merker nicht mehr, liest `jssdb app ausfuehren . --tabelle NAME_roh` neu.

**Über eine Datenbank, in die SLT schreibt:** eine gewöhnliche Datenbank als Quelle. Steht beim Löschen nur ein Kennzeichen in der Zeile (etwa `IUUC_OPERATION` oder `ZZSLTFLAG` mit I, U, D), erkennt der Vorschlag es und setzt `geloescht: weg`.

Weise den Nutzer darauf hin: SAP verbietet Programmen anderer Hersteller ODP über RFC, und die API-Richtlinie begrenzt auch, was über OData gelesen werden darf. Ob sein Vertrag es deckt, muss er mit SAP klären. Beides wurde nie an einem echten SAP-System versucht.
