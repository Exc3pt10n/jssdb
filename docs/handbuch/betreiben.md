# Betreiben

Für alle, die JSSDB für andere bereitstellen: Nutzer, Rechte, Ladeläufe, Sicherungen und neue Versionen. Die Schritte benutzen das [Beispiel](README.md#das-beispiel) in dem Stand, den [Bauen mit AICA](bauen-mit-aica.md) erreicht.

## Starten

`jssdb app starten JSSDB-Beispiel` stellt die Seite bereit, bis du Strg+C drückst. Ohne weitere Angaben erreicht sie nur dieser Rechner, unter `http://127.0.0.1:4080`. Läuft dort schon etwas anderes, wählt `--port 4081` einen anderen Anschluss.

Solange die Seite läuft, gehört ihr die Datenbank. Befehle wie `ausfuehren`, `bericht` und `sichern` melden dann, dass sie woanders geöffnet ist. Nutzer lassen sich trotzdem ändern.

## Nutzer und Rollen

Ohne Nutzer darf jeder, der die Seite erreicht, alles. Mit dem ersten Nutzer verlangt sie eine Anmeldung. Leg deshalb zuerst dich selbst an:

```console
$ jssdb app nutzer JSSDB-Beispiel chef --rollen alles
'chef' ist angelegt, Rollen: alles
Passwort: …
Es wird nur jetzt gezeigt und lässt sich auf der Seite ändern.
```

Die Rolle `alles` gibt es immer. Andere Rollen stehen im Modell. Diese sieht nur die Region Nord, und den Wareneinsatz gar nicht:

```yaml
# rollen/vertrieb_nord.yaml
rolle: vertrieb_nord
berichte: [umsatz_monat, umsatz_region, umsatz_warengruppe]
planungen: [umsatzplanung]
werte: {region: [Nord]}
verborgen: [einsatz]
```

```console
$ jssdb app ausfuehren JSSDB-Beispiel
Gespeichert.
$ jssdb app nutzer JSSDB-Beispiel anna --rollen vertrieb_nord
'anna' ist angelegt, Rollen: vertrieb_nord
$ jssdb app nutzer JSSDB-Beispiel
anna: vertrieb_nord
chef: alles
```

- **Was keine Rolle erlaubt, ist verboten.** Mehrere Rollen ergänzen sich.
- **`werte`** begrenzen die Zeilen, bevor summiert wird. Auch Summen verraten also nichts.
- **`verborgen`** entfernt eine Kennzahl überall, auch aus allem, was aus ihr berechnet wird. Anna sieht deshalb auch keine Marge.
- **Ansehen ohne Ändern:** `ansehen: [umsatzplanung]` statt `planungen`.
- **Weitere Rechte:** `laden: ja`, `sperren: ja` und `freigeben: ja`. Mit `hochladen: [auftraege_roh]` darf jemand [neue Dateien bringen](#neue-dateien-hochladen).
- **Eine geänderte Rolle gilt** nach dem nächsten Lauf oder Neustart. Willst du jemandem sofort etwas nehmen, ändere die Rollen der Person: `jssdb app nutzer JSSDB-Beispiel anna --rollen alles` oder eine andere.
- **Passwörter** brauchen 12 Zeichen. Sehr häufige lehnt JSSDB ab. Nach fünf falschen muss man kurz warten, aber nur dort, wo sie eingegeben wurden: Ein Fremder sperrt so nicht einfach jemanden aus. Beim Active Directory gilt das Warten überall, außer in Browsern, in denen die Person schon angemeldet war.
- **Passwort vergessen:** `--neues-passwort` vergibt ein neues. `--loeschen` entfernt die Person, ihre Planwerte bleiben.

### Nutzer im Browser verwalten

Wer mit der Rolle `alles` angemeldet ist, findet im Menü **Verwaltung**. Unter **Nutzer und Rollen** legst du Nutzer an, teilst Rollen zu, vergibst neue Passwörter und löschst Nutzer. Den ersten Nutzer legst du mit dem Befehl oben an, danach brauchst du ihn dafür nicht mehr.

- **Vor jeder Änderung fragt die Seite nach deinem eigenen Passwort.** So kann niemand an deinem offenen Browser Nutzer ändern. Jede Änderung und jedes falsche Passwort dabei steht im Protokoll.
- **Dich selbst änderst du dort nicht,** nur dein Passwort. So bleibt immer jemand mit der Rolle `alles` übrig.
- **Was darf diese Person, und warum?** Klick auf ihren Namen. Die Seite zeigt jeden Bericht und jede Planung: welche Zeilen die Person sieht und ändert, welche Kennzahlen verborgen sind und durch welche Rolle. Darunter steht, was sie nicht sieht und woran das liegt, zum Beispiel weil keine Rolle es erlaubt. So findest du auch heraus, warum jemand einen Bericht vermisst.
- **Was eine Rolle erlaubt, zeigt die Seite nur an.** Rollen gehören zum Modell: Ändere sie mit AICA und liefere sie aus.
- **Mit dem Firmenkonto** kommen die Rollen aus den Gruppen der Firma. Die Seite zeigt, welche Gruppe welche Rollen bekommt und wer sich schon angemeldet hat. Nutzer ändern kann nur, wer mit einem eigenen Passwort von JSSDB angemeldet ist.
- **Wer Stände freigeben darf** ([E-Q-P](pc-und-server.md)), ändert dort keine Nutzer, und niemand gibt dieser Person dort ein neues Passwort. Sonst könnte sich jemand ein zweites Konto verschaffen und die eigene Arbeit freigeben. Das geht nur mit `jssdb app nutzer` auf dem Server. Mit `--auch-eigene` gilt der erste Teil nicht.

Die anderen Seiten der Verwaltung zeigen:

- **Zustand:** was gerade nicht stimmt, alle Prüfungen, Platz auf den Platten, Version und Zertifikat.
- **Sicherungen:** wann zuletzt wohin gesichert wurde, welche Kopien es gibt und mit welchem Befehl du sie zurückholst.
- **Ausgelieferte Stände:** wer wann welches Modell gebracht hat, was hier freigegeben ist und wer freigeben darf.

Zwei weitere Seiten stellen etwas ein, auch sie nur mit deinem eigenen Passwort:

- **Quellen:** Adresse und Passwort einer Quelle einrichten, testen, ändern und löschen. Gespeichert wird erst, wenn die Quelle antwortet. Ein gespeichertes Passwort zeigt die Seite nie. Änderst du die Adresse, gib es noch einmal ein, damit es nie an einen fremden Rechner geht. Adressen mit `odbc:` richtest du nur auf dem Server ein, denn sie laden dort ein Programm. Ihr Passwort kannst du im Browser erneuern.
- **Nachrichten:** wer per Mail oder Teams erfährt, dass etwas nicht stimmt. Vor dem Speichern geht eine Probe hinaus. Wer bisher benachrichtigt wurde, erfährt von der Änderung.

Unter **Zustand** spielst du auch [eine neue Version](#eine-neue-version-einspielen) ein, wenn das auf dem Server erlaubt ist.

**Nur auf dem Server** gehen weiterhin: wer freigeben darf, Adressen mit `odbc:`, Firmenanmeldung, Zertifikat, Sicherungen zurückholen, das Geheimnis für `/metrics`, und ob Updates im Browser erlaubt sind. Wer nur an ein Passwort gelangt, kommt daran also nicht.

**Die Rollen schützen die Seite, nicht die Dateien.** Wer den Ordner des Projekts lesen kann, kann auch die Datenbank lesen. Gib den Ordner also nur denen frei, die alles sehen dürfen.

## Für andere Rechner

Andere Rechner erreichen die Seite nur verschlüsselt und nur, wenn es Nutzer gibt. Du brauchst ein Zertifikat mit Schlüssel als PEM-Dateien, zum Beispiel von eurer IT:

```sh
jssdb app starten verkauf --adresse 0.0.0.0 --port 443 --zertifikat kette.pem --schluessel schluessel.pem --sicherungen /var/backups/jssdb
```

Die Seite ist für ein Firmennetz oder VPN gemacht. Stell sie nicht offen ins Internet, sie wurde nicht von außen auf Sicherheit geprüft.

**Alle hinter einer Adresse:** Steht ein Proxy oder ein gemeinsamer Anschluss davor, sieht JSSDB alle Leute als einen Rechner. Das geht auch mit 200 Leuten, die im selben Moment ihre Seite öffnen, etwa nach einem Neustart. Ihre Verbindungen warten dann kurz. Lass die Browser trotzdem lieber direkt zu JSSDB, denn die Grenzen gegen falsche Passwörter gelten für jede Adresse, und hinter einem Proxy teilen sie sich alle, die sich an ihrem Browser zum ersten Mal anmelden.

### Ohne Zertifikat: über SSH

Zum Ausprobieren, oder wenn nur ein paar Leute mit Zugang zum Server die Seite brauchen, reicht ein Tunnel. Die Seite bleibt dann für alle anderen unerreichbar, und SSH verschlüsselt den Weg. Auf deinem PC, auch unter Windows, in einem Terminal, das offen bleibt:

```sh
ssh -N -L 4090:127.0.0.1:4080 DEIN-KONTO@server.firma.de
```

Danach öffnest du `http://localhost:4090` im Browser. Auch `ausliefern`, `hochladen` und `testdaten` nehmen diese Adresse. Die vordere Zahl darfst du wählen. So kann zugleich ein Projekt auf deinem PC laufen. Öffne das dann unter `http://127.0.0.1:4080` und den Server unter `localhost`, nicht beide unter demselben Namen: Sonst meldet dich die Anmeldung am einen beim anderen ab, und dein PC bekommt das Zeichen deiner Sitzung auf dem Server.

### Als Dienst auf einem Linux-Server

Für Linux-Server gibt es ein Paket, das JSSDB als Dienst einrichtet: mit eigenem Konto, laufender Sicherung und Start mit dem Rechner. Es ist ein einziges Archiv und noch nirgends veröffentlicht. So geht es, als `root`:

```sh
tar xzf jssdb-server-*-linux-x86_64.tar.gz
cd jssdb-server-*/
./jssdb-server installieren
/usr/local/sbin/jssdb-server projekt verkauf
```

Der letzte Befehl legt das Projekt an, nennt das Passwort des ersten Nutzers und startet die Seite. **Erreichbar ist sie zuerst nur auf dem Server selbst.** Für andere Rechner trägst du Zertifikat und Port in `/etc/jssdb/verkauf.conf` ein, das Beispiel steht schon darin. Das Konto `jssdb` muss beide Dateien [lesen dürfen](pc-und-server.md#einmal-den-server-vorbereiten). Dein Modell bringst du danach mit [`ausliefern`](#ein-modell-ausliefern) dorthin.

- **Befehle für ein Projekt auf dem Server** beginnen mit `jssdb-server app`, zum Beispiel `jssdb-server app nutzer verkauf anna --rollen vertrieb`. So laufen sie unter dem richtigen Konto.
- **Aktualisieren:** im Ordner der neuen Version wieder `./jssdb-server installieren`. Vorher wird jedes Projekt gesichert. Startet eines mit der neuen Version nicht, kommt die alte von selbst zurück.
- **Zurück:** `jssdb-server zurueck`. Kann die alte Version die Daten nicht mehr lesen, sagt der Befehl das und ändert nichts. `--mit-daten` holt dann auch die Daten von vor dem Update, ohne die Eingaben seitdem. Der Befehl sagt erst, was das heißt, und macht es mit `--ja`. Der neuere Stand bleibt in einem Ordner daneben.
- **Unterbrochen**, zum Beispiel durch einen Stromausfall: Rufe denselben Befehl noch einmal auf.
- **Entfernen:** `jssdb-server entfernen`. Projekte, Sicherungen und Einstellungen bleiben.

Was bei einem Ausfall hilft, steht im [Notfallhandbuch](notfall.md), was vor dem ersten Betrieb mit echten Daten zu tun ist, unter [Einen Piloten starten](pilot.md). Alles Weitere steht auf Englisch unter [Running on a server](../running-on-a-server.md). Windows als Server ist nicht erprobt.

## Anmelden mit dem Firmenkonto

Statt Nutzer einzeln anzulegen, kannst du Gruppen eurer Firma die Rollen geben: aus Active Directory, Microsoft Entra ID oder einem anderen Anbieter mit OpenID Connect, etwa Keycloak. Das braucht die Seite [für andere Rechner](#für-andere-rechner), also ein Zertifikat.

Leg zuerst einen lokalen Nutzer an, der auch dann hineinkommt, wenn der Anbieter nicht antwortet. Dann beantwortest du Fragen:

```sh
jssdb app nutzer verkauf notfall --rollen alles
jssdb app anmeldung verkauf --einrichten
```

JSSDB fragt nach dem Anbieter, der Adresse eurer Seite und danach, welche Gruppe welche Rollen bekommt. Zuletzt kommt das Geheimnis, das du beim Tippen nicht siehst. Erst wenn der Anbieter antwortet, wird gespeichert. Klappt es nicht, gehst du die Fragen noch einmal durch, und die Eingabetaste übernimmt jeweils die vorige Antwort. Die Angaben stehen danach lesbar in `zugang/anmeldung.yaml`, hier für Keycloak:

```sh
# zugang/anmeldung.yaml
art: oidc
aussteller: "https://sso.firma.de/realms/firma"
anwendung: "jssdb"
seite: "https://jssdb.firma.de"
gruppen_feld: "groups"
gruppen:
  "Vertrieb Nord": [vertrieb_nord]
  "Leitung": [alles]
```

Du darfst die Datei ändern, etwa für eine neue Gruppe. `jssdb app anmeldung verkauf` prüft sie und zeigt, wer sich bisher angemeldet hat. Beim Anbieter muss `https://jssdb.firma.de/anmeldung/zurueck` als erlaubte Rücksprungadresse stehen, und er muss Namen und Gruppen mitschicken.

**Keycloak** schickt die Gruppen erst, wenn du es einrichtest: Öffne dort den Client, unter *Client scopes* den Eintrag, der auf `-dedicated` endet, und lege mit *Configure a new mapper* eine *Group Membership* an. *Token Claim Name* ist `groups`, *Add to ID token* ist an, und *Full group path* ist aus. Sonst heißt die Gruppe `/Vertrieb Nord` statt `Vertrieb Nord`.

![Anmeldung mit dem Knopf für das Firmenkonto](bilder/anmelden.png)

- **Wer in keiner der Gruppen ist,** wird abgewiesen. Die Meldung nennt die Gruppen, die der Anbieter geschickt hat. So siehst du, ob eine anders heißt als in der Datei.
- **Verlässt jemand die Firma oder die Gruppe,** wirkt das nach höchstens 15 Minuten auch in offenen Sitzungen.
- **Läuft das Geheimnis ab,** trägst du das neue mit `jssdb app anmeldung verkauf --geheimnis` ein.
- **Meldet der Befehl eine abgebrochene Verbindung** und nennt einen Proxy, dann trage den Namen des Anbieters in die Umgebungsvariable `NO_PROXY` ein.

Für Entra ID gibt es eine [Anleitung mit allen Schritten](../anmeldung-entra.md), für Active Directory steht die Datei [in der Referenz](../platform.md#signing-in-with-the-account-of-the-company). Erprobt sind Keycloak 26 und Samba als Active Directory, mit erfundenen Personen. **Mit Entra ID und einem Active Directory von Microsoft wurde es noch nicht probiert.**

## Ein Modell ausliefern

Gebaut wird auf einem anderen Rechner als dem, auf dem alle arbeiten. Den ganzen Weg, auch zu mehreren, zeigt [Auf dem PC entwickeln, auf dem Server arbeiten](pc-und-server.md). Das Projekt liegt in Git, und ausgeliefert wird der letzte Commit:

```sh
jssdb app ausliefern verkauf https://server.firma.de --nutzer chef
```

Der Befehl fragt nach dem Passwort. Der Server prüft das Modell, rechnet es mit seinen eigenen Daten durch und zeigt, was sich ändern würde. Mit dem Code aus dieser Antwort lieferst du wirklich aus:

```sh
jssdb app ausliefern verkauf https://server.firma.de --nutzer chef --ja 19f229e479112b4f
```

Vorher macht der Server eine Sicherung. Dafür muss er mit `--sicherungen` laufen. Daten, Nutzer und Planwerte bleiben auf dem Server, übertragen wird nur das Modell. Die erste Datei einer neuen Tabelle schickst du mit `--lieferung daten/Kosten_2026.csv` mit. Scheitert der Lauf, bleibt das alte Modell in Kraft.

## Neue Dateien hochladen

Neue Dateien muss niemand von Hand auf den Server kopieren. Auf der Seite **Dateien hochladen** steht jede Tabelle, für die du das darfst, mit dem Dateinamen, den sie erwartet. Du wählst die Datei aus und siehst, was sie ändern würde, auch fehlende Spalten, falsche Werte und Zeilen, die schon einmal kamen. Erst wenn du zustimmst, wird sie geladen.

![Vorschau einer hochgeladenen Datei mit den Zeilen jeder Tabelle vorher und danach](bilder/hochladen.png)

Das Recht dazu steht in einer Rolle, zum Beispiel für den Vertrieb, der jeden Monat seine Aufträge bringt:

```yaml
# rollen/bringt_auftraege.yaml
rolle: bringt_auftraege
hochladen: [auftraege_roh]
```

Als Befehl geht es auch, ohne dass auf dem PC ein Projekt liegt. Mit `--ja` und dem Code aus der Vorschau wird die Datei übernommen:

```sh
jssdb app hochladen https://server.firma.de auftraege_roh Auftraege_2027.csv --nutzer dora
```

- **Nichts wird unbemerkt überschrieben.** Gibt es den Namen schon, nimm einen anderen. Kennt das Modell nur einen festen Namen, ersetzt die neue Datei die alte, und die Vorschau sagt es.
- **Scheitert das Laden,** verschwindet die Datei wieder, und alle Tabellen sind wie vorher.
- **Grenzen:** 2 GB je Datei, 50 MB bei Excel. Von dir können 10 Dateien zugleich warten. Sehr große Excel-Dateien lehnt der Server ab, damit ihm nicht der Speicher ausgeht. Speichere sie als CSV. Hat eine CSV-Datei zu viele Zeilen für den Speicher des Servers, sagt er, wie viele gehen. Verteile sie dann auf mehrere Dateien.
- **Arten:** CSV, `.xlsx` und `.xlsm`. Andere, zum Beispiel `.xls` und Parquet, muss weiterhin jemand auf den Server kopieren.
- **Wer was gebracht hat,** steht im Protokoll.

## Testdaten auf den PC holen

Damit du auf dem PC nicht mit erfundenen Zahlen entwickelst, schickt der Server einen Ausschnitt seiner Daten. Vertrauliches ersetzt er vorher. Auf dem PC brauchst du nur das Modell, keine Dateien und keinen Zugang zu euren Datenbanken:

```sh
jssdb app testdaten verkauf https://server.firma.de --nutzer chef
```

Das zeigt zuerst nur, welche Tabellen kämen und was mit jeder Spalte geschieht. Mit dem Code aus dieser Antwort holst du sie:

```sh
jssdb app testdaten verkauf https://server.firma.de --nutzer chef --ja 4fe5192e8ea8e872
```

Danach sind alle Tabellen und Berichte auf dem PC neu berechnet. **Was dort vorher in den Rohdaten stand, ist ersetzt.** `jssdb app testdaten verkauf` zeigt, welche Tabellen Testdaten sind, und mit `--loeschen` lädt das Projekt wieder aus seinen eigenen Quellen.

- **Namen, Texte und Nummern** werden durch erfundene ersetzt, überall durch dieselben, wo das Modell sie verbindet. Aufträge finden also weiter ihren Kunden.
- **Beträge und Mengen** werden verfälscht. Reihenfolge und Größe stimmen ungefähr, die Zahlen nicht.
- **Unverändert** bleiben Tage, an denen etwas gebucht wurde, und Werte, die im Modell selbst stehen, etwa die Region in einer Rolle. Von Tagen, die nur etwas beschreiben, wie ein Geburtsdatum, bleibt das Jahr.
- **Nicht dabei** sind Planwerte, Nutzer und das Protokoll.

Was für eure Daten anders sein soll, schreibst du in `testdaten.yaml`. Die Datei gehört zum Modell und gilt, sobald du sie ausgeliefert hast:

```sh
# testdaten.yaml
hoechstens: 50000            # Zeilen je Tabelle, sonst 100000
auswahl: {kunde: 10}         # von 10 % der Kunden alle Zeilen, in jeder Tabelle
felder: {warengruppe: offen} # ist nicht vertraulich
tabellen:
  kunden_roh: {bemerkung: leer}
```

Holen darf die Daten, wer die Rolle `alles` hat oder eine mit `testdaten: ja`. Diese Rolle darf keine Einschränkungen wie `werte` oder `verborgen` haben, denn Testdaten kommen aus allen Tabellen. Jede Abholung steht im Protokoll des Servers.

**Das ist kein vollständiger Schutz.** Wer eure Firma kennt, kann den größten Kunden vielleicht an der Zahl seiner Aufträge erkennen. Und wer einen Wert kennt, etwa das eigene Gehalt, kann die übrigen ungefähr ausrechnen. Solche Spalten setzt du besser auf `leer`. Kennzahlen, die eine Rolle mit `verborgen` verbirgt, kommen von sich aus leer mit. Behandle Testdaten deshalb weiter als vertraulich, und lies die Vorschau, bevor du sie zum ersten Mal holst.

## Ladeläufe überwachen

Die Seite **Ladeläufe** zeigt den aktuellen Lauf, wie frisch jede Tabelle ist und was die letzten Läufe getan haben. Von dort startest du einen Lauf oder lädst eine einzelne Tabelle neu. Sehen kann sie, wer `laden: ja` hat.

![Ladeläufe mit dem Stand jeder Tabelle und den letzten Läufen](bilder/laeufe.png)

Dasselbe gibt es als Befehl, solange die Seite nicht läuft:

```console
$ jssdb app laeufe JSSDB-Beispiel auftraege_roh
Läufe, der letzte zuerst:
    auftraege_roh aus daten/Auftraege_*.csv: 1 gelesen, 1 neu, …
Stand der Tabellen:
  auftraege_roh aus daten/Auftraege_*.csv: 1314 Zeilen, zuletzt geändert …
```

- **Falsche Zeilen** halten den Lauf an. Mit `falsche_zeilen: aussortieren` in der Tabelle läuft er weiter, und die Zeilen stehen mit ihrem Grund auf der Seite.
- **Der Zeitplan** in `zeitplan.yaml` wirkt nur, solange die Seite läuft. Ein verpasster Lauf wird nach dem Start einmal nachgeholt. Läufe können auch bei einer neuen Datei beginnen, für jeden Bereich zu eigenen Zeiten, nacheinander und nach einem Fehler noch einmal: [Wann Daten laden](#wann-daten-laden).

### Wann Daten laden

`zeitplan.yaml` sagt, was einen Lauf startet: Uhrzeiten, eine neue Datei oder beides.

```yaml
# zeitplan.yaml
taeglich: ["05:00", "13:00"]
wochentage: [mo, di, mi, do, fr]
bei_datei: ja
wiederholen: {hoechstens: 3, nach_minuten: 5}
```

```console
$ jssdb app laeufe JSSDB-Beispiel
Ladesteuerung, solange 'jssdb app starten' läuft:
  Ganzes Projekt: Mo, Di, Mi, Do, Fr um 05:00, 13:00 und bei neuer Datei; nach einem Fehler noch 3 Mal, jeweils nach 5 Minuten. Als Nächstes: …
```

- **Neue Dateien** lädt JSSDB, sobald sie sich eine halbe Minute lang nicht mehr ändern. Auch Läufe nach Uhrzeit und Wiederholungen warten auf eine Datei, die gerade geschrieben wird. Kommen mehrere zusammen, dann lass den Absender zum Schluss eine weitere schreiben und nenne sie: `bei_datei: daten/fertig.txt`.
- **Monatsweise:** `monatstage: [1, letzter]` statt `wochentage`.
- **Nach einem Fehler** kommt erst dann eine Nachricht, wenn auch die Wiederholungen scheitern, spätestens nach einer Stunde.

Hat ein Projekt mehrere Bereiche, dann stehen dieselben Angaben in `bereiche/NAME.yaml` und laden nur diesen. Dort lassen sich Läufe auch hintereinander hängen, wie in einer Prozesskette:

```yaml
nach: [vertrieb]                # erst wenn Vertrieb neu geladen ist
taeglich: ["05:00"]             # freiwillig: und nicht vor dieser Uhrzeit
```

Scheitert der Vertrieb, wartet dieser Bereich, bis es dort wieder geklappt hat. Was alle gemeinsam nutzen, bekommt eigene Zeiten in `zeitplan.yaml` unter `gemeinsam:`. Die Seite **Ladeläufe** zeigt unter **Ladesteuerung**, was als Nächstes startet und worauf ein Bereich wartet. Dort lädt ein Knopf jeden Bereich auch von Hand.

### Nachrichten bei Fehlern

JSSDB schreibt eine Mail oder in einen Kanal von Teams, wenn etwas nicht stimmt. Das richtest du im Browser unter **Verwaltung**, **Nachrichten** ein oder mit einem Befehl:

```sh
jssdb app nachricht verkauf it smtp://lader@mail.firma.de:587 --an it@firma.de --von jssdb@firma.de
jssdb app nachricht verkauf it --testen
```

Wann Daten zu alt sind, sagst du in der Tabelle mit den Rohdaten, zum Beispiel `hoechstens_alt: 26 Stunden`. Außer über Läufe, die scheitern oder ausfallen, und über zu alte Daten schreibt JSSDB, wenn

- **eine Sicherung scheitert** oder keine neue kommt: nach einer halben Stunde bei den laufenden, auch auf dem zweiten Ziel, nach 27 Stunden bei der täglichen. Dafür muss die Seite mit `--sicherungen` laufen.
- **eine Tabelle beschädigt ist.** JSSDB liest alle Tabellen nach dem Start und dann jeden Tag einmal ganz. Startet die Seite deshalb gar nicht, kommt auch dann eine Nachricht.
- **die Platte fast voll ist:** wenn weniger als 10 % frei sind, auf großen Platten weniger als 20 GB. Mit `--frei-mindestens 50GB` bestimmst du die Grenze für Projekt und Sicherungen selbst.
- **das Zertifikat bald abläuft:** 30 Tage vorher, bei kurzlebigen, wenn noch ein Viertel der Zeit bleibt, und noch einmal in den letzten drei Tagen.
- **das Löschen einer Person nicht zu Ende geht,** etwa weil eine Datei gesperrt ist. Bis dahin lädt JSSDB keine Dateien.

Jedes Problem meldet JSSDB einmal. Ist es vorbei, kommt noch eine Nachricht.

Die Nachricht nennt Projekt, Rechner und Tabelle, aber keine Werte aus den Daten. Ohne Angaben zeigt der Befehl, wer benachrichtigt wird:

```console
$ jssdb app nachricht JSSDB-Beispiel
Niemand erfährt auf diesem Rechner von selbst, wenn Daten nicht wie geplant laden oder etwas ausfällt
```

Erprobt ist der Versand mit nachgebauten Gegenstellen, noch nicht mit Teams oder Exchange.

### Von außen überwachen

Steht der Server still, kann JSSDB das niemandem melden. Das muss ein Programm auf einem **anderen** Rechner bemerken, am besten die Überwachung, die eure IT schon hat. Sie fragt diese Adresse ab, ohne Anmeldung:

```sh
curl https://jssdb.firma.de/health
```

| Antwort | Bedeutung |
|---|---|
| 200, `{"status":"ok"}` | Alles in Ordnung |
| 200, `{"status":"warnung"}` | JSSDB arbeitet, aber jemand sollte nachsehen, etwa weil eine Sicherung gescheitert ist |
| 503, `{"status":"fehler"}` | Eine Tabelle ist beschädigt, oder die Seite hängt seit zwei Minuten |
| keine Antwort | JSSDB oder der Server steht |

Wer angemeldet ist und Daten laden darf, sieht dort auch, was nicht stimmt. Startet ein Programm JSSDB von selbst neu, soll es `/health/live` abfragen. Das meldet nur, ob die Seite hängt. Bei einer beschädigten Tabelle würde ein Neustart alles schlimmer machen. Speichert ein Lauf gerade sehr große Tabellen, gilt die Seite erst nach zwei Stunden als hängend, damit niemand ihn abbricht.

**Messwerte für Prometheus** stehen unter `/metrics`: freier Platz, Alter der Sicherungen, Ende des Zertifikats, letzter Lauf, Zeilen und Alter jeder Tabelle, Dauer der Anfragen. Die Überwachung braucht dafür ein eigenes Geheimnis, auch während die Seite läuft:

```console
$ jssdb app ueberwachung JSSDB-Beispiel --neu
Geheimnis: …
Es wird nur jetzt gezeigt und gilt sofort, …
```

Im Ordner [`packaging/linux/ueberwachung`](../../packaging/linux/ueberwachung) und im Paket für Linux liegen fertige Einstellungen und Regeln. Damit meldet Prometheus nach weniger als einer Minute, dass JSSDB nicht mehr antwortet. Wen es benachrichtigt, stellst du im Alertmanager ein.

## Viele Daten

Tabellen dürfen größer sein als der Arbeitsspeicher. JSSDB liest CSV- und Parquet-Dateien und Datenbanken stückweise und legt beim Rechnen Zwischenstände auf die Platte. Gemessen am 31. Dezember 2026 unter Linux mit 4 Kernen, mit einer einzigen Datei aus 12 Millionen erfundenen Messwerten (424 MB, fünf Spalten) und höchstens 1 GB Speicher für JSSDB:

| Was | Speicher | Dauer |
|---|---|---|
| `vorschlag` für die Datei | 115 MB | 2 Sekunden |
| erster Lauf | 597 MB | 39 Sekunden |
| alles neu berechnen mit `--neu` | 727 MB | 51 Sekunden |
| Lauf ohne neue Daten | 189 MB | 1 Sekunde |
| Bericht über alle Zeilen nach Monaten | 287 MB | 0,5 Sekunden |

Ist mehr Speicher da, nimmt JSSDB ihn auch: `--neu` brauchte ohne Grenze 4,3 GB und 46 Sekunden.

Darauf kommt es an:

- **Prüfe bei großen Dateien den Vorschlag genauer.** Ab 32 MB sieht sich `vorschlag` nur Stellen aus der ganzen Datei an und sagt das. Was nicht passt, meldet der erste Lauf.
- **In den Speicher passen muss weiterhin,** was ein Lauf aus Excel-Dateien oder laufenden Nachrichten liest, was er aussortiert, gespeicherte Zeilen, die mit `ueberlappung` noch einmal kommen, und die Zeilen eines Berichts. Teile sehr große Excel-Dateien auf oder speichere sie als CSV. Bei Berichten hilft ein Filter.
- **Reicht der Speicher für eine Abfrage nicht,** bricht sie mit einer Meldung ab, und nichts ist verändert.
- **Geht dem Rechner der Speicher aus,** beendet das Betriebssystem JSSDB mitten im Lauf. Die Tabellen bleiben dabei, wie sie vorher waren.

## Sichern und wiederherstellen

```console
$ jssdb app sichern JSSDB-Beispiel Sicherungen
Gesichert und geprüft: Sicherungen/JSSDB-Beispiel-…
```

Während die Seite läuft, sichert sie selbst, wenn du sie so startest:

```sh
jssdb app starten verkauf --sicherungen /var/backups/jssdb --zweite-sicherung /mnt/anderer-rechner
```

- **Alle 10 Minuten kommt das Geänderte** in den Ordner `verkauf-laufend`. Geht der Server kaputt, fehlen deshalb höchstens etwa 15 Minuten. Alle Stände der letzten 48 Stunden bleiben, danach einer je Tag für 14 Tage.
- **Jeden Tag kommt eine volle Kopie** in `--sicherungen` dazu. Die letzten 14 bleiben.
- **`--zweite-sicherung` bekommt dieselben Stände noch einmal.** Nimm dafür einen eingehängten Ordner auf einem anderen Rechner, denn mit dem Server ist auch seine Platte weg. Ist der Ordner gerade nicht eingehängt, sichert JSSDB dort nichts, statt die eigene Platte zu füllen, und [meldet es](#nachrichten-bei-fehlern). Jeder Server braucht darin einen eigenen Ordner.

### Zurück zu einem Zeitpunkt

Welche Stände es gibt, zeigt `staende`. Mit `--zeitpunkt` holst du den letzten bis zu dieser Minute, ohne die Angabe den neuesten:

```sh
jssdb app staende /mnt/anderer-rechner/verkauf-laufend
jssdb app wiederherstellen /mnt/anderer-rechner/verkauf-laufend verkauf-neu --zeitpunkt "2027-01-31 10:15"
```

Zurück geht es immer in einen neuen Ordner, das alte Projekt bleibt also unberührt. Eine tägliche Kopie holst du genauso zurück, nur ohne `--zeitpunkt`.

### Ausprobieren, bevor du es brauchst

`probe` holt eine Sicherung in einen Ordner zurück, prüft jede Datei, rechnet alle Berichte und löscht alles wieder. Das geht auch, während die Seite läuft:

```sh
jssdb app probe /mnt/anderer-rechner/verkauf-laufend /var/tmp
```

Mach das etwa jeden Monat, am besten auf einem anderen Rechner. Dort muss so viel Platz frei sein, wie das Projekt groß ist.

### Was in einer Sicherung steht

- **Eine Sicherung enthält alles:** Modell, Lieferungen, Tabellen, Planwerte, Nutzer. Für [gelöschte Personen](#daten-einer-person) gilt eine Frist von 14 Tagen. Sie ist nicht verschlüsselt, also schütze den Ordner.
- **Nicht enthalten** sind das Zertifikat, die Adressen und Passwörter von Datenbanken und Datenströmen, die Adressen für Nachrichten, die Weitergabe des Protokolls und das Geheimnis für das Firmenkonto. Was davon einzurichten ist, zeigt `wiederherstellen` gleich an, mit dem passenden Befehl. Ohne die Quellen scheitert der nächste Lauf.

Dieselbe Liste bekommst du jederzeit, auch für ein Projekt, das aus Git kommt:

```console
$ jssdb app einrichten JSSDB-Beispiel
Es fehlt nichts: …
```

## Eine neue Version einspielen

Was neu ist und was du vorher tun musst, steht in der [Liste der Änderungen](../../CHANGELOG.md), und worauf du dich verlassen kannst, unter [Versionen und Updates](versionen.md).

**Dass es eine neue Version gibt,** zeigt die Seite allen mit der Rolle `alles`. Dafür fragt JSSDB einmal am Tag bei GitHub nach. Installiert wird dabei nichts. GitHub erfährt nur, von welcher Internetadresse gefragt wurde, nichts über euer Projekt oder eure Version. Ohne Internet geschieht nichts. Mit `--ohne-versionshinweis` beim Starten schaltest du die Nachfrage ab, auf einem Linux-Server in der Zeile `OPTIONEN` von `/etc/jssdb/verkauf.conf`.

Auf einem Linux-Server mit dem [Paket](#als-dienst-auf-einem-linux-server) macht das ein einziger Befehl, `jssdb-server update`. Er holt die neueste Version, sichert alle Projekte und tauscht das Programm. Startet ein Projekt damit nicht, kommt die alte Version zurück.

**Im Browser** geht es dort auch, wenn du es einmal auf dem Server erlaubst:

```sh
jssdb-server update-im-browser an
```

Danach steht unter **Verwaltung**, **Zustand** neben einer neuen Version der Knopf **Update einspielen**. Er betrifft alle Projekte auf dem Server, und alle müssen sich danach neu anmelden. Die Seite gibt nur den Anstoß: Was installiert wird, bestimmt der Server, und das ist immer die neueste veröffentlichte Version. Ob sie unverändert ist, prüft er an einer Prüfsumme, die ebenfalls bei GitHub liegt. Eine eigene Signatur gibt es noch nicht.

Ohne das Paket:

1. Beende die Seite und mach eine Sicherung.
2. Ersetze das Programm. Unter Windows installierst du das neue Setup einfach darüber. Behalte das alte.
3. Starte die Seite wieder. Alle müssen sich neu anmelden, gespeicherte Eingaben bleiben.
4. Erneuere in jedem Projekt, an dem mit AICA gebaut wird, die Anleitung:

```console
$ jssdb app anleitung JSSDB-Beispiel
Geschrieben: …
AICA fragt einmal je Anleitung, ob sie gelten soll.
```

Gibt es Probleme, geh zum alten Programm zurück. Meldet es `unsupported storage format version`, hat die neue Version die Datenbank schon in einem neueren Format gespeichert. Dann nimm die Sicherung von vorher.

## Wer hat was geändert

**Protokoll** auf der Seite, für die Rolle `alles`, und dieser Befehl zeigen Änderungen an Rechten, Modell, Daten und Planungen:

```console
$ jssdb app protokoll JSSDB-Beispiel
Nutzer 'chef' angelegt, Rollen: alles
Nutzer 'anna' angelegt, Rollen: vertrieb_nord
```

Auf der Seite kann niemand das Protokoll ändern. Es ist aber eine Datei im Projekt: Wer dort schreiben darf, kann sie bearbeiten. Jede Zeile hängt deshalb an der vorigen, und dieser Befehl findet Zeilen, die geändert wurden oder in der Mitte fehlen:

```console
$ jssdb app protokoll JSSDB-Beispiel --pruefen
…In sich passt alles zusammen…
```

**Wer sich angemeldet hat und Daten mitgenommen hat,** steht unter **Zugriffe**: Anmeldungen, falsche Passwörter bei bekannten Namen, Exporte, geladene Excel-Vorlagen und was JSSDB verweigert hat. `jssdb app protokoll PROJEKT --zugriffe` zeigt dasselbe. Nach einem Jahr werden diese Zeilen gelöscht, mit `--behalten 90` früher. Wer nur einen Bericht ansieht, steht dort nicht, ebenso wenig Befehle direkt auf dem Server.

### An ein anderes System weitergeben

Wer die Datei ganz neu schreibt, kann auch die Verkettung neu rechnen. Dagegen hilft nur eine Kopie, an die derselbe Mensch nicht herankommt. Viele Firmen sammeln dafür die Protokolle aller Server an einer Stelle (Syslog, SIEM). JSSDB schickt jede neue Zeile dorthin, solange die Seite läuft:

```sh
jssdb app protokoll JSSDB-Beispiel --weitergeben syslog+tls://protokolle.firma.de:6514
jssdb app protokoll JSSDB-Beispiel --testen
```

- **Ist das andere System weg,** schickt JSSDB die Zeilen später nach. Nach einer Viertelstunde meldet es das [als Problem](#nachrichten-bei-fehlern).
- **Vergleichen:** Speichere dort die empfangenen Zeilen in eine Datei. `jssdb app protokoll JSSDB-Beispiel --pruefen empfangen.log` zeigt, was hier anders ist oder fehlt.
- **Abschalten** mit `--loeschen`. Das steht dann nur noch hier im Protokoll. Dem anderen System fällt auf, dass nichts mehr kommt, wenn jemand dort darauf achtet.

## Daten einer Person

JSSDB kann alles zeigen, herausgeben und löschen, was im Projekt über eine Person steht: eine Kundin, einen Mitarbeiter, jemanden mit Zugang. Ob und wann ihr das müsst, klärt ihr mit eurem Datenschutz. Hier steht nur, was das Programm tut.

### Finden und herausgeben

Gib an, woran die Person zu erkennen ist: ein Merkmal mit seinem Wert, dazu in Anführungszeichen Name, Mail-Adresse oder Telefonnummer, die in Texten und Kommentaren stehen können. `nutzer=anna` findet, was jemand mit Zugang getan hat.

```console
$ jssdb app person JSSDB-Beispiel kunde=K03
  auftraege_roh: … (Rohdaten)
  kunden: 1 Zeile (berechnet)
  Datei daten/Kunden.csv: Lieferung, wird ohne die Person neu geschrieben
```

Mit `--datei auskunft.xlsx` kommt alles davon in eine Excel-Datei, mit einem Blatt je Tabelle. Sieh sie durch, bevor du sie weitergibst: In denselben Zeilen können auch andere Personen stehen.

Läuft die Seite, dann nenne ihre Adresse und jemanden mit der Rolle `alles`: `jssdb app person JSSDB-Beispiel https://jssdb.firma.de --nutzer chef kunde=K03`. Löschen geht so nur mit einem eigenen Passwort von JSSDB, nicht mit dem Firmenkonto.

### Löschen

```sh
jssdb app person JSSDB-Beispiel kunde=K03 "Hotel Jäger" --loeschen
```

Das ändert noch nichts. Es zeigt, was wegfiele, und den Befehl mit `--ja`, der es tut. **Danach gibt es kein Zurück.**

- **Ohne weitere Angaben** verschwinden die Zeilen der Person aus Rohdaten, Planungen, Kommentaren und allem, was daraus berechnet ist. In Zeilen von anderen steht statt des Namens `gelöscht 1`. Summen werden um den Anteil der Person kleiner, alle übrigen bleiben gleich.
- **Mit `--summen-behalten`** bleiben die Zeilen, aber ohne die Person: Der Schlüssel wird ersetzt, und Spalten, die nur sie beschreiben, werden geleert. Die Vorschau nennt, was stehen bleibt. Lässt davon etwas die Person erkennen, leere es mit `--leeren tabelle.spalte`.
- **Kommt später eine Datei,** in der die Person wieder steht, lässt JSSDB ihre Zeilen beim Laden weg. Dafür merkt es sich eine Prüfsumme, nicht den Namen. Eine Person, die wieder Kunde wird, braucht deshalb eine neue Nummer.
- **Dateien:** CSV-Lieferungen im Projektordner werden ohne die Person neu geschrieben. Excel- und Parquet-Dateien werden gelöscht, wenn ihre Zeilen schon in der Datenbank sind. Was du selbst ändern musst, steht in der Ausgabe.
- **Geht etwas schief,** etwa weil eine Datei gerade offen ist, sagt JSSDB, welche. Bis das behoben ist, lädt es keine Dateien, Berichte und Planungen gehen weiter. Danach macht es beim nächsten Laden von selbst weiter.
- **Sicherungen,** die die Seite mit `--sicherungen` macht, enthalten die Person noch 14 Tage, auch die auf dem zweiten Ziel. Holst du in dieser Zeit eine zurück, löscht JSSDB die Person daraus gleich wieder. Die neueste vollständige Sicherung bleibt immer: Scheitern seitdem alle Sicherungen, enthält sie die Person auch länger.

`jssdb app person JSSDB-Beispiel` ohne weitere Angaben zeigt, wie viele gelöscht sind und bis wann sie noch in Sicherungen stehen.

### Was das Löschen nicht erreicht

- Sicherungen und Kopien, die jemand von Hand gemacht hat, auf einem Linux-Server auch die in `vor-update`, die Ordner `neuer-stand` und was im [Notfall](notfall.md) als `verkauf-vorher` oder `verkauf-beschaedigt` beiseitegelegt wurde. Arbeitest du mit so einem Stand weiter, lösche die Person dort noch einmal.
- Dateien, die jemand exportiert, per Mail verschickt oder auf den Entwicklungs-PC geholt hat.
- Git: Was einmal in einem Commit stand, bleibt in dessen Geschichte.
- Die Systeme, aus denen die Daten kommen, und das System, an das das Protokoll geht.
- Andere Schreibweisen, die du nicht angibst, etwa einen Spitznamen oder einen Tippfehler in einer Notiz, und Merkmale, die zusammen doch auf jemanden schließen lassen.
- Reste auf der Festplatte, bis sie überschrieben sind. Dagegen hilft eine verschlüsselte Platte.

## Wenn etwas nicht geht

Fällt der Server aus oder gilt ein falscher Stand, hilft das [Notfallhandbuch](notfall.md) Schritt für Schritt. Für kleinere Fragen:

| Meldung oder Problem | Ursache und Lösung |
|---|---|
| `the database is open elsewhere` | Die Seite oder ein anderer Befehl benutzt die Datenbank. Lade auf der Seite oder beende sie |
| `für andere Rechner braucht es ein Zertifikat …` | `--adresse` verlangt Zertifikat, Schlüssel und mindestens einen Nutzer |
| `dafür reicht der Speicher nicht …` | Ein Lauf liest zu viel auf einmal oder ein Bericht hat zu viele Zeilen, siehe [Viele Daten](#viele-daten) |
| `Die Festplatte ist voll …` | Nichts Gespeichertes geht verloren, und Berichte gehen weiter. Schaffe Platz außerhalb des Projekts, dann geht es ohne Neustart weiter. Im Ordner `datenbank` darfst du nichts löschen |
| Ein Lauf scheitert | Nichts ist gespeichert. Die Seite **Ladeläufe** nennt Tabelle, Datei und Zeile. Behebe die Ursache und wiederhole den Lauf |
| Berichte zeigen keine Namen | Der Lauf warnt mit „stehen nicht in den Stammdaten“. Meist schreiben zwei Systeme Nummern verschieden, etwa mit und ohne führende Nullen |
| Jemand hat sein Passwort vergessen | **Verwaltung**, **Nutzer und Rollen**, **Neues Passwort** |
| Alle mit der Rolle `alles` haben ihr Passwort verloren | `jssdb app nutzer PROJEKT NAME --neues-passwort` auf dem Rechner, auf dem JSSDB läuft |
| Eine Tabelle ist beschädigt | JSSDB zeigt einen Fehler statt falscher Zahlen. [So gehst du vor](notfall.md#eine-tabelle-ist-beschädigt) |
