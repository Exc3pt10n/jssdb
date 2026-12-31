# Anmeldung mit Microsoft Entra ID einrichten

So melden sich Leute mit ihrem Microsoft-Konto der Firma an der [Plattform](platform.md#signing-in-with-the-account-of-the-company) an. Du brauchst dafür in Entra mindestens die Rolle „Cloudanwendungsadministrator" und die Adresse, unter der die Plattform im Browser geöffnet wird, hier `https://jssdb.firma.de`.

**Noch nicht mit Entra ausprobiert.** Geprüft ist derselbe Ablauf mit Keycloak, einem anderen Anbieter. Die Schritte hier folgen der Dokumentation von Microsoft, Stand Dezember 2026. Namen von Menüs können abweichen.

## In Entra

Alles im [Entra Admin Center](https://entra.microsoft.com) unter **Entra ID**.

1. **App-Registrierungen, Neue Registrierung.** Name: `JSSDB`. Kontotypen: nur Konten in diesem Organisationsverzeichnis. Umleitungs-URI: Plattform **Web**, `https://jssdb.firma.de/anmeldung/zurueck`.
2. **Übersicht der Anwendung:** Notiere die *Anwendungs-ID (Client)* und die *Verzeichnis-ID (Mandant)*.
3. **Zertifikate & Geheimnisse, Neuer geheimer Clientschlüssel.** Kopiere den *Wert* gleich, nicht die Geheimnis-ID. Trage dir den Ablauf in den Kalender ein: Danach kann sich niemand mehr mit dem Firmenkonto anmelden, bis ein neues Geheimnis eingetragen ist.
4. **App-Rollen, App-Rolle erstellen.** Lege für jede Gruppe von Rechten eine an. Zulässige Membertypen: Benutzer/Gruppen. Wert: ein Wort ohne Leerzeichen, etwa `Vertrieb` oder `Leitung`. Dieser Wert steht später in der Datei der Plattform.
5. **Enterprise-Apps, JSSDB, Benutzer und Gruppen, Benutzer hinzufügen.** Weise den Rollen Gruppen oder einzelne Leute zu. Für Gruppen braucht der Mandant eine Lizenz ab Entra ID P1. Es zählt nur, wer direkt in der Gruppe ist, nicht wer in einer Gruppe darin ist.
6. **Enterprise-Apps, JSSDB, Eigenschaften:** „Zuweisung erforderlich" auf Ja. Dann lässt schon Microsoft nur zugewiesene Leute durch.

## Auf dem Server

Am einfachsten fragt dich `jssdb app anmeldung verkauf --einrichten` nach allem, nachdem der lokale Administrator von unten angelegt ist. Von Hand legst du im Projekt die Datei `zugang/anmeldung.yaml` an:

```
art: entra
mandant: 11111111-2222-3333-4444-555555555555     # Verzeichnis-ID
anwendung: 66666666-7777-8888-9999-000000000000   # Anwendungs-ID
seite: https://jssdb.firma.de
gruppen:                                          # Wert der App-Rolle: Rollen der Plattform
  Vertrieb: [vertrieb_nord]
  Leitung: [alles]
```

Dann, unter dem Konto, mit dem die Plattform läuft:

```
jssdb app nutzer    verkauf notfall --rollen alles   lokaler Administrator, falls Microsoft nicht antwortet
jssdb app anmeldung verkauf --geheimnis              fragt nach dem Wert aus Schritt 3, prüft und speichert ihn
```

Der Server muss `login.microsoftonline.com` über HTTPS erreichen. Führt der Weg ins Internet über einen Proxy, steht dessen Adresse in der Umgebungsvariable `HTTPS_PROXY` des Dienstes. Nach dem nächsten Laden der Seite steht über Name und Passwort der Knopf „Mit Microsoft anmelden".

## Was du wissen solltest

- **Namen.** Hier heißen die Leute wie in Entra, etwa `anna@firma.de`. So müssen sie auch in Tabellen mit der Spalte `nutzer` stehen. Gäste, deren Name andere Zeichen als Buchstaben, Ziffern und `. - _ @` enthält, werden abgelehnt.
- **Wer die Firma verlässt:** Die Plattform fragt alle 15 Minuten (`pruefung_minuten`) bei Microsoft nach. Lehnt Microsoft ab, endet die Sitzung, und geänderte App-Rollen gelten ab dann. Wenn es schnell gehen muss: Konto sperren und beim Benutzer **Sitzungen widerrufen** wählen. Ein neues Passwort allein beendet offene Sitzungen meist nicht.
- **Abmelden** gilt nur für die Plattform. Danach fragt Microsoft beim nächsten Anmelden in diesem Fenster wieder nach dem Passwort.
- **Ohne App-Rollen** geht es auch: `gruppen_feld: groups` in der Datei, in Entra unter **Tokenkonfiguration** den Gruppenanspruch für das ID-Token hinzufügen, und unter `gruppen` stehen dann die Objekt-IDs der Gruppen. Wer in mehr als 200 Gruppen ist, wird dabei abgelehnt, weil Microsoft sie dann nicht mitschickt.

## Wenn es nicht klappt

`jssdb app anmeldung verkauf` zeigt, ob Microsoft antwortet und das Geheimnis annimmt. Weitere Gründe stehen im Protokoll des Dienstes in Zeilen mit `Firmenanmeldung:`, mit der Meldung von Microsoft (`AADSTS…`).

| Meldung | Grund |
|---|---|
| `AADSTS50011` bei Microsoft | Die Umleitungs-URI in Entra ist nicht genau `seite` und dahinter `/anmeldung/zurueck` |
| `AADSTS7000215` oder `AADSTS7000222` | Falsches oder abgelaufenes Geheimnis |
| „keine deiner Gruppen hat hier Rechte" | Keine App-Rolle zugewiesen, oder ihr Wert fehlt unter `gruppen` |
| „öffne die Plattform unter …" | Sie wurde unter einer anderen Adresse geöffnet als `seite` |

Quellen: [App-Rollen](https://learn.microsoft.com/de-de/entra/identity-platform/howto-add-app-roles-in-apps), [Gruppen in Token](https://learn.microsoft.com/en-us/security/zero-trust/develop/configure-tokens-group-claims-app-roles), [wann Aktualisierungstoken enden](https://learn.microsoft.com/en-us/entra/identity-platform/refresh-tokens).
