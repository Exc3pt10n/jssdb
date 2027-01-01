# Versionen und Updates

Was eine Versionsnummer bedeutet, worauf du dich bei einem Update verlassen kannst und was nicht zugesagt ist.

`jssdb version` nennt Nummer, Kennung und Datum. Gib bei Fragen immer die ganze Zeile an:

```console
$ jssdb version
jssdb …
```

Was neu ist, steht in der [Liste der Änderungen](../../CHANGELOG.md). Was du bei einem Update tun musst, steht dort unter **Vor dem Update**.

## Was die Nummer sagt

| Beispiel | Was sich ändern darf |
|---|---|
| 0.2.0 → 0.2.1 | Nur Fehler sind behoben. Dateien der Datenbank und Modelle bleiben gleich, und der Weg zurück kostet keine Daten |
| 0.2.1 → 0.3.0 | Neue Funktionen. Das Format der Datenbank darf sich ändern, und Befehle oder Modelle dürfen sich ändern, wenn es in der Liste steht |
| ab 1.0.0 | Was vorhandene Modelle oder Befehle bricht, gibt es nur mit einer neuen ersten Zahl |

Bis 1.0.0 gilt JSSDB als Vorabversion.

## Was wir zusagen

- **Vorwärts geht es immer direkt.** Jede Version öffnet Datenbanken, Projekte und Sicherungen von jeder früheren Version, zurück bis zur ersten weitergegebenen vom 31. Dezember 2026. Du musst keine Version dazwischen installieren und nichts umwandeln.
- **Alles Gespeicherte bleibt:** Tabellen, Planwerte, Nutzer, Rechte und Protokoll.
- **Nichts wird falsch gelesen.** Kann ein älteres Programm ein neueres Format nicht lesen, lehnt es die Datenbank ab und ändert nichts.
- **Ein neues Format ist angekündigt.** Es kommt nie in einer Version, die nur Fehler behebt, und steht in der Liste der Änderungen ganz oben.
- **Der alte Stand bleibt erhalten.** Ändert sich das Format, liegt die Datenbank von vorher im Ordner `datenbank/format-NUMMER`, und das Linux-Paket sichert vor jedem Update jedes Projekt.

## Der Weg zurück

Auf dem Server geht er mit `jssdb-server zurueck`, um genau eine Version. Hat sich das Format nicht geändert, bleiben alle Eingaben. Sonst sagt der Befehl das, und mit `--mit-daten` bekommst du den Stand von vor dem Update. Was seitdem eingegeben wurde, fehlt dann dort und liegt in einem Ordner daneben. Alle Schritte stehen unter [Betreiben](betreiben.md#als-dienst-auf-einem-linux-server).

Unter Windows beendest du JSSDB und installierst das Setup der älteren Version. Bei einem neuen Format ersetzt du außerdem den Ordner `datenbank` durch `datenbank/format-NUMMER`. Heb den neueren Ordner auf.

## Wie das geprüft wird

Bei jeder Änderung am Programm baut GitHub beide Pakete und probiert sie aus:

- **Linux:** Update von der ersten und von der vorigen Version auf Ubuntu 24.04 und von der ersten auf AlmaLinux 8. Danach müssen Bericht, Planwerte und Nutzer stimmen. Auch der Weg zurück, ein Update, das nicht startet, und ein harter Abbruch gehören dazu.
- **Windows:** dasselbe Update mit dem Setup, mit einer Datenbank der ersten Version und mit dem Setup der vorigen.

Solange noch keine Version veröffentlicht ist, steht unter Linux ein Stand vom 1. Januar 2027 für die vorige, unter Windows das neue Setup selbst.

## Was nicht zugesagt ist

- Eine ältere Version kann Daten einer neueren lesen. Oft geht es, aber verlass dich nicht darauf.
- PC und Server dürfen verschiedene Versionen haben. Erprobt ist nur dieselbe. Aktualisiere beide zusammen, den Server zuerst.
- Wie lange eine Version noch Korrekturen bekommt. Zurzeit gibt es sie nur mit der jeweils neuesten.

Mach trotz allem vor jedem Update eine [Sicherung](betreiben.md#sichern-und-wiederherstellen), und bewahre Originaldaten außerhalb von JSSDB auf.

## Ist die Datei echt?

Zu jeder Version gehören diese Dateien:

| Datei | Wofür |
|---|---|
| `jssdb-server-VERSION-linux-x86_64.tar.gz` | Paket für Linux-Server |
| `JSSDB-Setup-VERSION.zip` | Setup für Windows |
| `SHA256SUMS` | Prüfsummen aller Dateien |
| `….cdx.json` | Liste aller enthaltenen Bibliotheken im Format CycloneDX, für Programme, die bekannte Lücken suchen |

Die Prüfsumme zeigt, ob die Datei unbeschädigt angekommen ist. Unter Linux, im Ordner mit den Dateien:

```sh
sha256sum -c --ignore-missing SHA256SUMS
```

Unter Windows vergleichst du die Ausgabe von `Get-FileHash JSSDB-Setup-0.2.0.zip` in der PowerShell mit der Zeile in `SHA256SUMS`.

Signiert sind die Dateien noch nicht. Windows warnt deshalb beim Start des Setups vor einem unbekannten Herausgeber.
