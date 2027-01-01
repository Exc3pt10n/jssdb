# JSSDB auf einem echten Server prüfen

Ein Programm, zwei Prüfungen. Alle Daten und Nutzer darin sind erfunden.

- **Dauerlauf:** 200 Nutzer lesen und planen 72 Stunden lang, alle 5 Minuten kommt eine Lieferung, und JSSDB sichert nebenher. Jede Zahl, die ein Bericht zeigt, wird nachgerechnet.
- **Stromausfall:** 20-mal verliert der Server mitten in der Arbeit den Strom. Danach darf keine bestätigte Eingabe und keine bestätigte Lieferung fehlen.

## Was du brauchst

- **Einen Linux-Server**, dessen Strom du trennen darfst, mit 4 Kernen, 16 GB Speicher und 50 GB freiem Platz. Nichts Wichtiges darf darauf laufen.
- **Das JSSDB-Paket**, darauf [installiert](../../../docs/handbuch/betreiben.md#als-dienst-auf-einem-linux-server).
- **Einen zweiten Rechner** für den Stromausfall, zum Beispiel deinen PC. Er braucht [Python](https://www.python.org/downloads/) ab 3.6 und einen SSH-Zugang zum Server mit Schlüssel, also ohne Passwort.

Auf dem Server ist Python meist da. Fehlt `python3` unter Red Hat oder AlmaLinux 8, nimm stattdessen `/usr/libexec/platform-python`.

## 1. Einrichten

Kopiere `jssdb_probe.py` auf den Server, und rufe dort als `root` auf:

```sh
mkdir -p /root/probe && cd /root/probe      # hierher gehört jssdb_probe.py
python3 jssdb_probe.py einrichten
```

Das legt ein Projekt `probe` mit 3 Millionen Zeilen und 200 Nutzern an und dauert unter einer Minute. Andere Projekte bleiben unberührt. Adresse und Passwort stehen danach in `jssdb-probe.json`.

## 2. Dauerlauf

```sh
python3 jssdb_probe.py dauerlauf --dienst --sicherung-minuten 15
python3 jssdb_probe.py stand
```

Mit `--dienst` läuft er weiter, wenn du dich abmeldest. `stand` zeigt jederzeit den Bericht, der alle 5 Minuten neu geschrieben wird. Nach 72 Stunden steht oben **BESTANDEN** oder **NICHT BESTANDEN** mit dem Grund.

`--sicherung-minuten` sagt, wie oft JSSDB von selbst sichert. Bis Version 0.1.0 ist das einmal am Tag, dann lass die Angabe weg. Kommt keine Sicherung, gilt das als Fehler.

Nicht bestanden ist der Lauf, wenn

- eine Zahl falsch ist oder eine bestätigte Eingabe fehlt,
- JSSDB neu startet oder eine Anfrage scheitert,
- der Speicher wächst: im letzten Drittel mehr als 10 % und 20 MB über dem mittleren,
- eine Sicherung ausbleibt. Alle 6 Stunden wird außerdem die neueste in einem eigenen Ordner wiederhergestellt und nachgerechnet.

Wie schnell die Antworten waren, steht nur im Bericht und entscheidet nicht. Starte den Server während des Laufs nicht neu, und spiele keine Updates ein.

Vorzeitig beenden: `systemctl stop jssdb-dauerlauf`. Der Bericht sagt dann, dass die Zeit nicht um war.

## 3. Stromausfall

Erst wenn der Dauerlauf fertig ist. Kopiere `jssdb_probe.py` und `jssdb-probe.json` auf den zweiten Rechner, in denselben Ordner. Das Passwort in der zweiten Datei gilt nur für die erfundenen Nutzer. Stell im BIOS des Servers ein, dass er von selbst startet, wenn der Strom wiederkommt.

```sh
python3 jssdb_probe.py stromausfall --tunnel root@SERVER
```

Unter Windows heißt `python3` meist `py`. Das Programm arbeitet, sagt **JETZT DEN STROM TRENNEN** und wartet. Zieh den Stecker, warte 10 Sekunden und steck ihn wieder ein. Alles andere macht es selbst, 20-mal. Rechne mit 5 Minuten je Ausfall, also etwa zwei Stunden.

Mit einer schaltbaren Steckdose oder der Verwaltung des Servers geht es ohne dich. `--aus` und `--an` nehmen beliebige Befehle:

```sh
python3 jssdb_probe.py stromausfall --tunnel root@SERVER --aus "BEFEHL ZUM AUSSCHALTEN" --an "BEFEHL ZUM EINSCHALTEN"
```

**Ohne Zugang zum Stecker** kommt dieser Befehl am nächsten. Der Server startet sofort neu, ohne etwas zu Ende zu schreiben:

```sh
python3 jssdb_probe.py stromausfall --tunnel root@SERVER --aus "ssh root@SERVER 'echo b > /proc/sysrq-trigger'"
```

Das ersetzt den echten Versuch nicht: Was die Festplatte in ihrem eigenen Zwischenspeicher hat, geht nur ohne Strom verloren. Herunterfahren oder `reboot` zählen gar nicht.

**Danach auf dem Server** noch die Tabellen und alle Sicherungen prüfen:

```sh
python3 jssdb_probe.py sicherungen
systemctl stop jssdb@probe
/usr/local/sbin/jssdb-server check --data probe/datenbank
systemctl start jssdb@probe
```

## 4. Ergebnisse

Sie liegen im Ordner `ergebnisse` neben dem Programm, je Lauf in einem eigenen. **Schick mir den ganzen Ordner**, auch wenn alles bestanden ist.

| Datei | Inhalt |
|---|---|
| `bericht.txt` | Ergebnis, Speicher je Stunde, Dauer der Antworten |
| `messwerte.csv` | jede Minute eine Zeile: Speicher, offene Dateien, Platz |
| `fehler.txt` | was schiefging. Fehlt sie, ging nichts schief |
| `meldungen.txt` | beim Stromausfall: Anfragen, die der Ausfall abgebrochen hat. Das ist erwartet |

Steht irgendwo **BESTÄTIGTE EINGABE FEHLT** oder kommt der Server nicht zurück, dann lass ihn, wie er ist. Starte und lösche nichts, damit sich die Ursache finden lässt.

## 5. Aufräumen

```sh
python3 jssdb_probe.py entfernen --ja
```

Das löscht das Projekt `probe` mit seinen Sicherungen. Die Ergebnisse bleiben.

## Was die Prüfungen nicht zeigen

- **Streng genommen prüfen sie nur diesen Server**, mit seiner Festplatte und seinem Dateisystem.
- **Die 200 Nutzer laufen beim Dauerlauf auf dem Server selbst** und nehmen ihm etwas Rechenzeit. Browser und Firmennetz fehlen.
- **Bedient werden** Berichte, Übersichten, Planung, Hochladen und Sichern. Freigaben, Kommentare, Datenbanken als Quellen, laufende Nachrichten und das Firmenkonto kommen nicht vor.
