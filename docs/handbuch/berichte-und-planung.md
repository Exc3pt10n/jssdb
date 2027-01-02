# Berichte und Planung

Für alle, die Zahlen ansehen und planen. Du brauchst nur einen Browser und die Adresse, unter der JSSDB bei euch läuft. Zum Ausprobieren auf dem eigenen Rechner lädst du einmal das [Beispiel](README.md#das-beispiel) und startest es:

```console
$ jssdb app ausfuehren JSSDB-Beispiel
auftraege: 1313 Zeilen (neu), neu berechnet
Gespeichert.
```

```console
$ jssdb app starten JSSDB-Beispiel
Läuft auf http://127.0.0.1:4080 bis Strg+C
```

Das Fenster bleibt offen, solange du die Seite benutzt. Die Adresse öffnest du im Browser.

## Anmelden

Verlangt die Seite Name und Passwort, bekommst du beides von der Person, die JSSDB bei euch betreibt. Ändere das Passwort nach dem ersten Anmelden, der Knopf **Passwort ändern** steht links unten. Nach fünf falschen Passwörtern musst du kurz warten, höchstens eine Minute. Nach zwölf Stunden meldest du dich neu an.

Du siehst nur, was deine Rolle erlaubt. Auch Summen enthalten nur deine Zeilen. Deshalb kann eine Kollegin im selben Bericht andere Zahlen sehen als du.

## Die Übersicht

![Übersicht mit einer Zahl, zwei Diagrammen und einer Tabelle](bilder/uebersicht.png)

- Der Titel einer Kachel öffnet ihren Bericht.
- Ein Klick auf einen Punkt, eine Säule oder einen Balken öffnet den Bericht, gefiltert auf diesen Wert. Mit der Zurück-Taste des Browsers nimmst du das zurück.
- Große Summen stehen in den Kacheln ohne Nachkommastellen, außer das Modell nennt für die Kennzahl `nachkommastellen`.

Die Seite holt neue Werte von selbst, wenn sich die Daten ändern. Filter und Eingaben bleiben dabei stehen.

## Ein Bericht

![Bericht mit geöffnetem Bereich zum Aufteilen, Filtern und Sortieren](bilder/bericht.png)

Unter **Aufteilen, filtern und sortieren** änderst du nur deine Ansicht, nie den Bericht für andere:

- **Aufteilen:** Jedes Merkmal steht in Zeilen, in Spalten oder wird nicht gezeigt. Zur Wahl steht, was der Bericht dafür vorsieht.
- **Filtern:** einzelne Werte ankreuzen, mit „alle außer angekreuzten“ stattdessen einige weglassen, `von` und `bis` eingeben, oder bei Monaten und Tagen einen Zeitraum wie „dieser Monat“ wählen, der jeden Monat mitwandert.
- **Sortieren:** nach einer Kennzahl, auf Wunsch nur die ersten zehn. Der Rest steht dann in der Zeile „Übrige“, die Gesamtsumme bleibt also richtig. Im Diagramm fehlt diese Zeile, sonst wären die anderen Balken kaum zu sehen.
- **Diagramm:** Linien, Säulen, Balken oder nur die Tabelle. Mehr als acht Reihen zeigt ein Diagramm nicht, sondern die größten und einen Hinweis.

Deine Auswahl steht in der Adresse. Du kannst sie als Lesezeichen speichern oder verschicken. Wer sie öffnet, sieht dieselbe Ansicht mit den eigenen Rechten. **Zurück zum Bericht wie im Modell** nimmt alles zurück.

### Eigene Ansichten

Brauchst du dieselbe Auswahl öfter, gib ihr oben einen Namen und klicke auf **Ansicht speichern**. Sie steht dann links im Menü unter **Meine Ansichten**, und nur du siehst sie. Das geht bei Berichten und bei Übersichten.

Gespeichert wird die Auswahl, nicht die Zahlen: Beim Öffnen siehst du immer die neuesten. Änderst du danach etwas, kannst du die Ansicht unter demselben Namen überschreiben oder unter einem anderen eine zweite anlegen. **Ansicht löschen** entfernt sie aus dem Menü, am Bericht ändert das nichts.

### Ampeln

In manchen Berichten steht vor einer Zahl ein Zeichen: ein grüner Kreis, ein gelbes Dreieck oder eine rote Raute. Welche Grenzen gelten, steht unter der Tabelle. Sie sind im Modell festgelegt und für alle gleich.

### Belege zu einer Zahl

Steht unter der Tabelle „Ein Klick auf eine Zahl zeigt ihre Belege“, dann öffnet ein Klick die einzelnen Zeilen, aus denen die Zahl entstanden ist, mit ihrer Summe zum Vergleich. Mit der Tastatur gehst du mit den Pfeiltasten zur Zahl und drückst Enter. Die Seite zeigt die ersten 500 Belege, die Dateien enthalten bis zu 100.000. Planwerte, Abweichungen und laufende Summen haben keine Belege.

### Dateien, Stichtag und Zeichen

**Als Excel-Datei** und **Als CSV-Datei** speichern, was du siehst. Die Dateien enthalten die genauen Werte, die Seite rundet.

Manche Berichte lassen dich oben einen **Stichtag** wählen und zeigen dann den Stand dieses Tages.

| Du siehst | Das heißt |
|---|---|
| `(leer)` | Der Wert fehlt in den Daten |
| `(nicht zugeordnet)` | Der Wert steht in keinem Knoten der Hierarchie oder keiner Zeile der Struktur |
| `*` | Hier käme eine Summe aus verschiedenen Einheiten heraus, etwa Euro und Dollar |
| `Übrige (12)` | Zwölf weitere Werte, die nicht einzeln gezeigt werden |

## Planen

![Planung mit den Monaten 2027 in den Spalten](bilder/planung.png)

Im Feld steht der Plan, darunter der Ist-Wert. Jede Eingabe ist gespeichert, sobald du das Feld verlässt, und alle Summen sind sofort neu.

- **Summen eingeben:** Auch eine Summe lässt sich ändern. JSSDB verteilt sie auf die Werte darunter, wie der bisherige Plan. Gibt es noch keinen, nimmt es das Ist. Die Meldung sagt, wonach verteilt wurde. Fehlen dort Monate, fragt JSSDB vor dem Speichern, siehe [unten](#wenn-monate-fehlen).
- **Rückgängig** nimmt deine letzte Eingabe zurück, eine verteilte Summe als Ganzes.
- **Entwurf:** Setz das Häkchen, dann siehst nur du deine Änderungen, bis du sie veröffentlichst oder verwirfst.
- **Zeile hinzufügen** nimmt etwas auf, das noch keine Werte hat.
- **Kommentieren:** Klick auf einen Wert und schreib unter die Tabelle. Alle, die den Wert sehen, sehen auch den Kommentar. Er lässt sich nicht löschen.
- **Funktionen**, falls es welche gibt, rechnen Werte für dich aus, etwa „Vorjahr plus 5 Prozent“.
- **Excel:** Speichere die Planung als Excel-Datei, ändere dort die Werte und lies sie mit **Excel-Datei einlesen** wieder ein. Du siehst zuerst, welche Werte sich ändern. Erst wenn du zustimmst, werden sie übernommen, alle in einem Schritt. Hat inzwischen jemand anderes einen dieser Werte geändert, bleibt dessen Wert, außer du kreuzt deinen an.
- **Szenario:** eine Version, die auf einer anderen aufbaut und nur die Abweichungen enthält. Ändert sich der Plan darunter, ändert sich das Szenario mit.

Hat jemand anderes denselben Wert inzwischen geändert, wird deine Eingabe abgelehnt, und du siehst den neuen Wert. Es geht also nichts verloren.

### Prognose

Hat eine Planung den Knopf **Prognose**, schlägt JSSDB Werte aus dem bisherigen Verlauf vor:

- **Wie gut passt sie?** JSSDB probiert mehrere Verfahren an Monaten aus, die schon bekannt sind, und zeigt den Fehler neben dem des Vorjahreswerts. Ein Verfahren, das den Vorjahreswert nicht schlägt, wird nicht genommen.
- **Wie sicher ist sie?** Ein Klick auf eine Zeile zeigt ihren Verlauf. Zwischen der unteren und der oberen Grenze liegen etwa 80 von 100 Werten. Bei weniger als anderthalb Jahren Ist-Werten gibt es noch keinen Test und keine Grenzen.
- **Welche Monate zählen?** Ein angefangener Monat zählt nicht mit, auch wenn eine Lieferung mitten im Monat endet. Das steht dann dabei. Oben wählst du einen anderen letzten Monat, wenn du es besser weißt.
- **In die Planung übernehmen** füllt die offenen Monate. Danach änderst du einzelne Werte wie immer, oder nimmst mit **Rückgängig** alles zurück. Was vorher in diesen Monaten stand, wird ersetzt. Mit einem **Entwurf** sehen es andere erst, wenn du veröffentlichst.

Darunter stehen **auffällige Ist-Werte**: Werte, die weit von dem abweichen, was in dieser Zeit und in anderen Jahren üblich war. Das kann ein Fehler in den Daten sein oder ein großer Auftrag. JSSDB ändert daran nichts. Die Prognose erwartet so einen Ausschlag aber nicht im nächsten Jahr noch einmal.

Eine Prognose setzt den bisherigen Verlauf fort. Von einem neuen Kunden oder einer Preiserhöhung weiß sie nichts.

### Wenn Monate fehlen

Im Januar gibt es vom neuen Jahr erst einen Monat Ist-Werte. Eine Jahressumme soll nicht dort landen. JSSDB sagt deshalb, was fehlt, und du wählst, wonach verteilt wird:

![Frage vor dem Speichern: wie das Ist, wie das Ist im Vorjahr oder gleichmäßig](bilder/verteilen.png)

Vorgeschlagen wird das Vorjahr, wenn es alle Monate abdeckt, sonst gleichmäßig. **Abbrechen** lässt alles, wie es war. Die Summe stimmt immer genau, und gesperrte Monate bleiben unverändert.

### Sperren und freigeben

Gesperrte Monate und Versionen nehmen keine Eingaben an. Ob du sperren darfst, regelt deine Rolle.

Ist für eine Planung eine Freigabe vorgesehen, reichst du sie mit **Zur Freigabe einreichen** ein. Danach kann sie niemand mehr ändern. Wer freigeben darf, gibt sie frei oder mit einer Bemerkung zurück. Einreichen kann nur, wer die ganze Planung ändern darf.

## Grenzen

- Eine Planung zeigt höchstens 2.000 Zeilen und 200 Spalten.
- Eine lange Tabelle zeigt die ersten 1.000 Zeilen. In der Excel-Datei stehen alle.
- Fehlende Monate erkennt JSSDB nur, wenn das Modell sagt, welche Monate geplant werden. Sonst geht eine Summe nur an die Monate, die schon Werte haben.

## Wenn etwas nicht geht

| Problem | Lösung |
|---|---|
| Ein Bericht fehlt im Menü | Deine Rolle erlaubt ihn nicht. Frag die Person, die JSSDB betreibt |
| Eine gespeicherte Ansicht meldet einen Fehler | Der Bericht wurde geändert und kennt etwas aus deiner Auswahl nicht mehr. Öffne den Bericht wie im Modell, wähle neu und lösche die alte Ansicht |
| Ein Feld lässt sich nicht ändern | Der Monat ist gesperrt oder liegt außerhalb des Zeitraums, für den geplant wird, oder du darfst ihn nur ansehen |
| Die Zahlen sind alt | Links steht, wann zuletzt geladen wurde und ob es geklappt hat |
| Die Seite meldet, dass sie nicht erreichbar ist | Eingaben mit Bestätigung sind gespeichert. Lade die Seite neu, sobald JSSDB wieder läuft |
