# Einen Piloten starten

Die Prüfliste für den ersten Betrieb mit echten Daten in einer Firma, von der Auswahl bis zur Entscheidung, ob es weitergeht. Ein Pilot heißt: ein Projekt, ein abgegrenzter Kreis von Nutzern, und das bisherige Verfahren läuft nebenher.

## 1. Was sich eignet

- [ ] **Ein Thema mit klarem Ende,** etwa die Absatzplanung eines Jahres. Bis 200 Nutzer und einige Millionen Zeilen sind [gemessen](../platform.md#how-many-people-it-serves).
- [ ] **Keine Personaldaten** im Pilot. JSSDB kann die [Daten einer Person](betreiben.md#daten-einer-person) zwar finden und löschen, [erreicht dabei aber nicht alles](betreiben.md#was-das-löschen-nicht-erreicht). Auch die Namen der Nutzer stehen in Protokoll und Planungen, und jede Anmeldung wird aufgeschrieben: Kläre das mit dem Datenschutz.
- [ ] **Ein Ausfall von einer Stunde ist erträglich.** Einen zweiten Server, der von selbst übernimmt, gibt es nicht.
- [ ] **Die Originaldaten bleiben außerhalb von JSSDB,** und das bisherige Verfahren ist bis zum Ende des Piloten benutzbar.
- [ ] **Die Quellen sind erprobt.** SAP, Entra ID und ein Active Directory von Microsoft sind es noch nicht. Brauchst du sie, probiere zuerst nur diese Verbindung.

## 2. Wer zuständig ist

Trage Namen ein, keine Abteilungen:

| Aufgabe | Wer | Vertretung |
|---|---|---|
| Betreibt den Server und bekommt die Nachrichten | | |
| Ändert das Modell | | |
| Entscheidet im Notfall, welcher Stand gilt | | |
| Beantwortet Fragen der Nutzer | | |

## 3. Den Server vorbereiten

- [ ] **Ein eigener Linux-Server** im Firmennetz oder VPN, nie offen im Internet, mit 4 Kernen und 16 GB Speicher. Platz: mindestens das Dreifache der Daten.
- [ ] **JSSDB ist als Dienst installiert,** mit dem [Linux-Paket](betreiben.md#als-dienst-auf-einem-linux-server), und die [Prüfsumme](versionen.md#ist-die-datei-echt) stimmt.
- [ ] **Ein Zertifikat** für den Namen des Servers ist eingetragen, und im Kalender steht, wer es wann erneuert.
- [ ] **Sicherungen gehen auch auf einen zweiten Rechner.** Siehe [Sichern und wiederherstellen](betreiben.md#sichern-und-wiederherstellen).
- [ ] **Die Festplatten sind verschlüsselt,** auch die für Sicherungen. JSSDB verschlüsselt nur die Verbindung.
- [ ] **Nachrichten kommen an:** `jssdb-server app nachricht PROJEKT NAME --testen`.
- [ ] **Eine Überwachung auf einem anderen Rechner** fragt die Seite ab. Siehe [Ladeläufe überwachen](betreiben.md#ladeläufe-überwachen).

## 4. Zugang

- [ ] **Jeder hat ein eigenes Konto** oder kommt über das [Firmenkonto](betreiben.md#anmelden-mit-dem-firmenkonto). Die Rolle `alles` haben höchstens zwei oder drei Personen.
- [ ] **Jede Rolle ist ausprobiert:** Melde dich einmal als jemand mit dieser Rolle an, und sieh nach, was fehlen muss.
- [ ] **Ein lokales Notfallkonto** liegt versiegelt bereit, falls das Firmenkonto ausfällt.
- [ ] **Nur wenige können sich auf dem Server selbst anmelden.** Wer den Ordner des Projekts lesen kann, sieht alle Daten.

## 5. Vor dem ersten Arbeitstag

- [ ] **Die Zahlen stimmen:** Drei Summen aus dem bisherigen Verfahren sind in JSSDB gleich, und jemand aus der Fachabteilung hat das bestätigt.
- [ ] **Der Ernstfall ist geübt:** Jemand, der den Server nicht aufgesetzt hat, stellt ihn nach dem [Notfallhandbuch](notfall.md) auf einem anderen Rechner wieder her. Schreibt auf, wie lange es dauert.
- [ ] **Ein Alarm ist ausgelöst worden:** Halte den Dienst an, und warte, bis die Überwachung sich meldet.
- [ ] **Das Notfallblatt ist ausgefüllt** und liegt außerhalb des Servers. Die Vorlage steht im [Notfallhandbuch](notfall.md#das-notfallblatt).
- [ ] **Wer es gründlich will,** lässt vorher die [Prüfung für Dauerlauf und Stromausfall](../../packaging/linux/probe/ANLEITUNG.md) auf dem Server laufen.

## 6. Im Betrieb

| Wie oft | Was |
|---|---|
| Jeden Tag | Nachrichten lesen. Auf der Seite **Ladeläufe** nachsehen, ob alle Daten frisch sind |
| Jede Woche | Nachsehen, ob die Sicherungen auf dem zweiten Rechner von heute sind. Eine Summe mit dem bisherigen Verfahren vergleichen |
| Jeden Monat | Eine Sicherung zur Probe wiederherstellen. Updates für das Betriebssystem einspielen. Nutzer entfernen, die gegangen sind |
| Bei jedem Problem | Aufschreiben: wann, was, wie lange, was half |

Spiele eine neue Version von JSSDB nicht am Tag vor einer Abgabe ein, und lies vorher in der [Liste der Änderungen](../../CHANGELOG.md), was **Vor dem Update** zu tun ist.

## 7. Wann der Pilot bestanden ist

Legt das fest, bevor ihr beginnt. Ein Vorschlag:

- mindestens vier Wochen Betrieb, darunter ein Monatsabschluss oder eine volle Planungsrunde
- keine falsche Zahl und keine verlorene Eingabe
- höchstens ein ungeplanter Ausfall, und der war in einer Stunde behoben
- das Wiederherstellen wurde in dieser Zeit noch einmal geübt
- die Nutzer wollen nicht zum alten Verfahren zurück

**Brich ab,** wenn eine Zahl falsch ist und die Ursache nach zwei Tagen nicht gefunden ist. Melde falsche Zahlen und verlorene Eingaben immer, auch wenn sie sich nicht wiederholen lassen. Sicherheitslücken meldest du [vertraulich](../../SECURITY.md).

Für den Betrieb in der ganzen Firma fehlt danach noch ein Angriffstest durch eine fremde Firma.
