# Ein eigenes Projekt beginnen

Für alle, die das [Beispiel](bauen-mit-aica.md) kennen und nun eigene Daten laden wollen: erst aus Dateien, dann aus einer Datenbank und aus einem Datenstrom. Mit AICA beschreibst du die Schritte in Worten, die Befehle darunter sind dieselben.

Als Vorlage dient eine erfundene Wohnungsgesellschaft. Sie will wissen, in welchem Stadtteil Mieten fehlen.

## Dateien hineinlegen

Ein Projekt ist ein Ordner, die Dateien kommen in dessen Unterordner `daten`. CSV, Excel und Parquet gehen. Jede Datei braucht genau eine Zeile mit Überschriften. Hat eine Arbeitsmappe mehrere Blätter mit denselben Überschriften, etwa eins je Jahr, kommen sie zusammen in eine Tabelle.

<!-- datei: wohnen/daten/Mieten_2026.csv -->
```csv
Fällig am;Wohnung;Sollmiete €;Gezahlt €
01.01.2026;W01;540,00;540,00
01.01.2026;W02;695,50;695,50
01.01.2026;W03;410,00;410,00
01.01.2026;W04;930,00;930,00
01.02.2026;W01;540,00;540,00
01.02.2026;W02;695,50;695,50
01.02.2026;W03;410,00;0,00
01.02.2026;W04;930,00;500,00
```

<!-- datei: wohnen/daten/Wohnungen.csv -->
```csv
Wohnung;Haus;Zimmer;Wohnfläche m²
W01;H1;2;54
W02;H1;3;71
W03;H2;1;38
W04;H3;4;96
```

<!-- datei: wohnen/daten/Haeuser.csv -->
```csv
Haus;Straße;Stadtteil;Baujahr
H1;Am Markt 3;Mitte;1998
H2;Kaiweg 12;Hafen;1971
H3;Kaiweg 14;Hafen;1974
```

Drei Dinge ersparen dir später Arbeit:

- **Gleiche Überschrift für dieselbe Sache.** Weil beide Dateien „Wohnung“ sagen, gehören sie zusammen.
- **Dieselben Nummern.** `W01` in der einen und `01` in der anderen Datei sind für JSSDB zwei Wohnungen.
- **Das Jahr im Namen.** Kommt `Mieten_2027.csv` dazu, lädt der nächste Lauf nur diese Datei.

### Wenn Dateien unsauber sind

Listen aus SAP und Excel musst du vorher nicht aufräumen. JSSDB liest, was eindeutig ist, und meldet den Rest, statt zu raten:

- **Das liest JSSDB selbst:** Beträge wie `100,00-`, leere Daten wie `00.00.0000`, SAP-Listen mit `|`, Strichen und Überschriften auf jeder Seite, Titel über der Tabelle, Umlaute aus Windows und Dateien in „Unicode Text“.
- **Summenzeilen** wie „Summe“, „Nord Ergebnis“ oder `**` lässt JSSDB weg, sobald `summenzeilen: weglassen` in der Tabelle steht. `vorschlag` schreibt das selbst hinein. JSSDB rechnet sie nach: Stimmt eine „Summe“ nicht, fehlen vielleicht Zeilen, und der Lauf bricht ab.
- **Das meldet JSSDB:** Zahlen, die als Text in der Zelle stehen und zweierlei bedeuten können (`1.500`), Formeln ohne Ergebnis, Zeilen mit zu vielen oder zu wenigen Werten, `#NV`, zerstörte Umlaute und lange Nummern, die Excel zu `4,00123E+12` gekürzt hat.
- **Das musst du selbst ändern:** Überschriften in mehreren Zeilen, Beträge in Klammern und Beträge mit `€` oder `%` in derselben Zelle.

Kommt so etwas erst in einer späteren Datei vor, sagt es der Lauf mit `Achtung`, oder er bricht ab und lädt nichts.

## Aufnehmen, das Wichtigste zuerst

Beginne mit der Datei, in der etwas geschieht: Mieten, Aufträge, Buchungen. Danach kommen die Listen, die sie beschreiben. In dieser Reihenfolge hängt JSSDB die Listen von selbst an. Andersherum geht es auch: Eine Liste, die nur Namen, Gruppen oder Größen enthält, wartet dann ohne eigenen Bericht, bis etwas dazukommt, das sie beschreibt.

```console
$ jssdb app vorschlag wohnen wohnen/daten/Mieten_2026.csv
Angelegt:
  berichte/mieten_bericht.yaml
Bitte klären, bevor Daten geladen werden:
  2. Eine Zeile ist eindeutig durch: faellig_am, wohnung. Kommt sie noch einmal, ersetzt sie die alte. Stimmt das?
$ jssdb app vorschlag wohnen wohnen/daten/Wohnungen.csv
Ergänzt:
  merkmale/wohnung.yaml
    + stammdaten: wohnungen
$ jssdb app vorschlag wohnen wohnen/daten/Haeuser.csv
Ergänzt:
  merkmale/haus.yaml
    + stammdaten: haeuser
    + text: strasse
```

Jede Wohnung kennt jetzt ihr Haus, und über das Haus Straße, Stadtteil und Baujahr. Prüfe die Zeilen unter „Ergänzt“: **Steht dort nichts, obwohl die Datei etwas Bekanntes beschreibt, ist die Verbindung nicht erkannt.** Dann trägst du `stammdaten: TABELLE` selbst in die Datei des Merkmals ein.

## Den ersten eigenen Bericht schreiben

```yaml
# berichte/rueckstand.yaml
bericht: rueckstand
titel: Mietrückstand nach Stadtteil
sicht: mieten_sicht
zeilen: [stadtteil]
aufriss: [strasse, wohnung, monat]
kennzahlen: [sollmiete, gezahlt]
berechnet:
  rueckstand: {formel: sollmiete - gezahlt, nachkommastellen: 2, einheit: "€", bezeichnung: Rückstand}
diagramm: {art: balken, kennzahlen: [rueckstand]}
```

```console
$ jssdb app pruefen wohnen
In Ordnung: 9 Merkmale, 3 Rohdaten, 3 Tabellen, 1 Sichten, 2 Berichte, 0 Übersichten, 0 Planungen
$ jssdb app ausfuehren wohnen
mieten: 8 Zeilen (neu), neu berechnet
Gespeichert.
$ jssdb app bericht wohnen rueckstand
Hafen       2.680,00  1.840,00      840,00
Mitte       2.471,00  2.471,00        0,00
Gesamt: sollmiete 5.151,00, gezahlt 4.311,00, rueckstand 840,00
```

Rechne eine Zahl nach: W03 fehlt im Februar ganz (410 €), W04 zum Teil (430 €), zusammen 840 €.

## Eine Datenbank dazunehmen

Die Reparaturen stehen in PostgreSQL. Richte die Quelle selbst ein, nicht über AICA, denn der Befehl fragt nach dem Passwort. Nimm einen Nutzer, der nur lesen darf:

```sh
jssdb app quelle wohnen technik postgresql://leser@db.firma.de:5432/technik
jssdb app quelle wohnen technik
jssdb app vorschlag wohnen public.reparaturen --quelle technik --name reparaturen
```

Der zweite Befehl zeigt die Tabellen, die dieser Nutzer lesen darf. Ab dem dritten ist alles wie bei einer Datei. Zwei Dinge sind anders:

- **Jeder Lauf liest die ganze Tabelle,** wenn du nichts anderes sagst. Hat sie eine Spalte, die nur wächst, etwa eine Nummer oder eine Änderungszeit, lädt `neu_ab: SPALTE` nur neue Zeilen. Gelöschte bemerkt JSSDB dann nicht. Aus PostgreSQL und SQL Server holt `vorschlag` mit `--aus-log` stattdessen nach dem ersten Lauf nur noch, was neu, geändert oder gelöscht ist. Dafür muss ein Verwalter der Datenbank sie einmal einrichten, siehe [Changes from the log of a database](../database-log.md).
- **Adresse und Passwort** bleiben auf diesem Rechner, in `zugang/quellen.yaml`. Auf einem Server und nach dem Wiederherstellen einer Sicherung richtest du die Quelle noch einmal ein. Was fehlt, zeigt `jssdb app einrichten wohnen`.

Andere Datenbanken gehen über ODBC, siehe [Datenbanken als Quellen](../platform.md#databases-as-sources). Messwerte aus InfluxDB lädt JSSDB direkt und danach nur noch neue, siehe [InfluxDB](../platform.md#influxdb).

## Dateien aus der Cloud dazunehmen

Legt ein anderes Programm seine Dateien in Amazon S3, einem Speicher mit demselben Protokoll oder in Azure ab, holt JSSDB sie dort. Nimm einen Zugang, der nur auflisten und lesen darf:

```sh
jssdb app quelle wohnen ablage s3://SCHLUESSEL@s3.eu-central-1.amazonaws.com/BUCKET
jssdb app quelle wohnen ablage
jssdb app vorschlag wohnen "abrechnung/*.csv" --quelle ablage
```

Der erste Befehl fragt nach dem geheimen Schlüssel, der zweite zeigt, welche Dateien dort liegen. Jeder Lauf holt nur neue und geänderte Dateien, und jede zählt einmal. Wird dort eine gelöscht, bleiben ihre Zeilen hier. Adressen für Azure und alles Weitere: [Dateien aus der Cloud](../platform.md#files-from-the-cloud).

## Eine Schnittstelle dazunehmen

Viele Programme im Internet, etwa für Shops oder Kundenpflege, geben ihre Daten über eine REST-Schnittstelle heraus. Was es dort gibt, steht in ihrer Beschreibung. Den Zugang legst du im Programm an, am besten einen, der nur lesen darf, und richtest ihn hier selbst ein:

```sh
jssdb app quelle wohnen portal rest:https://portal.firma.de/api/v1
jssdb app vorschlag wohnen "tickets?limit=100" --quelle portal --name ticket
```

- **Die Seiten** einer langen Liste findet `vorschlag` oft selbst. Sonst fragt es danach, und die Antwort steht in der Beschreibung der Schnittstelle.
- **Jeder Lauf liest alles.** Kennt die Schnittstelle einen Parameter für „geändert seit“, liest JSSDB mit `neu_ab` nur das Neue.
- **Welcher Art das Geheimnis ist,** sagt `--anmeldung`.

Alles Weitere steht unter [REST services as sources](../rest.md).

## Einen Datenstrom dazunehmen

Die Wärmezähler melden sich laufend über MQTT, zum Beispiel mit `{"wohnung": "W01", "zeit": "2026-12-31T10:00:00Z", "wh": 1200}`. Auch Kafka geht:

```sh
jssdb app quelle wohnen zaehler mqtt://leser@broker.firma.de:8883
jssdb app quelle wohnen zaehler
jssdb app vorschlag wohnen waerme/stand --quelle zaehler --name waerme
```

`quelle` und `vorschlag` hören bei MQTT einige Sekunden zu. In dieser Zeit muss etwas ankommen. Was `vorschlag` hört, hebt es für den ersten Lauf auf, und der Broker sammelt ab da weiter. Danach schaut die laufende Seite alle fünf Sekunden nach neuen, wenn es im Zeitplan steht:

```sh
# zeitplan.yaml
taeglich: ["06:30"]
alle_sekunden: 5
```

- **Offene Berichte aktualisieren sich dann selbst.**
- **Nachrichten gehen nicht verloren,** auch wenn JSSDB eine Weile nicht läuft, solange der Broker sie aufhebt. Bei MQTT muss der Sender dafür mit QoS 1 oder 2 senden, und nur mit QoS 2 kommt sicher keine doppelt. Mosquitto hebt ohne weitere Einstellung nur 1.000 Nachrichten auf.
- **Falsche Nachrichten** halten den Lauf nicht an. Sie stehen mit ihrem Grund unter **Ladeläufe**.
- **Ein Strom wird nie noch einmal gelesen,** auch nicht mit `--neu`. Überlege dir die Felder also vor dem ersten Laden.

Alles Weitere, auch zu Verschlüsselung und Kafka, steht unter [Streams as sources](../streams.md).

**SAP:** Änderungen aus SAP-Systemen lassen sich über OData oder über SLT und eine Datenbank laden. Das ist nur mit Nachbauten erprobt, noch nie mit einem echten SAP-System, und nicht jeder Weg ist nach den Regeln von SAP erlaubt. Lies vorher [Changes from SAP systems](../sap.md).

## Mehrere Quellen in einem Bericht

Mieten und Reparaturen haben Wohnung und Monat gemeinsam. Eine Sicht darüber stellt sie nebeneinander:

```sh
# sichten/ertrag.yaml
sicht: ertrag
vereint: [mieten, reparaturen]
```

Ein Bericht auf dieser Sicht rechnet dann zum Beispiel `gezahlt - kosten` je Stadtteil. Was nur eine der Quellen kennt, etwa das Gewerk, bleibt bei den Zahlen der anderen leer.

## Was erprobt ist

Die Schritte mit Dateien laufen bei jeder Änderung an JSSDB als Test. Die mit Datenbank und Datenstrom wurden am 31. Dezember 2026 einmal von Hand durchgespielt, mit 2.400 erfundenen Reparaturen in PostgreSQL 17 und 15.168 Nachrichten über Mosquitto. Die Summen stimmten mit einer eigenen Rechnung überein, auch nach einer Pause von JSSDB.
