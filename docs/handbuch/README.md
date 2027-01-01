# Handbuch

JSSDB macht aus Dateien und Datenbanken Berichte, Dashboards und Planungen im Browser. Das Handbuch hat acht Teile. Lies den, der zu dir passt:

| Du willst ... | Teil |
|---|---|
| Berichte ansehen, filtern und Werte planen | [Berichte und Planung](berichte-und-planung.md) |
| Daten laden, Berichte und Dashboards bauen, mit AICA als Helfer | [Bauen mit AICA](bauen-mit-aica.md) |
| Mit eigenen Dateien, Datenbanken oder Datenströmen anfangen | [Ein eigenes Projekt beginnen](eigenes-projekt.md) |
| JSSDB für andere bereitstellen und am Laufen halten | [Betreiben](betreiben.md) |
| Auf dem eigenen PC weiterbauen, während andere auf dem Server arbeiten | [Auf dem PC entwickeln, auf dem Server arbeiten](pc-und-server.md) |
| Wissen, was eine neue Version ändert und was bei einem Update sicher ist | [Versionen und Updates](versionen.md) |
| JSSDB zum ersten Mal mit echten Daten in einer Firma einsetzen | [Einen Piloten starten](pilot.md) |
| Den Server nach einem Ausfall oder Schaden wieder zum Laufen bringen | [Notfallhandbuch](notfall.md) |

Jede Einzelheit des Formats steht auf Englisch in der [Referenz](../platform.md).

## Das Beispiel

Alle Teile außer dem über eigene Projekte benutzen dasselbe Beispiel: eine erfundene Kaffeerösterei mit Aufträgen, Artikeln, Kunden und Kosten. Kopiere dafür den Ordner [`packaging/windows/beispiel`](../../packaging/windows/beispiel) und nenne ihn `JSSDB-Beispiel`. Der Installer für Windows soll das selbst tun.

Die Befehle gibst du in einem Terminal ein, und zwar in dem Ordner, in dem `JSSDB-Beispiel` liegt.

## Installieren

Einen öffentlichen Download gibt es noch nicht. Für Windows lässt sich ein [Installer](../windows-installer.md) bauen, der keine Administratorrechte braucht. Er ist auf einem Windows-PC erprobt: installieren, dann das Beispiel mit AICA laden und als Bericht zeigen. Für Linux-Server lässt sich ein [Paket](betreiben.md#als-dienst-auf-einem-linux-server) bauen, für die Entwicklung unter Linux [baust du das Programm](../../README.md#build-and-run) selbst. Danach muss `jssdb version` in einem neuen Terminal die Version nennen.

## Wörter

| Wort | Bedeutung | Im Beispiel |
|---|---|---|
| Projekt | ein Ordner mit Modell, Daten und Datenbank | `JSSDB-Beispiel` |
| Modell | Textdateien, die beschreiben, was geladen und gezeigt wird | `berichte/`, `tabellen/` |
| Merkmal | wonach man Werte unterscheidet | Region, Monat, Kunde |
| Kennzahl | was man summiert oder berechnet | Umsatz, Menge |
| Stammdaten | was zu einem Merkmal bekannt ist | Name und Region eines Kunden |
| Rohdaten | jede Lieferung, wie sie kam | `Auftraege_2026.csv` |
| Lauf | lädt neue Lieferungen und berechnet die Tabellen | täglich um 6:30 Uhr |

## Stand

JSSDB ist eine Vorabversion und lief noch in keiner Firma. Bewahre von Daten, die du brauchst, immer das Original auf. Wie viele Daten gehen, steht unter [Viele Daten](betreiben.md#viele-daten).
