# JSSDB auf einem gemieteten Server prüfen

Ein Programm, zwei Prüfungen. Alle Daten und Nutzer darin sind erfunden.

- **Dauerlauf:** 200 Nutzer lesen und planen 72 Stunden lang, alle 5 Minuten kommt eine Lieferung, und JSSDB sichert nebenher. Jede Zahl, die ein Bericht zeigt, wird nachgerechnet.
- **Harte Ausfälle:** 20-mal bricht der Server mitten in der Arbeit ab. Danach darf keine bestätigte Eingabe und keine bestätigte Lieferung fehlen.

Von dir braucht das etwa eine Stunde, verteilt auf vier Tage.

## Was du brauchst

- **Einen gemieteten Server** mit Ubuntu 24.04, 8 Kernen und 16 GB Speicher, auf dem sonst nichts läuft. Bei Hetzner passt der CX43. Hinterlege beim Anlegen deinen SSH-Schlüssel.
- **Das JSSDB-Paket**, eine Datei `jssdb-server-…-linux-x86_64.tar.gz`.
- **Deinen PC** mit [Python](https://www.python.org/downloads/) ab 3.6, für die harten Ausfälle.

Hast du noch keinen SSH-Schlüssel, erzeugt ihn `ssh-keygen -t ed25519` in der PowerShell. Lass das Passwort leer. Den Inhalt von `.ssh\id_ed25519.pub` trägst du beim Anbieter ein.

Alle Befehle für den PC gehören in die PowerShell, in dem Ordner mit dem Paket und `jssdb_probe.py`. Ersetze `SERVER` durch die Adresse des Servers.

## 1. Einrichten

Auf dem PC, und die Frage nach dem unbekannten Server mit `yes` beantworten:

```sh
ssh root@SERVER mkdir -p /root/probe
scp jssdb-server-DATEI.tar.gz jssdb_probe.py root@SERVER:/root/probe/
ssh root@SERVER
```

Jetzt bist du auf dem Server:

```sh
cd /root/probe
systemctl disable --now apt-daily.timer apt-daily-upgrade.timer
tar xzf jssdb-server-*.tar.gz
./jssdb-server-*/jssdb-server installieren
python3 jssdb_probe.py einrichten
```

Die zweite Zeile schaltet automatische Updates ab, weil Ubuntu dabei Dienste neu startet und der Dauerlauf das als Absturz zählt. Die letzte legt ein Projekt `probe` mit 3 Millionen Zeilen und 200 Nutzern an und dauert etwa eine Minute. JSSDB ist danach nur auf dem Server selbst erreichbar, nicht im Internet.

## 2. Dauerlauf, 72 Stunden

Auf dem Server:

```sh
python3 jssdb_probe.py dauerlauf --dienst
```

Du kannst dich danach mit `exit` abmelden und den PC ausschalten. Den Stand zeigt jederzeit dieser Befehl auf dem PC:

```sh
ssh root@SERVER python3 /root/probe/jssdb_probe.py stand
```

Nach 72 Stunden steht oben **BESTANDEN** oder **NICHT BESTANDEN** mit dem Grund. Nicht bestanden ist der Lauf, wenn

- eine Zahl falsch ist oder eine bestätigte Eingabe fehlt,
- JSSDB neu startet oder eine Anfrage scheitert,
- der Speicher wächst: im letzten Drittel mehr als 10 % und 20 MB über dem mittleren,
- die tägliche Sicherung ausbleibt oder der letzte laufende Stand älter als 15 Minuten ist,
- eine Sicherung falsch ist. Alle 6 Stunden werden dafür der neueste Stand und die neueste tägliche Sicherung in einem eigenen Ordner wiederhergestellt und nachgerechnet.

Wie schnell die Antworten waren, steht nur im Bericht und entscheidet nicht. Starte den Server währenddessen nicht neu. Vorzeitig beendet den Lauf `systemctl stop jssdb-dauerlauf`, und der Bericht sagt dann, dass die Zeit nicht um war.

## 3. Harte Ausfälle, etwa eine Stunde

Erst wenn der Dauerlauf fertig ist. Auf dem PC, der dabei eingeschaltet bleiben muss:

```sh
scp root@SERVER:/root/probe/jssdb-probe.json .
py jssdb_probe.py stromausfall --tunnel root@SERVER --neustart
```

Mehr ist nicht zu tun. Das Programm gibt Werte ein, startet den Server über SSH schlagartig neu und prüft nach jedem Mal alles. Der Server schreibt dabei nichts zu Ende, das ist also kein gewöhnlicher Neustart.

**Danach drei Ausfälle von Hand**, bei denen der Anbieter die Maschine anhält:

```sh
py jssdb_probe.py stromausfall --tunnel root@SERVER --anzahl 3
```

Sagt das Programm **JETZT DEN STROM TRENNEN**, schaltest du den Server in der Oberfläche des Anbieters hart aus, bei Hetzner mit *Power off*, und nach 10 Sekunden wieder ein. *Shutdown* ist das falsche, denn damit fährt er ordentlich herunter.

**Zum Schluss auf dem Server** die Tabellen und alle Sicherungen prüfen:

```sh
cd /root/probe
python3 jssdb_probe.py sicherungen
systemctl stop jssdb@probe
/usr/local/sbin/jssdb-server check --data probe/datenbank
```

## 4. Ergebnisse holen, Server löschen

Auf dem PC:

```sh
scp -r root@SERVER:/root/probe/ergebnisse ergebnisse-server
```

Schick mir diesen Ordner und den Ordner `ergebnisse` auf dem PC, auch wenn alles bestanden ist. **Lösch den Server erst, wenn ich sie gesehen habe.** Ausschalten reicht nicht: [Hetzner berechnet ihn, bis er gelöscht ist](https://docs.hetzner.com/cloud/billing/faq/).

| Datei | Inhalt |
|---|---|
| `bericht.txt` | Ergebnis, Speicher je Stunde, Dauer der Antworten |
| `messwerte.csv` | jede Minute eine Zeile: Speicher, offene Dateien, Platz |
| `fehler.txt` | was schiefging. Fehlt sie, ging nichts schief |
| `meldungen.txt` | bei den Ausfällen: Anfragen, die abgebrochen sind. Das ist erwartet |

Steht irgendwo **BESTÄTIGTE EINGABE FEHLT** oder kommt der Server nicht zurück, dann lass ihn, wie er ist. Starte und lösche nichts, damit sich die Ursache finden lässt.

## Was das nicht zeigt

- **Kein echter Stromausfall.** Was eine Festplatte in ihrem eigenen Zwischenspeicher hat, geht nur ohne Strom verloren. Auf einem gemieteten Server lässt sich das nicht prüfen, sondern erst auf eigener Technik.
- **Geteilte Kerne:** Bei günstigen Servern rechnen andere Kunden mit. Die Antwortzeiten schwanken deshalb und taugen nicht als Messung.
- **Die 200 Nutzer laufen beim Dauerlauf auf dem Server selbst.** Browser und Firmennetz fehlen.
- **Nicht dabei** sind Freigaben, Kommentare, Datenbanken als Quellen, laufende Nachrichten und das Firmenkonto.

## Auf einem eigenen Server

Alles geht genauso, nur der Strom lässt sich wirklich trennen: Lass `--neustart` weg, zieh auf Ansage den Stecker, und steck ihn nach 10 Sekunden wieder ein. Stell vorher im BIOS ein, dass der Server von selbst startet, wenn der Strom wiederkommt. Für eine schaltbare Steckdose nehmen `--aus` und `--an` beliebige Befehle.

- `python3 jssdb_probe.py entfernen --ja` löscht das Projekt `probe` mit seinen Sicherungen. Die Ergebnisse und andere Projekte bleiben.
- Fehlt `python3` unter Red Hat oder AlmaLinux 8, nimm `/usr/libexec/platform-python`.
