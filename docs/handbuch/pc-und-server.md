# Auf dem PC entwickeln, auf dem Server arbeiten

Für alle, die ein Projekt weiterbauen, mit dem andere schon arbeiten. Die Seite läuft auf einem Server, gebaut wird auf dem eigenen PC. Dieser Teil geht den ganzen Weg einmal durch. Die Einzelheiten stehen unter [Betreiben](betreiben.md).

| | PC | Git | Server |
|---|---|---|---|
| Modell: Berichte, Tabellen, Planungen, Rollen | ja | ja | ja, durch `ausliefern` |
| Echte Daten | nein, nur [Testdaten](betreiben.md#testdaten-auf-den-pc-holen) | nein | ja |
| Planwerte, Nutzer, Passwörter | eigene zum Probieren | nein | ja |

Auf dem PC brauchst du JSSDB und [Git](https://git-scm.com). Auf PC und Server sollte dieselbe Version von JSSDB laufen, `jssdb version` zeigt sie.

## Einmal: den Server vorbereiten

Das macht, wer den Server verwaltet, als `root`. JSSDB läuft dort [als Dienst](betreiben.md#als-dienst-auf-einem-linux-server), das Projekt heißt hier `verkauf`.

Andere Rechner kommen nur mit einem Zertifikat auf die Seite. Zertifikat und Schlüssel muss das Konto `jssdb` lesen dürfen:

```sh
install -o jssdb -g jssdb -m 600 kette.pem schluessel.pem /etc/jssdb/
```

Danach trägst du beides in `/etc/jssdb/verkauf.conf` ein, das Beispiel steht dort schon, und startest neu mit `systemctl restart jssdb@verkauf`. Ob es läuft, zeigt `jssdb-server stand`.

Wer ausliefert, braucht einen eigenen Nutzer mit der Rolle `alles`. So steht im Protokoll, wer was geändert hat:

```sh
jssdb-server app nutzer verkauf dora --rollen alles
```

Lädt das Modell aus Datenbanken oder Datenströmen, richtest du auch diese auf dem Server ein, mit `jssdb-server app quelle verkauf …` oder im Browser unter [Verwaltung, Quellen](betreiben.md#nutzer-im-browser-verwalten).

## Einmal: das Projekt in Git legen

Ausgeliefert wird immer ein Commit. **Echte Daten gehören nicht in Git.** Im Ordner des Projekts braucht es deshalb eine Datei `.gitignore` mit dieser Zeile. Wurde das Projekt mit `vorschlag` begonnen, gibt es sie schon:

```sh
/daten/
```

Dann, im Ordner des Projekts:

```sh
git init
git add .
git commit -m "Erster Stand"
```

Arbeitet ihr zu mehreren, leg dafür ein gemeinsames Projekt auf eurem Git-Server an und schick den Stand mit `git push` dorthin.

## Ausliefern

```sh
jssdb app ausliefern verkauf https://server.firma.de --nutzer dora
```

Das ist nur eine Vorschau. Sie nennt den Stand, der auf dem Server läuft, und was sich an Dateien und Daten ändern würde. Die Dateien mit den Daten gehen nicht von selbst mit. Beim ersten Mal, und wenn eine neue Tabelle dazukommt, nennst du sie. Nimm dafür die echten Dateien, nicht deine Testdaten:

```sh
jssdb app ausliefern verkauf https://server.firma.de --nutzer dora --lieferung daten/Auftraege_2026.csv --lieferung daten/Kunden.xlsx
```

Passt in der Vorschau alles, kommt derselbe Befehl noch einmal, mit `--ja` und dem Code aus der letzten Zeile.

Hat eure Firma eine eigene Zertifizierungsstelle, kennt der PC sie vielleicht nicht. Dann hängst du bei `ausliefern`, `hochladen` und `testdaten` deren Zertifikat an: `--ca firma-ca.pem`.

## Ein neuer PC oder eine neue Kollegin

Das Modell kommt aus Git, die Daten kommen als Testdaten vom Server:

```sh
git clone https://git.firma.de/verkauf.git
jssdb app testdaten verkauf https://server.firma.de --nutzer emil
```

Auch das ist erst eine Vorschau, und `--ja` mit dem Code holt die Daten. Danach zeigt `jssdb app starten verkauf` alle Berichte auf dem eigenen PC. Zum Holen reicht eine Rolle mit `testdaten: ja`, zum Ausliefern nicht.

Kommt eine neue Datei dazu, die es auf dem Server noch nicht gibt, legst du sie auf dem PC nach `daten` und [nimmst sie auf](bauen-mit-aica.md#2-die-datei-aufnehmen). Sie wird neben den Testdaten geladen. Beim Ausliefern schickst du sie mit `--lieferung` mit.

Spätere Dateien für Tabellen, die es schon gibt, [lädt man auf der Seite hoch](betreiben.md#neue-dateien-hochladen). Das kann auch jemand ohne JSSDB auf dem PC.

## Jede Änderung

1. Hol den neuesten Stand: `git pull`.
2. Ändere das Modell, mit AICA oder selbst.
3. Prüfe und sieh es dir an: `jssdb app pruefen verkauf`, `jssdb app ausfuehren verkauf`, `jssdb app starten verkauf`.
4. Halte den Stand fest: `git add .`, `git commit -m "Menge je Region"`, `git push`.
5. Sieh dir die Vorschau von `ausliefern` an und liefere aus.

Auf dem Server arbeiten alle währenddessen weiter.

## Mehrere gleichzeitig

Jede Auslieferung ersetzt das ganze Modell auf dem Server. Hat Dora etwas ausgeliefert, das Emil noch nicht geholt hat, würde seine Auslieferung ihre Änderung zurücknehmen. Die Vorschau warnt davor:

> Achtung: Auf dem Server steht etwas, das dein Stand in Git nicht enthält. Mit dem Ausliefern geht es dort verloren: berichte/umsatz_region.yaml.

Dann holt Emil erst Doras Stand mit `git pull` und sieht sich die Vorschau neu an. Liefern beide im selben Moment aus, gewinnt der erste, und der zweite muss die Vorschau wiederholen. Arbeitet ihr an verschiedenen Themen, helfen [Bereiche](bauen-mit-aica.md#mehrere-themen-in-einem-projekt): `--bereich logistik` liefert nur diesen Teil aus.

**Die Warnung hält niemanden auf.** Wer den Code trotzdem eingibt, liefert aus. Soll eine zweite Person freigeben, richtet ihr einen [Testserver davor](#über-einen-testserver-e-q-p) ein.

## Über einen Testserver (E-Q-P)

Ohne Einrichtung liefert jeder direkt auf den Server aus, der es darf (E-P). Sollen Änderungen erst auf einem Testserver (Q) geprüft und freigegeben werden, bevor sie auf den echten (P) kommen, stellt ihr das je Server ein. P nimmt dann nur noch an, was in Q freigegeben wurde.

**Einmal einrichten.** Wer die Server verwaltet, legt auf Q fest, wer freigeben darf. Der Befehl nennt einen Schlüssel, und den bekommt P:

```sh
jssdb-server app transport verkauf --freigeber tina                  # auf Q
jssdb-server app transport verkauf --nur-freigegeben SCHLUESSEL      # auf P
```

Der Schlüssel ist kein Geheimnis. Er muss nur unverändert ankommen. Q und P brauchen keine Verbindung zueinander, und mit welchem Git-Server ihr arbeitet, spielt keine Rolle.

**Jede Änderung** geht dann so:

1. Dora liefert ihren Commit an Q aus, wie oben beschrieben, beim ersten Mal das ganze Modell.
2. Tina prüft ihn dort. Auf der Seite steht links **Freigabe**: welcher Stand läuft, jede Zeile, die sich seit der letzten Freigabe geändert hat, und der Knopf **Diesen Stand freigeben**. Maßgeblich sind diese Zeilen, denn den Namen des Commits gibt an, wer ausliefert. Danach lädt sie die Freigabe als Datei herunter und gibt sie Dora. Dora kann sie auch selbst holen:
   ```sh
   jssdb app freigabe https://test.firma.de --nutzer dora --datei freigabe.json
   ```
3. Dora liefert denselben Commit an P aus, mit der Freigabe:
   ```sh
   jssdb app ausliefern verkauf https://server.firma.de --nutzer dora --freigabe freigabe.json
   ```

P prüft die Unterschrift und ob es genau der freigegebene Stand ist. Hat Dora inzwischen weitergebaut, holt sie ihn mit `git checkout` zurück, die Meldung nennt den Commit.

- **Vier Augen:** Wer seit der letzten Freigabe selbst an Q ausgeliefert hat, kann nicht freigeben. In einem kleinen Team schaltet `--auch-eigene` hinter `--freigeber` das ab.
- **Nur ein Bereich:** Auf der Seite wählst du den Umfang, beim Befehl `--bereich logistik`. Das gilt dann auch nur für diesen Bereich.
- **Zurück:** Ein früher freigegebener Stand geht mit seiner Freigabe wieder nach P. Hebt die Dateien deshalb auf. Zurücknehmen lässt sich eine Freigabe nicht.
- **Daten** gehören nicht zur Freigabe, auch nicht die Dateien, die mit `--lieferung` mitkommen.
- **Im Notfall**, etwa wenn Q steht, zeigt die Vorschau auf P eine Kennung. Damit lässt, wer P verwaltet, diesen einen Stand vier Stunden lang durch. Schreibt in den Grund, wer es entschieden hat:
  ```sh
  jssdb-server app transport verkauf --notfall KENNUNG --grund "Q steht, entschieden von Max"
  ```
  Danach gehört der Stand auch nach Q, sonst nimmt ihn die nächste Freigabe wieder zurück.

Einrichtung, Freigaben und Notfälle stehen im [Protokoll](betreiben.md#wer-hat-was-geändert). `jssdb-server app transport verkauf` zeigt, was gilt, und `--loeschen` schaltet den Weg wieder ab. Wer sich auf P selbst als Verwalter anmelden kann, kommt an allem vorbei.

## Zurück zu einem früheren Stand

Gefällt eine Änderung nicht, lieferst du einen früheren Commit aus:

```sh
git log --oneline
git checkout 46bc7f6
jssdb app ausliefern . https://server.firma.de --nutzer dora
git checkout -
```

Die Warnung von oben erscheint auch hier, und diesmal ist es richtig so. Planwerte, die inzwischen eingegeben wurden, bleiben. Damit die nächste Auslieferung die Änderung nicht wieder mitbringt, nimm sie danach auch in Git zurück, mit `git revert`.

Die Sicherung, die der Server vor jeder Auslieferung macht, brauchst du nur, wenn auch die Daten falsch sind.

## Wenn etwas nicht geht

| Meldung | Lösung |
|---|---|
| `UnknownIssuer` | Der PC kennt die Zertifizierungsstelle nicht: `--ca DATEI` |
| `auf dem Server fehlen noch Lieferungen` | Die genannten Dateien mit `--lieferung` mitschicken |
| `auf dem Server darf JSSDB den Ordner … nicht lesen` | `chown -R jssdb: /var/lib/jssdb/verkauf/daten` auf dem Server |
| `diese Änderungen sind noch nicht in Git` | Erst committen, dann ausliefern |
| `nimmt nur Stände an, die auf dem Server davor freigegeben sind` | Erst an den Testserver ausliefern und dort freigeben lassen, dann `--freigabe DATEI` |
| `freigegeben ist Stand …, und dieser hier ist ein anderer` | `git checkout` mit dem genannten Commit |
| `seit der Vorschau hat sich das Modell … geändert` | Jemand war schneller. Die Vorschau noch einmal ansehen |

Der Weg ist in Containern unter Linux erprobt, mit erfundenen Daten: mit einem Server und zwei PCs, und mit Testserver und echtem Server, die einander nicht erreichen. Auf einem PC mit Windows und mit einem Zertifikat einer echten Firma noch nicht.
