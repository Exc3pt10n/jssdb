# Notfallhandbuch

Was zu tun ist, wenn JSSDB auf dem Linux-Server ausfällt, Daten beschädigt sind oder ein falscher Stand gilt. Du brauchst keine Vorkenntnisse in JSSDB, nur Zugang als `root`. Alle Befehle stehen so da, dass du sie kopieren kannst. In den Beispielen heißt das Projekt `verkauf`: Setze überall den Namen von eurem [Notfallblatt](#das-notfallblatt) ein, ebenso eure Adresse statt `jssdb.firma.de`. Steht der Name nirgends, zeigt ihn `jssdb-server stand`.

Die Anleitungen gelten für das [Linux-Paket](betreiben.md#als-dienst-auf-einem-linux-server). Findet das System `jssdb-server` nicht, nimm `/usr/local/sbin/jssdb-server`. Dateien änderst du mit einem Editor wie `nano /etc/jssdb/verkauf.conf`: Strg+O speichert, Strg+X beendet.

## Zuerst

1. **Lösche nichts,** vor allem nichts im Ordner `datenbank`. Die Anleitungen hier legen den alten Stand nur beiseite. Nur bei einer [vollen Festplatte](#die-festplatte-ist-voll) muss etwas weg, und auch dann kannst du es meist verschieben.
2. **Starte nicht auf Verdacht neu.** Sieh erst nach, was los ist.
3. **Schreib mit:** Uhrzeit, Befehl, Ergebnis.

Kommst du noch auf die Seite, zeigt **Verwaltung**, **Zustand** allen mit der Rolle `alles`, was gerade nicht stimmt.

**Antwortet der Server selbst nicht** und ist nicht schnell zu retten? Dann [ersetze ihn](#den-server-ersetzen). Sonst melde dich auf ihm an und sieh nach:

```sh
jssdb-server stand
journalctl -u jssdb@verkauf -n 30 --no-pager
df -h /var/lib/jssdb /var/backups/jssdb
```

| Was du siehst | Weiter mit |
|---|---|
| Es begann mit einem Update, oder `stand` sagt, dass eines unterbrochen wurde | [Ein Update ging schief](#ein-update-ging-schief) |
| `inactive` oder `failed` | [Der Dienst läuft nicht](#der-dienst-läuft-nicht) |
| `activating`, und im Log steht `damaged database` oder `Die Datenbank ist beschädigt` | [Eine Tabelle ist beschädigt](#eine-tabelle-ist-beschädigt) |
| Alles läuft, aber Zahlen sind falsch oder etwas wurde versehentlich geändert | [Zurück zu einem früheren Zeitpunkt](#zurück-zu-einem-früheren-zeitpunkt) |
| `Die Festplatte ist voll` oder `Platte fast voll`, oder `df` zeigt 100 % | [Die Festplatte ist voll](#die-festplatte-ist-voll) |
| Der Browser warnt vor dem Zertifikat, oder niemand kann sich anmelden | [Niemand kommt hinein](#niemand-kommt-hinein) |
| Alles läuft, aber `/health` oder eure Überwachung meldet `warnung` | Den Grund nennt die Seite unter **Verwaltung**, **Zustand**. Meist ist es eine volle Platte oder eine gescheiterte Sicherung |

## Der Dienst läuft nicht

```sh
systemctl start jssdb@verkauf
journalctl -u jssdb@verkauf -n 10 --no-pager
```

Steht am Ende `Läuft auf`, ist alles wieder da. Was bestätigt gespeichert war, ist noch vorhanden, und alle müssen sich neu anmelden. Sonst nennt das Log den Grund:

| Im Log | Was hilft |
|---|---|
| `damaged database` | [Eine Tabelle ist beschädigt](#eine-tabelle-ist-beschädigt) |
| `the database is open elsewhere` | Ein anderer Befehl benutzt die Datenbank. Warte, bis er fertig ist |
| etwas zu Zertifikat, Schlüssel oder Port | Die Angaben in `/etc/jssdb/verkauf.conf` stimmen nicht, oder das Konto `jssdb` darf die Dateien nicht lesen: `chown jssdb /etc/jssdb/*.pem` |

Kommst du nach einer halben Stunde nicht weiter, [ersetze den Server](#den-server-ersetzen). Die Ursache kannst du danach in Ruhe suchen.

## Den Server ersetzen

Für einen Server, der weg ist oder dem du nicht mehr traust. **Verloren gehen höchstens die letzten 15 Minuten,** wenn JSSDB auf einen zweiten Rechner gesichert hat.

Du brauchst einen leeren Linux-Rechner, das JSSDB-Paket, den Ordner mit den Sicherungen, das Zertifikat und das Notfallblatt.

1. **Sorge dafür, dass der alte Server nicht wieder anläuft.** Zieh das Netzwerkkabel, oder schalte die virtuelle Maschine ab. Sonst arbeiten manche auf dem alten und manche auf dem neuen. Lösche ihn aber nicht.
2. **Installiere JSSDB** auf dem neuen Rechner, in derselben Version wie bisher oder einer neueren. Geh zuerst mit `cd` in den Ordner, in dem das Paket liegt:
   ```sh
   tar xzf jssdb-server-*-linux-x86_64.tar.gz
   cd jssdb-server-*/
   ./jssdb-server installieren
   ```
3. **Verbinde den Ordner mit den Sicherungen,** wieder als `/var/backups/jssdb-zweit`. Trag dazu die Zeile vom Notfallblatt am Ende von `/etc/fstab` ein. Dann bleibt die Verbindung auch nach einem Neustart:
   ```sh
   mkdir -p /var/backups/jssdb-zweit
   mount /var/backups/jssdb-zweit
   ls /var/backups/jssdb-zweit
   ```
   Jetzt muss dort ein Ordner `verkauf-laufend` zu sehen sein. Gib die Dateien dem Konto `jssdb` dieses Rechners, das fast immer eine andere Nummer hat als auf dem alten, und sieh nach, welche Stände es gibt:
   ```sh
   chown -R jssdb: /var/backups/jssdb-zweit
   jssdb-server app staende /var/backups/jssdb-zweit/verkauf-laufend
   ```
   Verweigert das Netzlaufwerk `chown`, muss es jemand auf dem Rechner ändern, dem die Platte gehört.
4. **Hol den neuesten Stand zurück:**
   ```sh
   jssdb-server app wiederherstellen /var/backups/jssdb-zweit/verkauf-laufend verkauf
   ```
   Am Ende steht, was nicht in der Sicherung ist und neu eingerichtet werden muss, etwa Passwörter von Datenbanken. Kopiere dir diese Liste.
5. **Starte das Projekt,** vorerst nur auf dem Server selbst:
   ```sh
   jssdb-server projekt verkauf
   ```
6. **Mach es für andere erreichbar.** Geh mit `cd` in den Ordner mit Zertifikat und Schlüssel, und leg beide ab:
   ```sh
   install -o jssdb -g jssdb -m 600 kette.pem schluessel.pem /etc/jssdb/
   ```
   Ersetze in `/etc/jssdb/verkauf.conf` die Zeile, die mit `OPTIONEN=` beginnt, durch die vom Notfallblatt. Die Zeilen mit `#` davor wirken nicht. Zum Beispiel:
   ```sh
   OPTIONEN="--adresse 0.0.0.0 --port 443 --zertifikat /etc/jssdb/kette.pem --schluessel /etc/jssdb/schluessel.pem --zweite-sicherung /var/backups/jssdb-zweit"
   ```
   Dann `systemctl restart jssdb@verkauf`.
7. **Öffne Port 443** in der Firewall des Rechners, unter Red Hat zum Beispiel mit `firewall-cmd --permanent --add-service=https && firewall-cmd --reload`. Bitte dann die Leute, die euer Netz verwalten, den Namen der Seite im DNS auf die IP-Adresse des neuen Rechners umzustellen.
8. **Arbeite die Liste aus Schritt 4 ab.** `jssdb-server app einrichten verkauf` zeigt sie jederzeit wieder. Die Passwörter dafür liegen dort, wo es das Notfallblatt sagt. Fehlt dir eines, können trotzdem alle arbeiten, aber ohne Nachrichten merkt niemand den nächsten Fehler, und ohne Passwort einer Datenbank scheitert das Laden. Hol es am selben Tag nach.
9. **Prüfe das Ergebnis,** siehe [Bevor du Entwarnung gibst](#bevor-du-entwarnung-gibst).

**Ohne zweite Sicherung** nimmst du statt `verkauf-laufend` den neuesten Ordner, den ihr anderswohin kopiert habt, etwa `verkauf-2027-01-31-020000`. Dann fehlt alles, was nach dieser Zeit eingegeben wurde.

## Eine Tabelle ist beschädigt

JSSDB zeigt dann einen Fehler statt falscher Zahlen. Liegt der Schaden in einer kleinen Tabelle, startet die Seite gar nicht, sonst fallen nur die Berichte aus, die sie brauchen. **Beschädigte Tabellen kommen nicht in die Sicherungen.**

1. **Anhalten, kopieren, nachsehen.** Die Kopie braucht so viel Platz wie das Projekt:
   ```sh
   systemctl stop jssdb@verkauf
   cp -a /var/lib/jssdb/verkauf /var/lib/jssdb/verkauf-beschaedigt
   jssdb-server check --data verkauf/datenbank
   ```
   Hinter jeder beschädigten Tabelle steht `DAMAGED`.
2. **Wähle den Weg** nach ihrem Namen:

   | Beschädigt ist | Weg |
   |---|---|
   | ein Name mit `_journal` am Ende, `plattform_sperren`, `plattform_kommentare`, `plattform_freigaben` | Das sind Eingaben von Menschen. [Zurück zum neuesten Stand](#zurück-zu-einem-früheren-zeitpunkt) |
   | das Log, das Manifest, oder `check` bricht ab | Ebenso zurück zum neuesten Stand |
   | `plattform_positionen` oder eine `_roh`-Tabelle, die aus Kafka, MQTT oder dem Log einer Datenbank kommt | Ebenso. Solche Quellen liefern Älteres oft nicht noch einmal |
   | nur andere Tabellen | Schritt 3. Er holt alles zurück, was noch in den Dateien und Quellen steht. Bei `plattform_laeufe` fehlt danach die Liste der alten Läufe |

3. **Neu berechnen.** Lösche jede beschädigte Tabelle einzeln, hier `auftraege_roh`, und lass alles neu laden:
   ```sh
   jssdb-server drop auftraege_roh --salvage --data verkauf/datenbank
   jssdb-server app ausfuehren verkauf
   ```
   Das klappt nur, wenn alle Dateien und Datenbanken, aus denen sie kam, noch da sind, auch die früheren Lieferungen unter demselben Dateinamen. Kämen weniger Zeilen zurück, bricht der Lauf ab und speichert nichts. Dann geh zurück zum neuesten Stand.
4. **Prüfen und starten:**
   ```sh
   jssdb-server check --data verkauf/datenbank
   systemctl start jssdb@verkauf
   ```

Schäden kommen meist von der Festplatte oder vom Speicher des Rechners. Lass beides prüfen. Tritt es noch einmal auf, [ersetze den Server](#den-server-ersetzen).

Lösche `verkauf-beschaedigt`, sobald niemand mehr etwas daraus braucht. [Gelöschte Personen](betreiben.md#was-das-löschen-nicht-erreicht) stehen in solchen Kopien weiter.

## Zurück zu einem früheren Zeitpunkt

Für falsche Daten, versehentlich überschriebene Planwerte oder eine Tabelle, die sich nicht neu berechnen lässt. **Alles, was nach diesem Zeitpunkt eingegeben wurde, fehlt danach.** Das entscheidet, wer auf dem Notfallblatt steht, nicht die Technik.

Geht es nur um wenige Werte, ist es oft besser, sie neu einzutragen. Wer wann was geändert hat, zeigt die Seite **Protokoll**. War nur ein ausgeliefertes Modell falsch, liefert das vorige wieder aus: [Zurück zu einem früheren Stand](pc-und-server.md#zurück-zu-einem-früheren-stand). Dabei bleiben alle Eingaben.

1. **Welche Stände gibt es?** Die Zeiten sind die des Servers:
   ```sh
   jssdb-server app staende /var/backups/jssdb/verkauf-laufend
   ```
   Alle 10 Minuten entsteht einer, wenn sich etwas geändert hat. Nach 48 Stunden bleibt einer je Tag, für 14 Tage.
2. **Anhalten und den jetzigen Stand beiseitelegen.** Er bleibt vollständig erhalten:
   ```sh
   systemctl stop jssdb@verkauf
   mv /var/lib/jssdb/verkauf /var/lib/jssdb/verkauf-vorher
   ```
   Gibt es `verkauf-vorher` schon, nimm einen anderen Namen.
3. **Zurückholen.** Es gilt der letzte Stand bis zu dieser Minute. Ohne `--zeitpunkt` kommt der neueste:
   ```sh
   jssdb-server app wiederherstellen /var/backups/jssdb/verkauf-laufend verkauf --zeitpunkt "2027-01-31 10:15"
   ```
4. **Nachholen, was nicht in Sicherungen steht.** Auf demselben Server liegt es noch im alten Ordner. Gibt es eine dieser Dateien nicht, war sie nicht eingerichtet:
   ```sh
   cd /var/lib/jssdb
   for d in quellen.yaml anmeldung-geheimnis.yaml nachrichten.yaml transport.schluessel weitergabe.json; do
     test -e verkauf-vorher/zugang/$d && cp -p verkauf-vorher/zugang/$d verkauf/zugang/
   done
   ```
5. **Starten:**
   ```sh
   systemctl start jssdb@verkauf
   ```

War es der falsche Zeitpunkt, wiederhole alles ab Schritt 2 mit einem neuen Namen. Lösche `verkauf-vorher` erst, wenn niemand mehr etwas daraus braucht, aber vergiss es nicht: [Gelöschte Personen](betreiben.md#was-das-löschen-nicht-erreicht) stehen in solchen Kopien weiter.

## Ein Update ging schief

Startet ein Projekt mit der neuen Version nicht, kommt die alte von selbst zurück.

**Das Update wurde unterbrochen,** zum Beispiel weil die Verbindung abbrach: Ruf es noch einmal auf, im ausgepackten Ordner der neuen Version, zum Beispiel:

```sh
cd /root/jssdb-server-0.2.0-*/
./jssdb-server installieren
```

Danach starten die Projekte wieder, und `jssdb-server stand` nennt keine Unterbrechung mehr. Die Antwort `ist schon installiert` heißt, dass das Update fertig ist.

**Die neue Version läuft, macht aber Fehler:**

```sh
jssdb-server zurueck
```

Alle Eingaben bleiben. Kann die alte Version die Daten nicht mehr lesen, sagt der Befehl das und ändert nichts. Dann geht es nur mit den Daten von vor dem Update. Der erste Befehl sagt, was fehlen würde, der zweite macht es:

```sh
jssdb-server zurueck --mit-daten
jssdb-server zurueck --mit-daten --ja
```

Der neuere Stand bleibt in einem Ordner daneben, zum Beispiel `verkauf.neuer-stand-2027-01-31-181500`. Trag nach, was seit dem Update eingegeben wurde.

**Die alte Version kann weniger.** Vor 0.2.0 wird nur einmal am Tag gesichert, und `staende` und `/health` gibt es noch nicht. Mach dann zusätzlich selbst Sicherungen, bei angehaltener Seite: `jssdb-server app sichern verkauf /var/backups/jssdb`. Was Versionen dir zusagen, steht unter [Versionen und Updates](versionen.md).

## Die Festplatte ist voll

Nichts Gespeichertes geht verloren, und Berichte gehen weiter. Nur neue Eingaben und Läufe lehnt JSSDB ab.

1. **Welche Platte ist voll?**
   ```sh
   df -h /var/lib/jssdb /var/backups/jssdb
   ```
   Die Zeile mit `100%` ist es. Ihre letzte Spalte nennt, wo die Platte eingehängt ist, zum Beispiel `/` oder `/var/lib/jssdb`.
2. **Was braucht dort den Platz?** Setz hinter `du -xh` ein, was in der letzten Spalte stand:
   ```sh
   du -xh /var/lib/jssdb --max-depth=3 2>/dev/null | sort -h | tail -20
   ```
3. **Schaffe Platz:**

   | Was | Darf es weg? |
   |---|---|
   | Alte Logs des Systems | Ja: `journalctl --vacuum-size=200M` |
   | Alte Pakete und Dateien, die jemand abgelegt hat | Im Zweifel verschieben |
   | Ordner wie `verkauf-vorher`, `verkauf-beschaedigt` oder `verkauf.neuer-stand-…` neben dem Projekt | Erst fragen, ob noch jemand etwas daraus braucht, oder verschieben |
   | Tägliche Sicherungen wie `verkauf-2027-01-31-020000` | Die ältesten, aber nie die neueste |
   | Sicherungen im Ordner `vor-update` | Die ältesten. Die vom letzten Update braucht der [Weg zurück](#ein-update-ging-schief) |
   | Der Ordner `datenbank` im Projekt und alles in Ordnern, die auf `-laufend` enden | **Nie** |

   Verschieben kannst du auf einen anderen Rechner oder auf eine andere Platte mit genug Platz:
   ```sh
   mkdir -p /root/ausgelagert
   mv /var/lib/jssdb/verkauf-vorher /root/ausgelagert/
   ```
4. **Starten musst du nichts.** Sobald Platz ist, geht es weiter. Wiederhole gescheiterte Läufe auf der Seite **Ladeläufe**.

**Ist nur die Platte mit den Sicherungen voll,** merkt beim Arbeiten niemand etwas, aber neue Sicherungen scheitern. Schaffe ebenso Platz und prüfe nach 15 Minuten mit `jssdb-server app staende /var/backups/jssdb/verkauf-laufend`, ob nach der nächsten Eingabe ein neuer Stand entsteht.

Frei bleiben sollte mindestens so viel, wie der Ordner `datenbank` groß ist.

## Niemand kommt hinein

| Problem | Was hilft |
|---|---|
| Das Zertifikat ist abgelaufen | Geh mit `cd` in den Ordner mit den neuen Dateien und leg sie über die alten: `install -o jssdb -g jssdb -m 600 kette.pem schluessel.pem /etc/jssdb/`. Ein Neustart ist nicht nötig. Kurz danach steht im Log `Das erneuerte Zertifikat ist in Gebrauch` |
| Das Firmenkonto geht nicht | Mit dem lokalen Notfallkonto anmelden. Wer schon angemeldet ist, kann meist noch etwa eine Stunde weiterarbeiten |
| Jemand hat sein Passwort vergessen | Wer die Rolle `alles` hat, vergibt auf der Seite unter **Verwaltung**, **Nutzer und Rollen** ein neues |
| Alle mit der Rolle `alles` haben ihr Passwort verloren | `jssdb-server app nutzer verkauf chef --neues-passwort` auf dem Server. Das geht, während die Seite läuft. Wer welche Rollen hat, zeigt `jssdb-server app nutzer verkauf` |
| Die Seite ist vom Server aus erreichbar, von anderen Rechnern nicht | Firewall, Netz oder Name. In `/etc/jssdb/verkauf.conf` muss `--adresse 0.0.0.0` stehen |

## Geplant umziehen

Hier geht nichts verloren, weil du die letzte Sicherung machst, wenn niemand mehr arbeitet.

1. Kündige es an. Die Seite steht, bis der neue Server läuft.
2. Halte das Projekt auf dem alten Server an, auch für den nächsten Start des Rechners, und sichere ein letztes Mal:
   ```sh
   systemctl disable --now jssdb@verkauf
   jssdb-server app sichern verkauf /var/backups/jssdb-zweit
   ```
   Von Hand sichern geht nur, solange die Seite angehalten ist. Der Befehl nennt den neuen Ordner, zum Beispiel `verkauf-2027-01-31-180000`.
3. Mach auf dem neuen Server weiter wie bei [Den Server ersetzen](#den-server-ersetzen) ab Schritt 2. In Schritt 4 nimmst du den Ordner von eben statt `verkauf-laufend`.
4. Lass den alten Server noch zwei Wochen stehen, aber angehalten.

## Bevor du Entwarnung gibst

- [ ] `jssdb-server stand` zeigt `active`.
- [ ] `curl https://jssdb.firma.de/health`, von einem anderen Rechner, antwortet `{"status":"ok"}`. Kommt das Zertifikat von eurer eigenen Firma, öffne die Adresse lieber im Browser.
- [ ] Du kannst dich anmelden, und ein Bericht zeigt Zahlen, die jemand aus der Fachabteilung erkennt.
- [ ] Die letzten Eingaben sind da. Hast du einen Stand zurückgeholt, suche auf der Seite **Protokoll** den Eintrag „Wiederhergestellt aus der Sicherung“. Die Eingabe davor ist die jüngste, die es noch gibt. Sag allen diese Uhrzeit, damit sie nachtragen können, was fehlt.
- [ ] Ein Lauf gelingt: auf der Seite **Ladeläufe** mit **Jetzt laden**.
- [ ] Es wird wieder gesichert. Der Lauf von eben ist eine Änderung, also erscheint nach spätestens 15 Minuten in beiden Ordnern ein neuer Stand:
  ```sh
  jssdb-server app staende /var/backups/jssdb/verkauf-laufend
  jssdb-server app staende /var/backups/jssdb-zweit/verkauf-laufend
  ```
- [ ] Nach einem Neustart des Rechners ist alles von selbst wieder da, auch der zweite Ordner. Probier es aus, bevor wieder alle arbeiten, oder am selben Abend.
- [ ] Nachrichten kommen an: `jssdb-server app nachricht verkauf NAME --testen`.

Schreib danach auf, was passiert ist, wie lange es dauerte und was hier unklar war. Fehler in JSSDB meldest du mit der Zeile aus `jssdb version` und den Meldungen aus dem Log, ohne echte Daten.

## Das Notfallblatt

Füll es aus, solange alles läuft, und bewahre es außerhalb des Servers auf. Zertifikat, Schlüssel und Passwörter gehören nicht auf das Blatt, sondern in den Passwortspeicher der Firma.

| | |
|---|---|
| Name des Projekts | |
| Adresse der Seite | |
| Server: Name, IP-Adresse, wo er steht, wer den Zugang hat | |
| Version von JSSDB, und wo das Paket liegt | |
| Zweite Sicherung: Rechner und Ordner, Zeile aus `/etc/fstab` | |
| Inhalt von `/etc/jssdb/verkauf.conf` | |
| Wo Zertifikat und Schlüssel liegen, gültig bis | |
| Wo die Passwörter für Datenbanken, Mail oder Teams und das Firmenkonto liegen | |
| Lokales Notfallkonto, und wo sein Passwort liegt | |
| Wer entscheidet, auf welchen Stand es zurückgeht, mit Telefonnummer | |
| Wer den Nutzern Bescheid sagt | |
| Wer Netz und DNS verwaltet, mit Telefonnummer | |
| Ersatzrechner, der genommen werden kann | |
| Zuletzt geübt am, Dauer | |

**Übe es,** bevor du es brauchst, und danach jedes halbe Jahr. Ob eine Sicherung taugt, prüft jederzeit auch `jssdb-server app probe /var/backups/jssdb-zweit/verkauf-laufend /var/tmp`, ohne etwas zu ändern.

## Was erprobt ist

Am 1. Januar 2027 in Containern mit AlmaLinux 9 und dem kleinen Beispielprojekt. Zwei KI-Helfer, die JSSDB nicht kannten, hatten nur diese Anleitung:

| Was | Wer | Ergebnis |
|---|---|---|
| Server ersetzen | Helfer | Gelungen |
| Zurück zur alten Version, ohne und mit den Daten von davor; ein unterbrochenes Update | Helfer | Gelungen |
| Die Platte mit dem Projekt ist voll | Helfer | Gelungen |
| Zertifikat abgelaufen, Passwörter verloren | Helfer | Gelungen |
| Die Platte mit den Sicherungen ist voll | Helfer | Ursache gefunden, aber nicht bis zum Ende gespielt |
| Beschädigte Tabelle, zurück zu einem Zeitpunkt, geplanter Umzug | von uns | Gelungen |

Nach ihren Hinweisen wurde die Anleitung verbessert. Die neue Fassung hat noch niemand Fremdes erprobt. Der Weg zurück nach einem Update wird außerdem [bei jeder Änderung](versionen.md#wie-das-geprüft-wird) geprüft.

Nicht erprobt sind ein echter Server, ein echtes Netzlaufwerk, Firewall und DNS, ein Firmenkonto, das nicht geht, ein großes Projekt und ein Mensch, der danach arbeitet.
