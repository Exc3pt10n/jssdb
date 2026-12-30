# Platform

`jssdb app` turns text files into a data model with reports. It is a layer on top of the database (crate `jssdb-platform`); the database does not depend on it. The format, its messages and its commands are German, because the people who model are.

State: first stage, on one computer, from CSV files to reports in the terminal. Users, rights and operation on a server are missing.

## First steps

```
jssdb app vorschlag  verkauf Absatz.csv     propose a model and create the project folder
jssdb app pruefen    verkauf                check all files, without data
jssdb app vorschau   verkauf                show what a run would change
jssdb app ausfuehren verkauf                load new deliveries, compute the tables
jssdb app bericht    verkauf absatz_bericht show a report
```

`vorschlag` guesses types, `Merkmale`, `Kennzahlen` and the key from the values of one file. It prints what cannot be known from them as questions, for a person to answer before data is loaded. It never overwrites a file. Run it again with another file and the same project to add tables; `Merkmale` with the same name and type are shared.

An assistant works in the same loop: change files, `pruefen`, `vorschau`, then `ausfuehren`. Errors name file and line, suggest the name that was probably meant, and come all at once. They go to stderr, and the exit code is 1.

## Files

Every file is called like the thing it describes. Names consist of lower-case ASCII letters, digits and `_`.

| Folder | Contains |
|---|---|
| `merkmale/` | What values are told apart by (product, month), described once for all tables |
| `tabellen/` | Stored tables |
| `umrechnungen/` | One `SELECT` per table that fills it |
| `sichten/` | Tables one below the other, for reports. Stores nothing |
| `berichte/` | Rows, columns and sums |
| `planungen/` | What can be planned |
| `daten/`, `datenbank/` | Deliveries and the database. Kept out of Git by the `.gitignore` that `vorschlag` writes |

Types are `text`, `ganzzahl`, `gleitkomma`, `dezimal(15,2)`, `datum`, `zeitpunkt` and `ja_nein`.

```yaml
# merkmale/produkt.yaml
merkmal: produkt
typ: text
bezeichnung: "Produkt"
```

```yaml
# tabellen/absatz_roh.yaml: every delivery as it came
tabelle: absatz_roh
art: rohdaten
datei: daten/absatz.csv
trennzeichen: ";"            # default ","
dezimalzeichen: ","          # default "."
datumsformat: TT.MM.JJJJ     # default JJJJ-MM-TT; also TT/MM/JJJJ, MM/TT/JJJJ
zeichensatz: windows-1252    # default utf-8
felder:
  datum: datum
  produkt: {typ: text, spalte: "Produkt-Nr"}   # spalte: heading in the file
  menge: ganzzahl
```

```yaml
# tabellen/absatz.yaml: one row per key
tabelle: absatz
art: bestand
schluessel: [produkt, monat]
felder: []                   # more Merkmale, which depend on the key
kennzahlen:
  menge: {typ: ganzzahl, aktualisieren: addieren, einheit: "Stück"}   # default ueberschreiben
aus: umrechnungen/absatz.sql
```

The third kind, `art: bewegungen`, has `merkmale` instead of `schluessel` and `felder`, and keeps all rows.

```sql
-- umrechnungen/absatz.sql: yields exactly the columns of the table, in any order
SELECT produkt, EXTRACT(YEAR FROM datum) * 100 + EXTRACT(MONTH FROM datum) AS monat, SUM(menge) AS menge
FROM absatz_roh GROUP BY 1, 2
```

```yaml
# sichten/absatz_sicht.yaml
sicht: absatz_sicht
vereint: [absatz]            # several tables; columns that one lacks are empty
```

```yaml
# berichte/absatz_bericht.yaml
bericht: absatz_bericht
sicht: absatz_sicht
zeilen: [produkt]
spalten: monat               # optional, one Merkmal
kennzahlen: [menge]
```

```yaml
# planungen/absatzplanung.yaml
planung: absatzplanung
basis: absatz_sicht
merkmale: [produkt, monat]
kennzahl: menge
versionen: [plan, forecast]  # 'ist' always exists and cannot be written
```

YAML is read strictly: no anchors, tags or duplicate keys, and every scalar is text, so `nein` stays `nein`.

## What a run does

1. **Deliveries.** If the file of a `rohdaten` table is not in the database yet (told by a checksum), all its rows are appended, with the delivery number in `ladung` and the checksum in `pruefsumme`. Columns that the model does not know are ignored; a missing one is an error. A value that does not fit its type stops the run and names the line.
2. **Tables.** Every table with an `umrechnung` is computed anew, in the order in which they read each other. If it reads `rohdaten`, its query runs once per delivery, oldest first, and sees only that delivery. A `bestand` merges the results by key: a new value replaces the old one or is added to it. Two different values for one key in the same delivery are an error, because there the order means nothing.
3. **Plannings** get a table `<name>_journal` for entries. A run never changes what is in it.

Everything is computed before anything is stored. Storing goes table by table, so an interruption can leave some tables new and some old; the next run repairs that.

A new column can be added to `rohdaten` later; old deliveries have no value there, unless the file still is the current one. Removing or changing a column is refused while old deliveries exist only in the database.

## Limits

- Tables are always computed in full. One million rows take about 3 seconds on a 4-core cloud machine, plus 3 seconds to load the file.
- An `umrechnung` reads at most one `rohdaten` table. To join two, give each its own table first.
- Deliveries are CSV files, one path per table. All rows pass through memory.
- A database is used by one command at a time, and not while `jssdb serve` has it open.
- `einheit` is not shown yet.
