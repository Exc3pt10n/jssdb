# Änderungen

Was sich für Nutzer und Betreiber ändert, die neueste Version zuerst. Was die Nummern bedeuten und was bei einem Update sicher ist: [Versionen und Updates](docs/handbuch/versionen.md).

## 0.3.0

Noch in Arbeit.

**Vor dem Update**

- Rufe in Projekten, an denen mit AICA gebaut wird, einmal `jssdb app anleitung PROJEKT` auf, damit AICA das Neue kennt.
- Eine Datenbank, in der jemand eine View, einen Schlüssel, eine Bedingung, einen Vorgabewert, eine Spalte mit Zeitzone oder eine Dezimalzahl mit mehr als 18 Stellen anlegt, wechselt auf Format 3. 0.2.0 kann sie dann nicht mehr öffnen. Der Stand davor bleibt im Ordner `datenbank/format-2`. Wer nichts davon nutzt, bei dem ändert sich das Format nicht. Die Anwendungen der Plattform nutzen es nicht.

**Neu**

- **Eigene Ansichten**: Wer einen Bericht oder eine Übersicht gefiltert, aufgeteilt oder sortiert hat, speichert das unter einem Namen. Die Ansicht steht im Menü unter „Meine Ansichten“, nur für diese Person und immer mit den neuesten Zahlen.
- **Ampeln** in Berichten, Kacheln und Excel-Dateien: `ampeln: {marge: {gruen_ab: 20, gelb_ab: 10}}` im Bericht oder `ampel` an der Zeile einer Struktur. Jede Farbe hat ihre eigene Form, und die Grenzen stehen unter der Tabelle.
- **Von der Zahl zu den Belegen**: Mit `belege: [belegnr, datum, kunde]` im Bericht öffnet ein Klick auf eine Zahl die einzelnen Zeilen dahinter, mit Summe und als Excel- oder CSV-Datei. Die Rechte der Rollen gelten auch dort. Ohne `belege` zeigt ein Bericht keine einzelnen Zeilen.
- **Prognose** in Planungen nach Monaten oder Quartalen: Mit `prognose: ja` im Modell schlägt JSSDB Werte aus dem bisherigen Verlauf vor, mit einer unteren und oberen Grenze. Jedes Verfahren muss an bekannten Monaten besser sein als der Vorjahreswert, sonst gilt dieser. Ein angefangener letzter Monat zählt nicht mit. Ein Klick übernimmt die Prognose in die Planung, dort lässt sie sich anpassen oder zurücknehmen.
- Auffällige Ist-Werte stehen daneben, und ein Lauf weist darauf hin, wenn im letzten ganzen Monat neue dazukommen. Beides auch mit `jssdb app prognose`.
- Dateien aus der Cloud: CSV, Excel und Parquet aus Amazon S3, aus Speichern mit demselben Protokoll und aus Azure Blob Storage, auch mit Mustern wie `lager/jahr=*/monat=*/*.parquet`. Jeder Lauf holt nur neue und geänderte Dateien. Ausprobiert mit Nachbauten auf dem eigenen Rechner, noch nicht mit einem echten Azure-Konto oder einem privaten Bucket bei Amazon.
- **Änderungen aus dem Log einer Datenbank** (PostgreSQL ab Version 14, SQL Server ab 2016): `jssdb app vorschlag PROJEKT TABELLE --quelle NAME --aus-log` legt eine Tabelle an, die nach dem ersten Lauf nur noch neue, geänderte und gelöschte Zeilen holt, auf Wunsch alle paar Sekunden. Ein Verwalter der Datenbank muss das dort einmal erlauben, die Befehle nennt JSSDB. Achtung: Lädt JSSDB lange nicht, hebt PostgreSQL sein Log auf und braucht dafür Platz.
- **REST-Schnittstellen als Quelle**, etwa von Shops oder Programmen für Kundenpflege: `jssdb app quelle PROJEKT NAME rest:https://SERVER/PFAD`, danach schlägt `vorschlag` aus einer Antwort ein Modell vor. JSSDB liest alle Seiten, fragt auf Wunsch nur nach dem, was seit dem letzten Lauf neu ist (`neu_ab`), und wartet, wenn der Dienst eine Pause verlangt. Anmeldung mit Nutzer und Passwort, Token, eigener Kopfzeile, Parameter oder OAuth (Client Credentials). Auch GraphQL.
- Views in SQL: `CREATE VIEW` speichert eine Abfrage unter einem Namen, der sich lesen lässt wie eine Tabelle. Auch Programme, die über PostgreSQL verbunden sind, sehen sie.
- Tabellen in SQL ändern: `ALTER TABLE` fügt Spalten hinzu, entfernt sie, benennt sie um oder gibt ihnen einen anderen Typ.
- Regeln für Tabellen in SQL: `PRIMARY KEY`, `UNIQUE`, `FOREIGN KEY`, `CHECK` und `DEFAULT`. `UPDATE ... SET spalte = DEFAULT` setzt wieder den Vorgabewert. Was gegen sie verstößt, wird nicht gespeichert, auch wenn mehrere gleichzeitig schreiben.
- Zeitzonen in SQL: Der Typ `TIMESTAMPTZ` hält einen Zeitpunkt fest, `AT TIME ZONE 'Europe/Berlin'` rechnet in Ortszeit um, auch über die Sommerzeit hinweg. Parquet-Dateien mit solchen Spalten lassen sich direkt laden.
- Dezimalzahlen mit bis zu 38 Stellen in SQL, zum Beispiel `DECIMAL(38, 2)`, auch aus CSV- und Parquet-Dateien. Solche Spalten in Parquet-Dateien wurden bisher abgelehnt. Modelle der Plattform bleiben bei 18 Stellen.
- SQL: `INTERSECT` und `EXCEPT`, auch mit `ALL`, zum Beispiel um zwei Tabellen zu vergleichen.
- SQL: `MODE(x)` gibt den häufigsten Wert, `ARG_MAX(x, y)` und `ARG_MIN(x, y)` den Wert zur größten oder kleinsten Angabe daneben. Dazu `MEDIAN`, Quantile, `FILTER (WHERE ...)`, `COUNT_IF`, `SUM(DISTINCT x)` und andere. Fehlt eine Funktion, sagt die Meldung, was stattdessen geht.
- SQL: `STDDEV` und `VARIANCE` geben Standardabweichung und Varianz, `SQRT(x)` die Wurzel. `STRING_AGG(x, ', ' ORDER BY y)` schreibt alle Werte einer Gruppe in einen Text.
- SQL: Fensterfunktionen mit Rahmen, etwa ein gleitender Durchschnitt über sieben Tage. Dazu `FIRST_VALUE`, `LAST_VALUE`, `NTH_VALUE`, `NTILE`, `PERCENT_RANK` und `CUME_DIST`, ein Ersatzwert bei `LAG` und `LEAD`, benannte Fenster mit `WINDOW` und `QUALIFY`, um danach zu filtern.
- SQL: `UPDATE ... FROM` und `DELETE ... USING` ändern und löschen Zeilen anhand anderer Tabellen, `MERGE` ändert, löscht und ergänzt in einem Schritt. Passen mehrere Zeilen mit verschiedenen Werten zu einer, bricht die Anweisung ab, statt eine davon zu nehmen.
- SQL: viele Funktionen für den Alltag. Für Zahlen unter anderem `ABS`, `MOD` oder `%`, `FLOOR`, `CEIL`, `GREATEST` und `LEAST`, für Texte `TRIM`, `REPLACE`, `LEFT`, `RIGHT`, `LENGTH`, `POSITION`, `SPLIT_PART` und `CONCAT_WS`, für Daten `CURRENT_DATE`, `NOW()`, `YEAR(d)`, Kalenderwoche, Quartal, `LAST_DAY` und `INTERVAL 1 MONTH` auch bei Spalten. `CURRENT_DATE` ist der Tag in UTC.
- SQL: `JOIN ... USING (spalte)`, `SELECT` ohne `FROM` und `DISTINCT ON (kunde)`, das zu jedem Kunden nur die erste Zeile nimmt, etwa den neuesten Auftrag.
- SQL: Zwischensummen und Gesamtsumme in einer Abfrage mit `GROUP BY ROLLUP (jahr, monat)`, `CUBE` und `GROUPING SETS`. `GROUPING(monat)` sagt, welche Zeile eine Zwischensumme ist.
- SQL: `PIVOT` macht aus Werten Spalten, etwa je Jahr eine, `UNPIVOT` macht aus Spalten wieder Zeilen.
- Filter „alle außer“: in Berichten mit `region: {ausser: [Nord]}`, im Browser mit „alle außer angekreuzten“. Neue Werte erscheinen damit von selbst.
- Fünf Farbvarianten für alle Seiten, hell und dunkel: `aussehen.yaml` mit `farben: gruen`, `violett`, `orange`, `kontrast` oder `blau` wie bisher.
- Planungen lassen sich mit `aktiv: nein` abschalten, ohne etwas zu löschen.
- `vorschlag` nimmt alle Blätter einer Arbeitsmappe mit denselben Spalten auf einmal auf, auch ein Blatt, das später dazukommt. Zeilen, die in zwei Blättern stehen, zählen nur einmal, und weitere Blätter werden genannt.
- `vorschau` und `ausfuehren` warnen, wenn zwei Blätter oder zwei Tabellen einer Sicht dieselben Zeilen enthalten, und nennen die Summen, die doppelt zählen.
- `vorschlag` fragt nach Nummern, die sich nur in Groß- und Kleinschreibung unterscheiden.
- InfluxDB als Quelle, Version 1, 2 und 3: `jssdb app quelle PROJEKT NAME influxdb:https://SERVER:8086/DATENBANK`. `vorschlag` macht aus einer Messung ein Modell, und jeder Lauf lädt nur neue Werte, auch verspätete. Was InfluxDB nach einer Frist löscht, bleibt in JSSDB erhalten.
- **Ladesteuerung**, ähnlich wie Prozessketten: Läufe beginnen nach der Uhr, auch nur an bestimmten Wochen- oder Monatstagen, sobald eine neue Datei da ist (`bei_datei`) oder wenn andere Bereiche fertig geladen sind (`nach`). Jeder Bereich hat dafür eigene Angaben, und Gemeinsames auch. Scheitert ein Lauf, versucht JSSDB ihn auf Wunsch noch einige Male (`wiederholen`). Die Seite Ladeläufe zeigt, was als Nächstes startet und worauf ein Bereich wartet, und lädt einen Bereich auf Knopfdruck.
- **Mehr Verwaltung im Browser** für die Rolle `alles`: Zugangsdaten der Quellen und Nachrichten bei Fehlern lassen sich einrichten, ausprobieren, ändern und löschen. Gespeicherte Passwörter zeigt die Seite nie. Jede Änderung verlangt das eigene Passwort.
- **Was darf dieser Nutzer und warum?** In der Verwaltung zeigt ein Klick auf einen Namen, welche Berichte, Planungen und Zeilen die Person sieht und ändert, welche Kennzahlen verborgen sind und durch welche Rolle. Auch was sie nicht sieht, steht dort mit dem Grund.
- **Updates im Browser** auf einem Server mit dem Linux-Paket, sobald `jssdb-server update-im-browser an` sie dort einmal erlaubt hat. Auf dem Server selbst holt und installiert `jssdb-server update` die neueste Version.
- Oracle und Db2 als Quellen, von Hand geprüft mit Oracle 23.26 und Db2 11.5.8 unter Linux. Zahlen, Umlaute und Ja/Nein-Werte kommen richtig an, auch wo der Treiber von Oracle sie verfälscht.
- MySQL als Quelle, geprüft mit den Versionen 8.0, 8.4 und 9.7 und den ODBC-Treibern von MySQL und MariaDB. Der Primärschlüssel wird jetzt auch mit dem MariaDB-Treiber erkannt, und `quelle` sagt, was für eine verschlüsselte Verbindung in die Adresse gehört.

**Besser**

- Mit dem Linux-Paket nennen die Seiten der Verwaltung die Befehle, die auf dem Server wirklich gehen, zum Beispiel `jssdb-server app nachricht verkauf` statt `jssdb app nachricht`.
- Die Seite eines Servers lässt sich über einen SSH-Tunnel auch mit einer anderen Portnummer auf dem eigenen PC öffnen, zum Beispiel wenn dort schon ein Projekt läuft. Bisher kam „diese Anfrage kommt nicht von der eigenen Seite“.
- Abfragen, die mehrere Tabellen verbinden, sind schneller, im Test mit TPC-H meist anderthalb- bis dreimal so schnell. Auch Durchschnitte und Filter mit mehreren Bedingungen brauchen weniger Zeit.
- `vorschlag` legt Planungen nur noch mit `--mit-planung` an, rechnet Menge mal Preis aus und gibt Berichten lesbare Titel.
- `CREATE TABLE ... AS SELECT` und `INSERT ... SELECT` mit vielen Zeilen sind in SQL fünf- bis zehnmal so schnell und brauchen viel weniger Speicher.
- Große CSV- und Parquet-Dateien laden schneller in eine leere oder kleine Tabelle, im Test mit 5 Millionen Zeilen um gut ein Drittel. Sie gehen gleich in die Tabellendatei und nicht erst ins Log.
- `UPDATE`, `DELETE` und `MERGE` in großen Tabellen sind drei- bis vierzehnmal so schnell. Die erste Abfrage danach dauert dafür einige Millisekunden länger.
- `MERGE` mit wenigen Zeilen in eine große Tabelle braucht nur noch ein Drittel dieser Zeit, `INSERT` und `MERGE` mit Texten, die oft wiederkommen, etwa die Hälfte.
- Bedingungen wie `WHERE z.id = t.id + 1` zwischen zwei Tabellen vergleichen nicht mehr jedes Paar von Zeilen, auch in `UPDATE ... FROM` und `DELETE ... USING`. Aus Sekunden werden Millisekunden.
- Übersichten nutzen die ganze Breite des Bildschirms, ohne Lücken neben langen Kacheln. Sehr lange Balkendiagramme lassen sich in ihrer Kachel rollen.
- Wochentage und Kalendermonate stehen mit Namen in Berichten, etwa „1 Montag“ statt „1“.
- Lange Filterlisten stehen gekürzt über Berichten und Kacheln, ganz im Hinweis darüber.
- Diagramme lassen die Zeile „Übrige“ weg, damit die anderen Balken lesbar bleiben. In der Tabelle steht sie weiter.
- Ein winziger Minuswert verschiebt die Achse eines Diagramms nicht mehr.
- Kacheln zeigen auch bei großen Zahlen Nachkommastellen, wenn das Modell `nachkommastellen` nennt.
- Gibt es Zeilen, aber nichts zu zählen, steht dort 0 statt einer leeren Zelle, auch bei Quoten daraus.
- Programme, die über PostgreSQL verbunden sind, können Dezimalzahlen auch als `6E-8` übergeben, wie es Python bei sehr kleinen tut. Bisher kam eine Fehlermeldung.
- **Falsche Daten behoben:** Aus Tabellen mit mehr als etwa 1.000 Zeilen kamen Ja/Nein-Spalten (`BIT(1)`) über den ODBC-Treiber von MariaDB teilweise leer an, ohne Meldung. Wer solche Spalten geladen hat, liest sie mit `jssdb app ausfuehren PROJEKT --neu` noch einmal.
- **Falsche Ergebnisse behoben:** Programme, die über das Protokoll von PostgreSQL verbunden sind, bekamen für eine Spalte namens `version` die Versionsnummer des Servers statt ihrer Werte, auch in Bedingungen. `DELETE ... WHERE version = ...` löschte deshalb nichts. Dasselbe galt für Spalten wie `current_database` oder `pg_backend_pid`. Die Plattform und `jssdb sql` waren nicht betroffen.
- Spalten mit Binärdaten aus Datenbanken kommen mit jedem ODBC-Treiber als Text wie `00FF10` an. Mit dem von MariaDB brach das Laden ab oder der Text war falsch.
- `STDDEV`, `VARIANCE`, `MEDIAN` und Quantile in SQL sind meist 10- bis 40-mal so schnell und brauchen weniger Speicher. `STDDEV` und `VARIANCE` rechnen jetzt genau und runden erst am Ende, die letzte Stelle kann deshalb von früheren Ergebnissen abweichen.
- Abfragen auf Tabellen, die nicht in den Speicher passen: Summen nach wenigen Merkmalen brauchen nur noch etwa die Hälfte der Zeit, die größten Zeilen ein Drittel. Gelesene Teile der Dateien bleiben dafür im Speicher, solange die Grenze aus `--cache` Platz lässt.
- Abfragen auf solche Tabellen werden mit vielen Prozessorkernen schneller: Die Kerne sammeln Summen nach vielen Merkmalen gemeinsam statt jeder für sich, und unter Windows warten sie beim Lesen derselben Datei nicht mehr aufeinander.
- Summen und Durchschnitte von Dezimalzahlen mit mehr als 18 Stellen sind in SQL 10- bis 30-mal so schnell, Rechnungen mit ihnen 3- bis 20-mal.
- Berichte, die Bewegungen je Kunde, Artikel oder Beleg summieren und dann Texte dazu nachschlagen, sind bis zu fünfmal so schnell. Ein einzelner Beleg wird ab der dritten Abfrage in etwa einer Millisekunde gefunden, wenn die Belegnummern mit den Zeilen steigen.
- `ARG_MAX` und `ARG_MIN` in SQL sind je nach Zahl der Gruppen 2- bis 60-mal so schnell.
- Gesamtsummen, kleinste und größte Werte über ganze Tabellen im Speicher brauchen in SQL weniger als die Hälfte der Zeit.
- Ist eine Tabelle in MySQL oder MariaDB gesperrt, endet ein Lauf nach einer Minute mit einer Meldung, statt zu warten.
- `Lizenzen-Dritter.txt` in beiden Paketen nennt jetzt auch die Lizenzen der Passwortliste und der Systemtabellen, die JSSDB mitbringt.

**Behoben**

- **Mit Komma als Dezimalzeichen wurde `0.750` als 750 gelesen**, in Dateien und im Planungsformular. Jetzt ist es ein falscher Wert und wird gemeldet. Ob das in euren Daten vorkam, zeigen zu große Werte in Spalten, deren Datei einen Punkt als Dezimalzeichen hat. Berichtigt werden sie mit einer richtigen Lieferung.
- `vorschlag` fragt bei jeder Spalte nach, deren Zahlen sich auf zwei Arten lesen lassen, und nennt Spalten mit dem anderen Dezimalzeichen.
- `vorschlag` bei Monaten nebeneinander: Eine Spalte mit deren Summe zählte in jedem Monat mit. Sie bleibt jetzt weg. Andere Zahlen daneben, etwa ein Budget, zählen über die Monate nur einmal. Bestehende Modelle ändern sich nicht: Seht nach, ob dort eine solche Spalte summiert wird.
- `vorschlag` und Lieferungen verstehen Beträge wie `100,00-` aus SAP, `+1,5`, `1 000,50` und `1'000.50` und Daten wie `01.02.26` und `01-02-2026`. Bisher wurden solche Spalten ohne Hinweis Text.
- `vorschlag` lässt eine letzte Zeile „Summe“ oder „Gesamt“ weg, die sonst alles doppelt zählte. Es fragt nach bei Spalten, die nur fast aus Zahlen oder Daten bestehen, bei Überschriften in mehreren Zeilen und bei verbundenen Zellen.
- Zeitangaben wie `20261231120000` aus OData, Kafka und MQTT wurden zum Jahr 2612.
- `--neu` wurde bei Tabellen mit `neu_ab` abgelehnt, wenn die Quelle alte Zeilen gelöscht hat. Dürfen sie auch hier weg, geht jetzt `--tabelle NAME --verwerfen`.
- Fehlt in der Datenbank, bis wohin ein Strom gelesen ist, bricht der Lauf ab, statt alles doppelt zu laden.
- Fehlt eine Tabelle mit Rohdaten, etwa nach einem Schaden, und die früheren Lieferungen sind nicht mehr da, bricht der Lauf ab. Vorher wurden die Berichte ohne Meldung kleiner.
- Kopien aus Datenbanken mit mehr als 4 Millionen Zeilen: Tauschten zwei Zeilen dort ihre Werte, konnte der Lauf „unverändert“ melden. Solche Kopien werden nach dem Update einmal neu geschrieben.
- Berichte sortieren nach berechneten Kennzahlen jetzt mit den genauen Werten. Bisher galten Werte als gleich, die gerundet gleich aussahen, und `hoechstens` konnte die falschen Zeilen zeigen.
- Planungsfunktionen und berechnete Kennzahlen runden genaue Hälften jetzt immer auf, etwa 33,33 % von 50. Bisher waren einzelne Werte um 0,01 zu klein.
- Prognosen aus höchstens etwa zwei Jahren sagen jetzt dazu, wenn ihr Test nur wenige Monate voraus reicht. Der angezeigte Fehler war für ein ganzes Jahr zu klein.
- Ist das Log der Datenbank in der Mitte beschädigt, weil Bytes eingefügt sind oder fehlen, meldet `check` das jetzt immer. Bisher konnten die Einträge dahinter ohne Meldung wegfallen.
- Meldungen einer OData-Quelle zeigen keine Zugangsdaten mehr, auch wenn der Dienst sie zurückschickt.
- SQL: `CAST(2.675 AS DOUBLE)` rechnet und rundet jetzt genauso wie eine Spalte vom Typ `DOUBLE`. Ohne `CAST` bleibt die Zahl genau.
- Zahlen mit mehr als 15 Ziffern aus OData, REST, Kafka und MQTT verloren die letzten Stellen. Schon geladene berichtigt `--tabelle NAME`, wo die Quelle alles noch einmal liefert.

## 0.2.0

Die erste Version mit eigener Nummer. Alles hier ist neu seit dem ersten Setup vom 31. Dezember 2026 (`0.1.0`, Stand 873244d9b1).

**Vor dem Update**

- Wer mit `--sicherungen` startet, braucht dort mehr Platz: einmal etwa so viel, wie das Projekt groß ist, dazu alles, was sich in zwei Wochen ändert.
- Die Datenbank wird beim ersten Speichern in ein neues, komprimiertes Format gebracht. Das erste Setup (Stand 873244d9b1) kann sie danach nicht mehr öffnen. Der alte Stand bleibt im Ordner `datenbank/format-1`, das Linux-Paket macht außerdem vorher eine Sicherung.
- Rufe danach in jedem Projekt, an dem mit AICA gebaut wird, einmal `jssdb app anleitung PROJEKT` auf.
- Nach dem Update müssen sich alle neu anmelden.
- In CSV-Dateien aus Berichten steht jetzt ein `'` vor Texten, die Excel als Formel rechnen würde, etwa `=A1`. Programme, die solche Dateien einlesen, müssen das wissen.

**Neu**

- Alle 10 Minuten wird gesichert, was sich geändert hat, mit `--zweite-sicherung` auch auf einen anderen Rechner. Geht der Server verloren, fehlen höchstens etwa 15 Minuten.
- Mit `jssdb app wiederherstellen ... --zeitpunkt` zurück zu einem gewählten Zeitpunkt. `jssdb app staende` zeigt, welche es gibt, und `jssdb app probe` probiert eine Sicherung aus, ohne etwas zu ändern.
- Nachricht per Mail oder Teams, wenn eine Sicherung scheitert, eine Tabelle beschädigt ist, die Platte fast voll ist oder das Zertifikat bald abläuft, und noch eine, wenn es vorbei ist.
- Überwachung von außen: `/health` sagt, ob alles in Ordnung ist, `/metrics` liefert Messwerte für Prometheus. Regeln dafür liegen im Linux-Paket.
- [Notfallhandbuch](docs/handbuch/notfall.md) für Ausfall, Schaden, Umzug und Update, und eine [Prüfliste für den ersten Piloten](docs/handbuch/pilot.md).
- Paket für Linux-Server: Installieren, Aktualisieren und Zurückgehen mit je einem Befehl.
- Neue Dateien im Browser oder mit `jssdb app hochladen` auf den Server bringen, mit Vorschau.
- **Verwaltung** im Browser für die Rolle `alles`: Nutzer anlegen, Rollen zuteilen, neue Passwörter vergeben, dazu Zustand des Servers, Sicherungen und ausgelieferte Stände. Vor jeder Änderung an Nutzern fragt sie noch einmal nach dem Passwort.
- Weg über einen Testserver (E-Q-P), je Server einstellbar: Der echte Server nimmt dann nur Stände an, die auf dem Testserver freigegeben wurden. Ohne Einstellung bleibt alles wie bisher.
- Verfälschte Testdaten vom Server auf den Entwicklungs-PC holen: `jssdb app testdaten`.
- Die `merkmale` einer Planung lassen sich ändern, auch wenn schon Werte eingetragen sind. Bis die Daten neu geladen sind, sagt die Seite, was zu tun ist.
- Vorschau, bevor eine Excel-Datei in eine Planung übernommen wird.
- `vorschlag` übersetzt Namen in einer Datei in die Schlüssel der Stammdaten und fragt bei ähnlichen Namen nach, auch bei Tippfehlern wie „Bäckerei Hansn“.
- Hinweis auf der Seite, wenn es eine neuere Version gibt, für die Rolle `alles`. Installiert wird nichts von selbst. `--ohne-versionshinweis` schaltet ihn ab.
- Alles über eine Person finden, als Excel-Datei herausgeben und löschen: `jssdb app person`. Auch aus Rohdaten, Planungen, Lieferdateien und dem Protokoll, aus laufenden Sicherungen nach 14 Tagen. Das Handbuch sagt, [was das nicht erreicht](docs/handbuch/betreiben.md#was-das-löschen-nicht-erreicht).
- Im Protokoll stehen jetzt auch Anmeldungen, falsche Passwörter, Exporte und was verweigert wurde, ein Jahr lang.
- Änderungen am Protokoll fallen auf (`jssdb app protokoll ... --pruefen`), und jede Zeile lässt sich an ein anderes System weitergeben (Syslog über TLS).
- `jssdb app einrichten` zeigt, was nach einem Wiederherstellen noch fehlt. Das Firmenkonto lässt sich mit Fragen einrichten.
- Warnung, wenn eine Lieferung frühere Zeilen wiederholt, und wenn ein Ausliefern die Änderung eines anderen rückgängig machen würde.
- [Sicherheit der Plattform](docs/security.md): was geprüft ist, bekannte Lücken, Unterlagen für externe Tester (Englisch).

**Besser**

- Datenbanken brauchen viel weniger Platz, im Test mit TPC-H rund ein Viertel.
- Tabellen und Lieferungen dürfen größer sein als der Arbeitsspeicher, und Berichte darauf sind schneller.
- Hunderte Nutzer gleichzeitig. Gemessen sind 200, auch wenn alle verschieden filtern.
- Alle Tabellen werden jeden Tag auf Schäden geprüft, nicht nur nach dem Start.
- Nach einer vollen Festplatte geht es ohne Neustart weiter, sobald wieder Platz ist.
- Hinter einer gemeinsamen Adresse, etwa einem Proxy, können sich mehr Leute im selben Moment anmelden. Im Test mit 400 gelangen alle, vorher scheiterten viele Anmeldungen.
- Das Laden bleibt schnell, wenn sich viele Lieferungen angesammelt haben, im Test mit 600 Dateien 0,4 statt 3,7 Sekunden.
- Alle können weiterarbeiten, während das Änderungsprotokoll der Datenbank in die Tabellen übernommen wird.
- Neue Passwörter, die sehr viele Menschen benutzen, werden abgelehnt. Bestehende gelten weiter.

**Behoben**

- Abfragen konnten Teile verwechseln, die sich nur in `0.0` und `-0.0` unterscheiden, und dann falsch rechnen.
- Eine Excel-Datei konnte verraten, ob ein geratener Planwert außerhalb der eigenen Rechte stimmt.
- SAP HR: Die Ausprägung an der Planstelle gilt jetzt vor der an der Stelle.
- Fremde konnten ein Konto mit falschen Passwörtern dauerhaft sperren und mit vielen offenen Verbindungen alle anderen warten lassen.
- Unklare Anfragen, die ein vorgeschalteter Server anders lesen könnte, werden abgelehnt.
- Unter Windows scheiterte eine Änderung an Nutzern oder eine Sicherung manchmal, wenn ein anderes Programm gerade dieselbe Datei las. Auch die eigene Sicherung stört dabei nicht mehr.
- Eine Sicherung scheiterte, wenn währenddessen eine Datei des Projekts verschwand oder umbenannt wurde, etwa beim Ändern von Nutzern. Unter Windows genügte schon, dass gerade jemand Nutzer änderte.

## 0.1.0

Alles, was vor den Versionsnummern weitergegeben wurde, zuerst am 31. Dezember 2026. Mehrere Stände tragen diese Nummer. Welcher es ist, sagt die Kennung in Klammern, die `jssdb version` zeigt.
