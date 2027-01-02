# Platform

`jssdb app` turns text files into a data model with reports. It is a layer on top of the database (crate `jssdb-platform`); the database does not depend on it. The format, its messages and its commands are German, because the people who model are.

This is the reference. The [Handbuch](handbuch/README.md) (German) shows the way step by step, with an example.

State: from CSV, Excel and Parquet files, also [from S3 and Azure](#files-from-the-cloud), [databases](#databases-as-sources), [REST services](rest.md), [streams](streams.md) and [SAP](sap.md) to reports, dashboards and planning forms. It can serve other computers, encrypted and with users and rights, and ships models to a server from Git. It has not run in a company yet; see [known limitations](known-limitations.md).

## First steps

```
jssdb app vorschlag  verkauf Absatz.csv     (or Excel, Parquet) propose a model and create the project folder
jssdb app anleitung  verkauf                write or renew the guide for AI assistants
jssdb app mcp        verkauf                read access for AI assistants, which start it themselves
jssdb app pruefen    verkauf                check all files, without data
jssdb app katalog    verkauf                show what the model has already
jssdb app suche      verkauf Umsatz Region  show what of it is there, and how to extend the model by the rest
jssdb app verwendung verkauf absatz.menge   show what depends on a part or column of it
jssdb app vorschau   verkauf                show what a run would change
jssdb app ausfuehren verkauf                load new deliveries, compute the tables
jssdb app bericht    verkauf absatz_bericht show a report
jssdb app nutzer     verkauf anna --rollen vertrieb   let somebody sign in, with a new password
jssdb app starten    verkauf                reports and planning in the browser, until Ctrl+C
```

`vorschlag` guesses types, `Merkmale`, `Kennzahlen` and the key from the values of one file. It prints what cannot be known from them as questions, for a person to answer before data is loaded. Run it again with another file and the same project to add tables, or to [extend those that are there](#new-files-for-a-model-that-is-there); `Merkmale` with the same name and type are shared.

A planning is not created unless you ask for it with `--mit-planung`. Without, `vorschlag` shows the file that would be needed. If a file has one quantity and the price of one piece, but no amount, the table also gets their product as the `Kennzahl` `betrag`, and `vorschlag` asks whether it is right.

Codes that differ only in capitals, such as `85123A` and `85123a`, are counted and asked about, because reports show them apart.

It also looks for columns that mean the same under another name, such as `Kunde` in the orders and `Kunden-Nr` in the file of the customers, by comparing the values with those in the files of the project. If at least three values and nine tenths of the smaller set are equal and the names are similar, the column gets the name of the `Merkmal`, and `vorschlag` says so. If only the values or only the names speak for it, or two columns match the same `Merkmal`, it asks and says what to change. Not compared are `Kennzahlen`, dates, tables from databases (there only similar names lead to a question) and files with more than 100 MB altogether.

`vorschlag` also looks for how rows hold and belong together. It goes by the values, whatever the columns are called, and asks where they could agree by chance:

- **Validity.** Two date columns become `gilt` (see "Rows that hold for a time") if no row ends before it begins and one of these is true: some end is like 9999-12-31, both names say `gültig` or `valid`, or there are no amounts and the same thing comes again after it has ended. Otherwise a beginning and an end only lead to a question, because projects and orders have them too but still count afterwards. Whether each file is complete is always asked.
- **Trees.** A column whose values mostly stand in another column too names what is above it, such as a group above a group. It becomes a hierarchy from a table, and the report shows sums on all levels. If something is below several others, as in a list of parts, no tree is possible and `vorschlag` says so.
- **Relations between types.** In a table such as `type, object, relation, type, object`, each type becomes a `merkmal`, and a view follows the longest chain, for example from plant over hall and machine to team, and counts each thing once. A relation stored in both directions is taken once. `vorschlag` names other relations between the same two types, which the view does not follow, and things that nothing leads to from the first type, because the view does not count them. If no heading says that there are types, it only asks: country and town of a journey look the same.

Files from SAP HR are recognized by their headings: `HRP1000` (objects), `HRP1001` (how they belong together), `HRPAD31` (levels of qualifications) and `PA0002` (persons). If several of them lie in one folder, one command makes a model for all of them: names for units, positions, jobs and qualifications, the tree of units, a view from the unit over position and job to the person, reports with a key date, and, if the relations 031 and 032 are there, required against existing qualifications as a dashboard. A position inherits what its job requires; if both require the same qualification, the level at the position counts, even a lower one. It takes plan version `01`, status `1` and German names, and says so if there are others. Relations may be there in one or both directions, and codes may have lost the zeros in front. Other tables with `BEGDA` and `ENDDA` get readable names for the fields it knows. None of this was tried with a real system yet.

Months in text, such as `02.2027` or `2027-02`, become numbers like 202702 under the name `monat`, as those side by side do. At the end `vorschlag` names up to ten other files with data in the same folder that no table reads yet.

An assistant works in the same loop: change files, `pruefen`, `vorschau`, then `ausfuehren`. Errors name file and line, suggest the name that was probably meant, and come all at once. They go to stderr, and the exit code is 1. A line that begins with `Hinweis:` is no error: the model works, but a chart in it would be hard to read, or a name may mean something else than you think.

`vorschlag` also writes a guide for assistants to `.agents/skills`: the steps, the format with examples, and what to ask before doing. It has two parts, `jssdb-modell` for loading, reports and dashboards, and `jssdb-planung` for planning, roles and servers, because AICA loads at most 16,000 characters at once. Beside the first, `quellen.md` tells about databases as sources, `bereiche.md` about areas, `stichtage.md` tells about relations and key dates, `strukturen.md` about lines of your own, and `testdaten.md` about [test data](#test-data-from-a-server). [AICA](https://github.com/Exc3pt10n/ai-code-assistant) finds both by itself and asks once for each whether it may be used. After an update of JSSDB, `jssdb app anleitung verkauf` replaces them with those of the new version. Rules of your own belong into another file, such as `AGENTS.md`.

## Finding what there is

Models grow by extending them. `jssdb app katalog` lists what a project has: each `Merkmal` and each `Kennzahl` with type, unit, how it is summed up and which tables have it, tables with what one row stands for and where they come from, views, reports, plannings.

`beschreibung` says what something means and what else people call it, in one sentence. A `Merkmal`, a table, a column of a table and a report can have one. It changes no data.

`jssdb app suche verkauf Umsatz Region Versandart` begins with a wish instead. It compares the words with names, headings and `beschreibung` and answers in four parts:

- **What is there**, also under another name, such as a column of a file that a table calls differently.
- **What the model can be extended by**: columns that a delivered file has and the model does not read, or that go no further than the `rohdaten`. It names each file to change, step by step.
- **What is missing**, with names that sound similar.
- **On what a report can be built**: the view that has most of it, how it gets the rest, for example by one more table in `vereint` or by `stammdaten`, and reports that show some of it already.

Common other words lead to a name, too, such as `Einnahmen` to a figure called `erloes`. The answer says that it is called differently, because only people know whether both mean the same. The list of such words is short on purpose. For the words of your own company, write them into the `beschreibung` of the figure or `Merkmal`, such as `Auch Tonnage genannt`. A quarter or a weekday that is no `Merkmal` yet but follows from one comes with the file to write.

`vorschlag` and `pruefen` give the same help by themselves: a proposal asks whether a new name means a known figure or `Merkmal`, and an error about an unknown name suggests the one that means the same or how to compute the part of the time.

It changes nothing. Files above 20 MB are not searched. Assistants with [read access](#read-access-mcp) get the same without a look into the files.

`jssdb app verwendung verkauf NAME` shows what a part is built on and everything that follows from it, with file and line. `NAME` is anything that has a name, or a single column:

```
$ jssdb app verwendung verkauf bestellungen_roh.betrag
Spalte betrag in: Tabelle bestellungen_roh
Davon hängt ab:
  Tabelle bestellungen, nur umsatz: umrechnungen/bestellungen.sql:2
  Sicht shop, nur umsatz: sichten/shop.yaml:2 (über bestellungen)
  Bericht nach_region: berichte/nach_region.yaml:6 (über shop)
```

Queries are followed column by column. A column in a condition or in a join decides which rows there are, so everything that comes from the table depends on it. Roles that may see all reports (`alle`) are not listed. All three also work while the model has mistakes, and say so.

### New files for a model that is there

`vorschlag` first looks whether a file belongs to something that the model has:

| The file | What `vorschlag` does |
|---|---|
| fits a table of the kind `rohdaten`, with the same columns | says so and creates nothing: it is one more delivery |
| fits one and has more columns | adds them to it, to the table computed from it and to the query between them |
| has one row per value of a `Merkmal` that has no `stammdaten` | makes the new table its `stammdaten` |
| the same, but there are `stammdaten` already | adds the new columns to them, with a `LEFT JOIN` around their query |
| has figures and shares a `Merkmal` with a view | creates tables and asks whether they belong into that view, so that one report shows both |

It only adds lines to files and prints each of them under `Ergänzt:`. If the model would have mistakes afterwards, everything stays as it was, and a question says what to add by hand. That is also so for queries that sum up, because only a person knows how the new column goes along. A delivery in `daten/` is never replaced. `--name` with another name leads to a model of its own.

Numbers of things can look different in each file. If a column is called like a known `Merkmal` of the type `text` and holds its values, it is read as text too, even if they all look like numbers. If the zeros in front are missing, `1101` for `00001101`, the question names the `LPAD` that puts them there. Among several `Merkmale` with the same values, the one with `stammdaten` is meant.

Headings such as `Bezeichnung`, `Name` or `Kommentar` do not say what they belong to. They become `artikel_bezeichnung` in a table `artikel`, so nobody takes the names of two different things for the same. Such a column also tells that a table with one row per thing describes it: it becomes the `stammdaten` of its key, even if it has figures such as a weight.

**Names instead of numbers.** Files for people often say "Nordufer" where the model has the number of the landing stage. If the values of a column are those of the `text` of a `Merkmal` with `stammdaten`, the new query translates them into the key through that table, because reports connect by the key. A name that is missing there, or that several things have, is not translated. Its value becomes `unbekannt: Inselsteg`, which is no key of anything else. If keys are numbers it becomes -1, and the table keeps the name in a `Merkmal` of its own, which is part of the key where `steg` is. This `Merkmal` says `nennt: steg`, so reports show `-1 unbekannt: Inselsteg, Mole` instead of a bare -1. Older models lack that line; add it to `merkmale/steg_laut_datei.yaml`. So no row is lost or counted twice, and a rule of the table makes runs warn. The translation follows the names of today: once the `stammdaten` know a name, the next run finds it for the old rows, too. If they rename a thing, old files that say the old name are no longer translated and the run warns. If a name moves to another key, its old rows move along without a warning. Where names change, ask for files with the key. Names that differ from the only similar one in the `stammdaten` by case, spaces, signs or words behind them, such as a legal form, or in longer names by one letter that is missing or two that are swapped, are not taken for it: `vorschlag` lists the pairs and gives the `CASE` to paste for those that are right. Later files are not compared like this; their new spellings show up as unknown. If the file already has the key beside the name, nothing is translated. A list with one row per name that only describes them becomes the `stammdaten` of the name. For a new column in a known file `vorschlag` only gives the steps.

### Areas

One project can hold several subjects, such as sales and logistics, that share customers, plants and employees. Each subject can be an area, described in `bereiche/logistik.yaml`:

```yaml
bereich: logistik
bezeichnung: Logistik
beschreibung: Transporte und Lager   # optional
freigabe: [bestaende]                # what other areas may use, nothing without it
alle_minuten: 15                     # optional: loads only this area, see "Schedule"
```

Every other file of the model can say `bereich: logistik`. Without it a part is shared: everybody may use it. A project without areas stays as it is.

- **An area uses from another one only what that one releases.** `pruefen` refuses everything else and names both ways out, to release the part or to share it. A released table or `sicht` brings its `Merkmale` along, and a `Merkmal` its `stammdaten`. So an area can rebuild everything else without breaking others.
- **What is shared depends on no area.** The exception are shared roles, for people who work with several areas.
- **Rights:** in a role with `bereich`, `alle` means all reports or plannings of that area, also those to come.
- **Load times:** `jssdb app ausfuehren verkauf --bereich logistik` and the times in its file load the sources of the area and compute what follows from them, in other areas too. `gemeinsam` stands for all that is shared. Runs of the whole project still load everything.
- **Shipping:** `jssdb app ausliefern ... --bereich logistik` replaces only the files of this area on the server. The server checks the result as a whole first, so an area that no longer fits to the others is refused and nothing changes. Ship what is shared first, with `--bereich gemeinsam`; it includes `zeitplan.yaml`. To move a part from one area to another, ship both or everything.
- **New files:** `vorschlag --bereich logistik` puts tables, view, report and planning into the area. New `Merkmale` and the tables that describe them stay shared, so that others find them.

`katalog`, `verwendung` and `vorschau` name the area of each part, so whoever changes a table sees which subjects it concerns.

### What a change touches

After the rows, `jssdb app vorschau` tells how the model differs from that of the last run, and so does the preview of `jssdb app ausliefern`:

```
Geändert seit dem letzten Lauf:
  Tabelle bestellungen: neu gewicht_kg; anders berechnet umsatz
Davon betroffen, bitte ansehen:
  Tabelle monatswerte, nur umsatz: umrechnungen/monatswerte.sql:1
  Bericht nach_region: berichte/nach_region.yaml:6 (über shop)
```

Columns that are only new touch nothing that is there. A query is compared column by column if just its `SELECT` list changed. If something behind `FROM` changed, all its columns count as others. Loaded data and entered plan values stay: a run refuses a change that would lose deliveries which are only in the database, or entries of a planning. What is taken out of the model stays in the database.

### What is there twice

`pruefen` and `katalog` point out, as hints and not as errors:

- two tables of the kind `rohdaten` that read the same file or ask a database the same,
- two tables with the same key that say the same about it, unless one is computed from the other,
- a figure that two tables compute in different ways from the same `rohdaten`, such as with and without tax,
- one column that is a `Merkmal` here and another one there, and `Merkmale` with names such as `kunde` and `kunden_nr`,
- reports on one view that give two formulas the same name.

If both are there on purpose, name the one in the `beschreibung` of the other and say how they differ. Then the hint disappears, and whoever reads the model next knows why. At most ten are shown. Two queries that differ only in which rows they leave out are not found.

### What nothing uses

`pruefen` also hints at tables that nobody reads and at views without a report or planning, such as those left behind by a proposal. A table with a `beschreibung`, or named in that of another, is there on purpose. At most five are shown, and none before the model has a first report. Figures that are loaded but in no report yet are named in one line that is no hint: they can stay, and the next report can begin with them. `vorschlag` says which reports it only added as a suggestion.

## Files

Every file is called like the thing it describes. Names consist of lower-case ASCII letters, digits and `_`.

| Folder | Contains |
|---|---|
| `merkmale/` | What values are told apart by (product, month), described once for all tables |
| `tabellen/` | Stored tables |
| `umrechnungen/` | One `SELECT` per table that fills it |
| `abfragen/` | One `SELECT` per table that comes from a [database](#databases-as-sources) |
| `sichten/` | Tables one below the other, for reports. Stores nothing |
| `hierarchien/` | Trees over the values of a `merkmal`, optional |
| `berichte/` | Rows, columns and sums |
| `uebersichten/` | Several reports on one page, optional |
| `planungen/` | What can be planned |
| `funktionen/` | Queries that compute planned values, optional |
| `strukturen/` | Lines of their own for reports, such as a profit and loss statement, optional |
| `kurse/` | Which table converts currencies or units, optional |
| `rollen/` | Who may see and do what, optional |
| `zeitplan.yaml` | When data is loaded, optional |
| `aussehen.yaml` | Which [colours](#colours) the pages have, optional |
| `testdaten.yaml` | How data are disguised that developers [fetch from a server](#test-data-from-a-server), optional |
| `zugang/` | Users with hashed passwords, the databases with theirs, and the log of [changes](#who-changed-what). Keeps itself out of Git |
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
datumsformat: TT.MM.JJJJ     # default JJJJ-MM-TT, which also reads 20270131; also TT/MM/JJJJ, MM/TT/JJJJ, TT-MM-JJJJ; with years of two digits: TT.MM.JJ, TT/MM/JJ, MM/TT/JJ (70 to 99 are 1970 to 1999); months only: MM.JJJJ, MM/JJJJ, JJJJ-MM (their first day)
zeichensatz: windows-1252    # default utf-8
falsche_zeilen: aussortieren # default abbrechen
hoechstens_alt: 26 Stunden    # tell people if it stays unchanged for longer, see below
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
regeln:                      # SQL conditions on the columns
  monat_gueltig: monat BETWEEN 200001 AND 209912
  menge_positiv: {bedingung: menge >= 0, bei_verstoss: warnen}        # default abbrechen
aus: umrechnungen/absatz.sql
```

<a id="changes-instead-of-rows"></a>

**Changes instead of rows.** Some sources deliver every change of a row, several of them at once, and also that a row is gone. Two columns of the query tell a `bestand` what that means. They are not stored, unless they are columns of the table as well:

```yaml
reihenfolge: nr       # the row with the largest value counts: a whole number, date or time
geloescht: weg        # true: there is no row with this key any more
```

```sql
SELECT auftrag, kunde, menge, nr, aenderung = 'D' AS weg FROM auftrag_roh
```

- `reihenfolge` holds within a delivery. Of two deliveries the later one counts, whatever its numbers say. Two different rows for one key with the same number are an error, and so is an empty number.
- With `aktualisieren: addieren` every row is added, in this order. If a key comes back after it was deleted, it begins anew.
- A deleted row needs only its key. That a key is deleted that is not there is no error. Tables that [follow](#following-changes) this one lose the row too.

**Figures that do not add up.** A `Kennzahl` is summed unless `zusammenfassen` says otherwise:

```yaml
kennzahlen:
  bestand: {typ: ganzzahl, zusammenfassen: {letzter: tag}}         # a stock: the one of the last day
  leistung: {typ: "dezimal(15,1)", zusammenfassen: {maximum: zeitpunkt}}  # the peak of a plant
  temperatur: {typ: "dezimal(5,1)", zusammenfassen: durchschnitt}  # of all rows
  personen: {typ: ganzzahl, zusammenfassen: {verschiedene: person}}  # each person once
```

- `maximum`, `minimum` and `durchschnitt` look at every row. With a `merkmal`, the values are first summed for each of its values, for example over all warehouses of a day, and then the largest, smallest, average or last of these sums counts. `letzter` always needs one.
- `letzter` takes the last value of the `merkmal` that has any value in the line. So each delivery should contain the whole stock, not only what changed.
- `verschiedene` counts the values of the `merkmal` in the rows that have the figure at all, whatever it is. So let the SQL write `1 AS personen`. Rows without a value of the `merkmal` do not count. Where other figures of the same table have a value but none of the rows counts, the cell is 0, and so is a rate of it. Without any rows it stays empty.
- Subtotals, nodes, `hoechstens`, tiles and formulas compute such figures from all rows behind a line, not from the lines above it. An average of whole numbers has 2 decimal places.
- They cannot be planned or used with `kumuliert`. All tables of a `sicht` must say the same about a figure.

**Decimal places.** Reports show a `dezimal` with the places of its type. A `gleitkomma` gets two, and one smaller than 1 as many as it takes for three digits that say something, such as 0,00123. `nachkommastellen: 1`, from 0 to 6, beside `typ` shows another number of places; a `dezimal` never gets more than it has. That is the same in tables, charts, tiles and texts, and only what people see is rounded: sums, order and formulas use the exact values. The CSV file has the exact value and so has the cell in the Excel file, whose number format rounds. The form for planning always shows all places.

**Different units.** If rows of one figure have different units or currencies, a `Merkmal` says which: `einheit: {merkmal: mengeneinheit}` instead of `einheit: kg`. It can be a column of the table or come from master data, such as the unit of a material.

- Each cell of a report shows its unit. Where several come together stands `*` instead of a sum, and formulas with it stay empty. An unknown unit differs from every other one. Rows without a value do not count.
- In the Excel file the unit is part of the number format, so the cell stays a number. The CSV file has only the numbers, so put the unit into `zeilen` there. A chart draws each unit by itself.
- Nothing is converted unless a report [says so](#converting-currencies-and-units). Such a figure cannot be used with `kumuliert`.
- A planning of such a figure needs the `Merkmal` of the unit among its `merkmale` or in their `stammdaten`, so that each planned value has one unit; if a table of the view has it as a column, it must be among the `merkmale`. The form shows the unit below each field. Sums of different units are `*` and cannot be spread. Beside `ist` in a report, plan and deviation have units by the same rules.

Files that end in `.xlsx`, `.xlsm`, `.xlsb`, `.xls` or `.ods` are read as workbooks and `.parquet` as Parquet. Neither has the four keys from `trennzeichen` to `zeichensatz`. A workbook can have `blatt: "Kosten 2027"`, otherwise the first sheet is read. `kopfzeile: 3` says in which line the headings are, if not in the first one that has content. A cell counts as it is shown, so formulas deliver their last saved results.

**Several sheets of one workbook.** `blatt: ["Year 2009-2010", "Year 2010-2011"]` reads sheets with the same headings into one table, as one delivery. The columns may have another order, but if a later sheet lacks one, this is an error. `kopfzeile` holds for all of them. A field `blatt: {typ: text, aus_blatt: ja}` gets the name of the sheet, and messages about wrong lines name it.

`vorschlag` takes all sheets that have the columns of the first table, and names those with other columns or without a table. If rows of two sheets are from the same time, it says how many are equal. If all rows that the earlier sheet has in this time stand in the later one too, the new query takes them only from there. Otherwise it asks. Without a column with date, month or year, the sheet becomes a `Merkmal`. `--blatt` takes only one sheet. If a table reads another sheet with the same columns already, the sheet is added there, also when the table reads only the first one so far.

`vorschau` and `ausfuehren` warn if two sheets have at least half of the rows of a common time in common, as long as the query does not mention the field with the sheet. They warn as well if that is so for two tables of one `sicht` with the same `merkmale` and a common `kennzahl`, and name the sums that are counted twice. Name the one table in the `beschreibung` of the other if it is meant to be. `pruefen` does not read data, so it cannot tell.

**Several files of one kind.** `datei: daten/absatz_*.csv` loads every file whose name fits, each as a delivery, in the order of the names. `*` stands for any text, may occur once and only in the name of the file, and capitals make no difference. A new file only has to be put into the folder. If it comes later than one that sorts behind it, it still counts as the later delivery. A file that was changed after it was loaded is another delivery, as always. `vorschlag` proposes such a pattern for files with a year at the end of the name. If a file only is another delivery of a table that is there, `vorschlag` says so.

What the `*` stands for can be a column: `jahr: {typ: ganzzahl, aus_dateiname: ja}`.

**Numbers that begin again.** If each file counts from 1 and the key is only that number, a later file replaces the rows of the earlier ones. So `vorschlag` puts the year or month from the name of such a file into the key and asks. For models that exist already, a run gives a warning: with several files, if most of the rows of a later file that meet a known key differ from the old ones in more than half of their columns, and with a single source, if that also holds for at least three rows and half of the delivery. Files that correct earlier rows rarely look like that.

**Complete extracts.** Every delivery is added to those before it. If a file has everything each time, a row that is missing in the new one must go, such as a relation that ended or was deleted. `lieferung: vollstaendig` in the file of the table says so: the new file takes the place of what came before, and tables that read it are computed anew. Of several files that fit a pattern only the last one by name counts. An older file that comes back counts again. A file without any usable row is refused, because it would empty the table.

**Rows that come again.** Without that line, such a file is counted twice wherever its rows are added up: in `bewegungen` and in figures with `addieren`. No single row looks wrong, so preview, run and monitor give a warning if a delivery repeats at least half of one of the four before it. They name both ways out: `lieferung: vollstaendig` if each file has everything, or a `bestand` with a key if the files only overlap. Up to 4,096 rows of each earlier delivery are compared, so large files cost little more. Equal rows can be normal, such as two sales of the same thing on one day. If rows occur so often within the new file that as many equal ones could be chance, there is no warning. There is none either if a column comes from the name of the file, because then the rows differ.

**Months side by side.** Columns that say the same thing about different months, versions or regions become rows while the file is read:

```yaml
# in the file of a table with art: rohdaten
datei: daten/kosten_*.xlsx
spalten_zu_zeilen:
  feld: monat_nr               # one of the felder: which column it was
  wert: betrag                 # one of the felder: what stood there
  spalten: {Jan: 1, Feb: 2, Mrz: 3}
felder:
  kostenstelle: text
  jahr: {typ: ganzzahl, aus_dateiname: ja}
  monat_nr: ganzzahl
  betrag: dezimal(15,2)
```

Each line yields a row per column named there, also for an empty cell, so that a value that was removed from a file disappears. If such rows are not wanted, leave them out with `WHERE betrag IS NOT NULL` in the `umrechnung`. `vorschlag` recognizes months by their German or English names and by headings such as `01.2027`.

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
szenarien:                   # optional: versions that hold only what differs from another
  optimistisch: plan
freigabe: vier_augen         # optional: versions are submitted and approved; ja lets people approve their own
```

A report leaves out rows and columns in which every `Kennzahl` is missing, such as the customers of the orders in a report of the costs from the same `sicht`.

A planning can be limited to some values of its last `Merkmal`, which stands in the columns:

```yaml
zeigen: {von: 202601, bis: 202712}
planen: {von: 202701, bis: 202712}
```

`zeigen` leaves out all other columns, also from the sums. `planen` closes those outside of it for entries, sums that are spread, functions, Excel files and **Ist-Werte übernehmen**; it must lie within `zeigen`. Without `planen`, all that is shown can be planned. One of the two ends is enough. With both ends, and if the `merkmal` has `erlaubt: monate`, a list or `{von, bis}`, all these columns are there from the beginning, and a sum of everything can be spread over a year that is still empty. A change of the limits deletes nothing.

`filter` limits the rows, with the same form as in a report, also by attributes such as the group of an account:

```yaml
filter: {konto: {von: 6000, bis: 6999}, region: [Nord, West]}
```

What does not meet it is not part of the planning: the form leaves it out of rows and sums, entries, functions and Excel files cannot write it, and **Ist-Werte übernehmen** does not copy it. Reports show only planned values that meet it, but all of the figures beside them. It holds for everybody, while `werte` of a role only limit what one person sees. Like rights it follows the `stammdaten` of today. Several plannings can share the `sicht`, such as one for costs and one for revenue, but each keeps its own values. A change of the filter deletes nothing.

**Turn a planning off** with `aktiv: nein`. Then nobody finds it on the page or enters anything, whatever their role says. What was entered stays, and reports that name it under `plan` go on showing it. Without the line, or with `aktiv: ja`, everything is as before. The file must still be right, so `pruefen` goes on reading it.

**The `merkmale` of a planning can change when it already has entries.** `vorschau` and the preview of `ausliefern` say what happens to them, and the next run does it:

- **A new `merkmal`:** What was entered before stands under `(leer)` there, or under a value that you name with `bisher: {region: Nord}`. That value is needed if a `filter` or `zeigen` would hide `(leer)`, and it must be one that the `merkmal` allows.
- **A `merkmal` less:** If several planned values would become one, this is refused, with their number and an example, until the planning says `entfallen: [region]`. The values are then added up. Scenarios and drafts count as people see them, with the version below.
- **The way back:** Put the `merkmal` in again and every entry has its old value. The journal keeps the column behind its own. What was entered in between has no value there and stands under `(leer)`.
- **Until the next run** this planning, and reports with its values, only say that the data have to be loaded, because those are still as before.
- **New values count beside the old one.** Who splits what stands under `(leer)` has to reduce it there.
- **Comments** go along. Locks of single columns hold only while the same `merkmal` is the last one; the run says how many do not. What **Rückgängig** could take back is forgotten.
- **Not possible** is another type for a `merkmal` or the figure. Take a new name for the planning then.
- **Programs before this** refuse a planning whose journal has such a column, without changing anything.

`bisher` and `entfallen` may stay in the file or go after the run; the entries remain as they are.

### Converting currencies and units

A table with rates is a `bestand` like every other, loaded from a file or a database. A file in `kurse/` says how to read it:

```yaml
kurse: wechselkurse
merkmal: waehrung            # the unit of the rows, named by a figure as einheit: {merkmal: waehrung}
tabelle: kurstabelle         # schluessel: [von, nach, gueltig_ab], kennzahlen: {kurs: "dezimal(12,6)"}
von: von                     # 1 von = kurs nach
nach: nach
faktor: kurs
ab: gueltig_ab               # optional: a rate holds from here until the next one
```

A report then has `umrechnung: {kurse: wechselkurse, in: EUR, zum: buchungsdatum}`. With `in: [EUR, USD]` readers can choose, and also see the figures unconverted.

- `zum` is the `merkmal` of the view whose value picks the rate, a day or a month of the same type as `ab`. Without it, and only if `ab` is a date, the rate of the `stichtag` or of today counts.
- `plankurse: budgetkurse` names other rates for what is planned, such as the ones that a budget was made with. The deviation then contains the change of the rates.
- `filter: {kurstyp: M}` in the file of the rates chooses one value of a key, if a table holds several kinds of rates.
- Other keys of the table must match too. With `[material, von, nach]` each material has its own weight per piece.
- All figures of the report with their unit in this `merkmal` are converted, also planned ones, maxima and averages. The planning must know the `merkmale` that are needed.
- **Each row is converted and rounded by itself,** to the decimal places of the figure, so the sums are the same in every layout. Against a sum that is converted at once they can differ by cents.
- **A row without a rate keeps its value and its unit.** Sums with it are `*`, so a missing rate shows. Rates are only used in the direction in which they are stored: for the other one, or for a way through a third currency, let the SQL of the table write further rows.

A report can show what is planned beside `ist`. The planning must build on the same view, and the rows and columns must be its `Merkmale` or attributes of them. Drafts are never shown. Whoever may see the report sees these values too, limited by the `werte` of their role.

```yaml
plan:
  absatzplanung: [plan, optimistisch]
abweichung: ja               # optional: ist minus plan, where a missing value counts as 0
```

### Rows that hold for a time

Contracts, prices or relations between objects hold from one day to another. `gilt` names both days in a `bestand` or a table with `bewegungen`:

```yaml
tabelle: beziehungen
art: bestand
schluessel: [von_objekt, zu_objekt, gueltig_ab]
felder: [gueltig_bis]
gilt: {von: gueltig_ab, bis: gueltig_bis}   # both days count; an empty gueltig_bis has no end
aus: umrechnungen/beziehungen.sql
```

Whatever reads the table through a `sicht`, as `stammdaten` or as a hierarchy then gets only the rows of one day, the `stichtag` of the report or today (UTC). An `umrechnung` reads all of them.

**Chains.** A `sicht` can be a query instead of `vereint`. Every table with `gilt` holds only the rows of the day there, so a chain counts only while each of its links does, without a condition for it:

```yaml
sicht: besetzung
aus: sichten/besetzung.sql
merkmale: [abteilung, stelle, person]
kennzahlen:
  stellen: {typ: ganzzahl}
  personen: {typ: ganzzahl, zusammenfassen: {verschiedene: person}}
```

```sql
-- sichten/besetzung.sql: yields exactly these columns
SELECT a.von_objekt AS abteilung, a.zu_objekt AS stelle, p.zu_objekt AS person, 1 AS stellen, 1 AS personen
FROM beziehungen AS a JOIN beziehungen AS p ON p.von_objekt = a.zu_objekt
```

Relations over any number of steps, such as units below units, need no hierarchy: `WITH RECURSIVE` in the query [follows them](sql.md#supported). `:stichtag` stands for the day, for example to compute an age. A person with two positions has two rows: shares such as 60 and 40 per cent add up to 100, and `personen` counts them once. Such a view is computed for every report, so what does not depend on the day belongs into an `umrechnung`. It cannot read `rohdaten`.

**Any day.** `stichtag: waehlbar` in a report puts a date field on the page, with today as its default. The day is in the address, in the files and in `jssdb app bericht PROJECT NAME --stichtag 2026-06-30`. In an overview the same key moves all tiles at once; each of their reports needs it too.

**A course over time.**

```yaml
verlauf: {schritt: monat, anzahl: 12}   # in a report, in place of spalten; also quartal or jahr, 2 to 120
```

The columns are the last days of the months before the `stichtag`, and that day itself. Each is computed as a report of its own, so nothing is added up over days. Names and the tree of a hierarchy are those of the last day in all columns, so that a line stays the same unit. With `sortierung` the last day counts. `verlauf` does not go with `plan` or `kumuliert`.

An example with units, positions, jobs, persons and qualifications, in the format of the SAP tables HRP1000 and HRP1001 and with made-up data, is in `crates/jssdb-platform/tests/hrp`.

### Computed figures

```yaml
berechnet:                   # optional: behind the Kennzahlen, in this order
  marge: umsatz - kosten
  marge_prozent: {formel: 100 * (umsatz - kosten) / umsatz, nachkommastellen: 1, einheit: "%", bezeichnung: Marge}
  menge_kumuliert: {kumuliert: menge}
```

- A formula works on the sums that the report shows, also in subtotals and nodes. So a margin or an average price of a group is that of the group, not a sum of the lines below.
- It knows `+ - * /`, parentheses, numbers with a point, every `Kennzahl` of the view even if the report does not show it, `menge.plan` for the version `plan` beside the report, and the computed figures above it.
- A missing value counts as nothing in a sum. Multiplied or divided it gives an empty cell, and so does a division by 0. Results have 2 decimal places unless `nachkommastellen` says otherwise. They are computed as floating point numbers, so beyond 15 digits they are not exact.
- `kumuliert` adds up from left to right across the columns. Without `spalten` it runs down the last `Merkmal` of the rows and starts anew when one before it changes.

### Lines of your own

A structure gives a report lines in an order of their own, each with its rows or a formula. That is what a profit and loss statement needs, and just as well a production report or a list of key figures.

```yaml
struktur: guv                # in strukturen/guv.yaml
bezeichnung: "Gewinn- und Verlustrechnung"   # optional
umfang: {kontenart: [E, A]}  # optional: the rows that it is about, all others are left out
einzeln: konto               # optional: its values stand below each line, folded on the page
zeilen:
  umsatz: {bezeichnung: "Umsatzerlöse", auswahl: {konto: {von: 4000, bis: 4999}}, vorzeichen: umgekehrt}
  material: {auswahl: {konto: {von: 5000, bis: 5999}}}
  personal: {auswahl: [{konto: {von: 6000, bis: 6299}}, {konto: 6800, bereich: Fertigung}]}
  ergebnis: {formel: umsatz - material - personal}
  marge: {formel: 100 * ergebnis / umsatz, nachkommastellen: 1, einheit: "%"}
```

In a report its name stands in `zeilen` in place of a `merkmal`: `zeilen: [guv]`. `[guv, region]` splits every line, `[region, guv]` shows all lines for each region.

- `auswahl` is written like `filter`: all conditions must hold. Of a list of selections one is enough. They can name any `Merkmal` of the view, also one from `Stammdaten`. So the assignment of accounts can come from a column of the chart of accounts: `auswahl: {position: Umsatz}`.
- `vorzeichen: umgekehrt` turns the sign, for revenue that is booked as a negative number. Formulas use the numbers as they are shown.
- A `formel` knows the lines above it. It is computed anew in each column, for plan values and in subtotals, so a margin is always that of the sums. The deviation of a computed line is its value minus the planned one, for a margin the difference in percentage points.
- **What no line selects stands in a last line `(nicht zugeordnet)`,** so a new account cannot get lost. Use `umfang` for what does not belong into it at all.
- **A row can stand in several lines,** for lines such as "of which". Selections that overlap by mistake count twice in a formula that adds both.
- Lines without data stay in the report, unless other `Merkmale` stand behind the structure in the rows. There is no sum over all lines, so with a structure in the rows a report cannot be a tile with `als: zahl`.
- A row can count in several lines, such as `davon Nord` below the revenue. `pruefen` gives a hint if a formula adds two lines that share an account or another value, because such rows count twice. It sees only what the selections themselves say.
- Only one hierarchy or structure in the rows, at most 60 lines, and with their own order they cannot be sorted.

**In the columns** a structure compares what no single `merkmal` can, with `spalten: vergleich`. The [periods](#periods-that-move-with-the-key-date) here follow the key date:

```yaml
struktur: vergleich
zeilen:
  monat: {auswahl: {monat: {zeitraum: monat}}}
  jahr: {bezeichnung: Seit Jahresbeginn, auswahl: {monat: {zeitraum: jahr, bis: stichtag}}}
  vorjahr: {bezeichnung: Vorjahr bis dahin, auswahl: {monat: {zeitraum: jahr, bis: stichtag, vor: 1}}}
  mehr: {formel: 100 * (jahr - vorjahr) / vorjahr, nachkommastellen: 1, einheit: "%"}
```

Here nothing says what no line selects. With a structure in the rows too, its formulas come first, so the difference of two margins is in percentage points. Formulas work with the numbers as they are shown. Such a report has no order by a figure and no running sums.

`berechnet` adds columns to it as to every report, computed from the lines after their formulas. One kind needs a structure:

```yaml
berechnet:
  anteil: {anteil: umsatz, an: erloese, nachkommastellen: 1}   # umsatz in percent of what it is in the line erloese
```

**In a planning** the form gets the same lines with `struktur: guv` in the file of the planning, in place of `hierarchie`:

```yaml
planung: budget
basis: buchungen_sicht
merkmale: [gesellschaft, konto, monat]
struktur: guv
kennzahl: betrag
versionen: [plan]
```

- The structure needs `einzeln`, and this `merkmal` must be in the rows. Its lines must select by what the rows know: their `merkmale` and the `stammdaten` of these, not the columns.
- A new number in a line is spread over the values below it, like that in a node of a hierarchy. Computed lines follow at once and cannot be entered.
- `umfang` limits the planning, as `filter` does. What no line selects stands under `(nicht zugeordnet)` and can be planned there.
- **People see and enter the signs of the lines,** also in the Excel file. A value has the sign of the first line that selects it. The journal and the queries of functions keep the signs of the bookings.
- The structure stands below each value of the `merkmale` before `einzeln`. For one statement over all companies put `konto` first. There is no sum over all lines.

### Periods that move with the key date

A `filter` of a report and an `auswahl` or `umfang` in a structure can name a period instead of fixed values. It follows the `stichtag` of the report, or today (UTC), so nobody has to change the model each month:

```yaml
filter:
  monat: {zeitraum: monat}                          # this month
  # {zeitraum: jahr, bis: stichtag}                 this year so far
  # {zeitraum: jahr, bis: stichtag, vor: 1}         last year up to the same day
  # {zeitraum: jahr, vor: 1}                        all of last year
  # {zeitraum: monat, letzte: 12}                   twelve months, the last one being this month
  # {zeitraum: monat, letzte: 12, vor: 1}           the twelve months before this one
```

- `zeitraum` is `tag`, `woche` (from Monday), `monat`, `quartal` or `jahr`. It can also be a `Merkmal` with `zeit`, and then its year begins where that one says: with `gj: {aus: monat, teil: jahr, beginnt: 4}`, `{zeitraum: gj, bis: stichtag}` counts from April. If the model has a `Merkmal` called `jahr`, `zeitraum: jahr` means that one. `pruefen` gives a hint if a year begins in January although the model only knows a financial year.
- `vor` goes back that many periods from the key date. The 31st becomes the last day of a shorter month.
- The filtered `Merkmal` is a day, a time, a month, a quarter or a year. A whole number such as 202701 counts as a month if `erlaubt: monate` says so or if another `Merkmal` follows from it with `zeit`. A month counts as a whole: up to 10 March, `{zeitraum: jahr, bis: stichtag}` takes all of March if the filter is on the month, and ten days of it if it is on the day. A `Merkmal` that is too coarse for the period is refused.
- For a `Merkmal` of time, the filters on the page offer such periods beside `von`, `bis` and single values: this month, the last twelve, the year up to the key date and the year before, also for a financial year of the model. A bookmark with one of them follows the key date, too.
- With `stichtag: waehlbar` readers move all periods at once, and in a `verlauf` each day has its own. The page and the files say from when to when a filter goes.
- Plannings, rates and roles have no periods.

### Laying out, filtering and sorting a report

On the page readers put `Merkmale` into rows or columns, filter by them, and save what they see as an Excel or CSV file. What they chose is in the address, so it can be bookmarked and sent. The report itself does not change.

```yaml
titel: Absatz nach Region    # optional, also for plannings: what the page shows instead of the name
aufriss: [region, kunde]     # optional: more Merkmale to choose from
filter:                      # optional: always holds, readers can only narrow it further
  region: [Nord, West]       # '(leer)' stands for rows without a value
  monat: {von: 202601, bis: 202612}
  land: {ausser: [Deutschland]}   # all but these
```

```yaml
sortierung: umsatz           # optional: the largest first, instead of the order of the Merkmale
sortierung: {nach: umsatz, richtung: aufsteigend, hoechstens: 10}
```

- `sortierung` takes any figure in the report, also `umsatz plan` and those in `berechnet` (compared before they are rounded), but no running sum, because that depends on the order itself. Values without a figure come last. With several `Merkmale` in the rows, each group stands where its own figure belongs, and its lines are sorted within it. With `spalten` the sum over all columns counts. With a structure there it means nothing, so say which column counts: `{nach: umsatz, spalte: vorjahr}`. That can be a computed one too, for example to see the largest changes first.
- `hoechstens` keeps that many values of the first `Merkmal`. The others become one line `Übrige (12)`, so the sums still hold all of them, and formulas are computed for it as for a group. Charts leave that line out, because it would dwarf the others, and say so. In an Excel file the first column is then text.
- Readers can choose the order and the number, too. A hierarchy in the rows keeps its own order.
- Readers choose only from `zeilen`, `spalten` and `aufriss`. Everything else in the view stays closed to them, because a report by month may be meant to say nothing about single customers.
- `ausser` keeps everything that it does not name: values that only come with a later delivery, and rows without a value unless `(leer)` is named, too. It works wherever a `filter` does, in the `auswahl` of a [structure](#lines-of-your-own) and with nodes of a hierarchy, but not for the rates of a currency. Readers choose it beside the values. `pruefen` mentions it where a filter lists more than 15 values.
- Of long lists the page shows only the first values and how many more there are. The pointer shows them all, and so does the Excel file.
- A filter counts for plan values too. Plannings beside a report must know all `Merkmale` in `aufriss` and `filter`.
- The Excel file has numbers and dates as such, and a second sheet with title, time and filters. The CSV file has semicolons and decimal commas. A text in it that a spreadsheet would compute, because it begins with `=`, `+`, `-`, `@` or a control character, gets a `'` in front; numbers stay as they are. The Excel file keeps such texts unchanged, because there they are texts anyway.
- `bezeichnung` of a `Merkmal` or `Kennzahl` and `einheit` are the headings on the page and in the files. `jssdb app bericht` prints the names of the model.

YAML is read strictly: no anchors, tags or duplicate keys, and every scalar is text, so `nein` stays `nein`.

### Lights

```yaml
ampeln:                      # in a report: what is good, what needs a look
  marge: {gruen_ab: 20, gelb_ab: 10}                # green from 20 on, yellow from 10 on, otherwise red
  ausschuss: {gruen_bis: 2, gelb_bis: 5}            # the other way round
  temperatur: {gruen_ab: 18, gruen_bis: 22, gelb_ab: 15, gelb_bis: 25}
  umsatz: {gruen_ab: 50000, summen: ja}             # no yellow; also on sums
```

- A light stands beside each number of that figure, in tables, in tiles with `als: zahl`, in `jssdb app bericht` and as the colour of the cell in Excel files. Each colour has a shape of its own, and the limits stand below the table, so nobody has to tell colours apart or guess.
- The number counts as it is shown. What is rounded to 20,0 is green from 20 on.
- What is much for one shop is little for all of them together. So sums, nodes of hierarchies and `Übrige` have a light only for figures in `berechnet`, such as a margin. `summen: ja` or `nein` says otherwise.
- There is no light for plan values and deviations, for `*`, or when a reader converts to another unit than the model does. `pruefen` refuses limits for a figure whose rows have different units, unless `umrechnung` turns them into one.
- With a [structure](#lines-of-your-own) in the report each line means something else, so there the limits belong to the line: `marge: {formel: ..., ampel: {gruen_ab: 20, gelb_ab: 10}}`. They do not count for the single values of `einzeln`.
- Limits are part of the model. Readers cannot change them, so everybody talks about the same red.

### From a number to its rows

```yaml
belege: [belegnr, datum, kunde]   # in a report: what people see of the rows behind a number
```

A click on a number of the report, or Enter on it, then opens the single rows of the `sicht` that it is made of: these `Merkmale`, the figures of the report and those that its formulas need, and their sums to compare with the number. The page shows the first 500 and says how many there are. As an Excel or CSV file people get up to 100,000.

- **Without `belege` a report does not show single rows.** Name only what every reader of the report may see: the limits of their roles hold for the rows, and hidden figures stay hidden, but a customer named here is seen by everybody who may open the report.
- The rows are those of the `sicht`. If it reads a `bestand` with one row per product and month, there is nothing finer to see. Any `Merkmal` of the `sicht` can be named, also one from `Stammdaten`.
- Plan values, deviations, running sums and lines or columns with a `formel` have no rows of their own. A figure in `berechnet` shows the rows of the figures that it uses.
- Where the report turns the sign or converts a currency, the rows show what was booked, and a note says so.
- Files with rows are written to the access log, like every other file.

### Views of one's own

Whoever has chosen filters, columns or an order for a report or an overview can keep them under a name with `Ansicht speichern`. It then stands in the menu under `Meine Ansichten`, for this person only. To show it to somebody else, send the address.

A view keeps the choice, not the numbers: whoever opens it gets today's data with today's rights. If the model no longer has what was chosen, the page says so and offers the report as it is in the model. Views without rights for their report are not shown. Somebody can keep 200. They stand in the table `plattform_ansichten`, and go when the user is deleted with [`person`](#the-data-of-one-person), as do views whose filter or order names a deleted person. Whoever reads the database with SQL sees them; the read access for assistants leaves them out.

### Charts and overviews

```yaml
diagramm: linien             # in a report; also saeulen or balken
diagramm: {art: linien, kennzahlen: [umsatz]}   # or only some of kennzahlen and berechnet
```

For the course of something over time put it in `zeilen`, for a comparison the `Merkmal`, both without `spalten`. `pruefen` advises against `balken` in a report with `spalten`, and `jssdb app bericht` says when a chart would leave out series. It also prints the sums of everything, to be compared with the source.

The chart stands above the table, and readers can choose another one or none. Lines and columns run along the `Merkmal` in `spalten`, with a series for each row. Without one, and always with `balken`, they run along the rows.

- Each `Kennzahl` has a plot of its own, because amounts and prices do not share an axis. Plan values stand beside what they plan, on the same scale.
- A click on a bar, column or point filters the report by what it stands for, in a tile as well, where it opens the report. On a phone the first touch shows the values and the second one filters. With the keyboard, the arrows go through the values and Enter filters. The back button of the browser undoes it.
- The axis begins and ends at round numbers. Little on the other side of 0, less than a quarter of a step, gets no step of its own.
- At most 8 series, the largest ones. The chart says so if there are more. Of a hierarchy it shows the uppermost level, and never sums.
- Along the axis stand the values that the data has. A month without any rows leaves no gap.

```yaml
# uebersichten/vertrieb.yaml
uebersicht: vertrieb
titel: Vertrieb              # optional
filter: [monat]              # optional: Merkmale by which readers filter all tiles at once
kacheln:                     # one tile per report, in this order
  - {bericht: absatz_bericht, als: zahl, breite: ganz, titel: Gesamt}   # only the sums of everything, under a title of its own
  - absatz_bericht           # its chart, or its table if it has none
  - {bericht: absatz_bericht, als: balken}               # or tabelle, linien, saeulen
```

A tile can have a `filter` of its own, so one report serves several of them:

```yaml
kacheln:
  - {bericht: umsatz, als: zahl, titel: Dieser Monat, filter: {monat: {zeitraum: monat}}}
  - {bericht: umsatz, titel: Letzte 12 Monate, filter: {monat: {zeitraum: monat, letzte: 12}}}
```

It holds beside the filters of the report and those that readers choose for the page, and goes along when somebody opens the report from there, where they can change it. So its `Merkmal` must be among the `zeilen`, `spalten` or `aufriss` of the report, too. What everybody must keep to belongs into the `filter` of the report.

With `als: zahl` a [structure](#lines-of-your-own) in the `spalten` gives one number for each of its columns, such as this month, the year so far, last year and the change in percent.

Every report of an overview must have the `Merkmale` in `filter` among its `zeilen`, `spalten` or `aufriss`. Otherwise a tile would silently show other numbers than its neighbours. The choice is in the address, and a tile takes it along to its report.

The page opens with the first overview by name. Everybody sees only the tiles of reports that their roles allow, each limited to their rows, so an overview needs no right of its own. The title of a tile leads to its report. Tiles leave out the decimals of sums from 10,000 on, and the pointer shows them in full. If the model names `nachkommastellen` for a figure, tiles always show that many. If a report needs more than two charts, its tile shows one at a time, with a list of the figures to choose from.

Tiles share the width of the page: a tile with `breite: ganz` stands alone, and those between two of them get columns of at least 400 pixels. Each goes where the page is shortest, so a long tile leaves no gaps beside it. More than about 17 bars scroll within their tile, like a long table, and the axis stays in sight.

### Colours

```yaml
# aussehen.yaml
farben: gruen                # or blau, as without the file, violett, orange, kontrast
```

It holds for all pages and everybody, also for the page to sign in. Whether they are light or dark follows the device of the reader. There are only these, because each has been checked: texts have a contrast of at least 4.5 to 1 on every ground, and series that stand side by side in a chart differ for colour-blind people too, in light and in dark. `kontrast` has black on white, or white on black, and text of at least 6 to 1. The signs for states, such as a failed run, always keep their colours.

### Master data

A `merkmal` can name a table that says more about each of its values:

```yaml
merkmal: produkt
typ: text
stammdaten: produkte         # a bestand with schluessel: [produkt]
text: produktname            # one of its felder, shown next to the value
```

Its `felder` are then available in every report and planning whose `sicht` has the `merkmal`, as if the tables contained them: `zeilen: [produktgruppe, produkt]`. This goes on: if `produktgruppe` has `stammdaten` too, their columns are available as well. A column that the tables have themselves comes from there.

If the key is `[produkt, gueltig_ab]`, where the second is a `datum`, each row holds from that day until the next one. With [`gilt`](#rows-that-hold-for-a-time) a row can also end without a next one. A report uses the row of today (UTC), or of its `stichtag: 2027-01-31`; a planning always uses today. To keep what was true on the day of each booking, store the attribute with an `umrechnung`.

**The same column of two tables.** Customers and suppliers both have a `land`. The plain name stands for one of them, and `pruefen` gives a hint. A `merkmal` of its own reaches the other one:

```yaml
merkmal: lieferland
bezeichnung: Land des Lieferanten
attribut: {von: lieferant, feld: land}
```

It has the type, `stammdaten` and texts of `land`, so these are not repeated. Its attributes need such a `merkmal` too: `{von: lieferland, feld: kontinent}`.

**Levels** can simply be attributes in the rows of a report, from the outer to the inner. `zwischensummen: ja` adds a sum for each value of the outer ones and one of everything.

### Year, quarter and other parts of a time

A `merkmal` with `zeit` follows from another one, so no table has to compute it:

```yaml
merkmal: jahr
zeit: {aus: monat, teil: jahr}   # a financial year from April: {aus: monat, teil: jahr, beginnt: 4}
```

| `teil` | Values |
|---|---|
| `jahr` | 2027 |
| `quartal` | 20271, the first quarter of 2027 |
| `monat` | 202701 |
| `kalenderquartal`, `kalendermonat` | 1 to 4, 1 to 12: with `spalten: jahr` they put years side by side. Reports show `1 Januar` |
| `tag`, `stunde` | 2027-01-31, 0 to 23; only from a `zeitpunkt` |
| `wochentag` | 1 to 7, from Monday; from a `datum` or `zeitpunkt`. Reports show `1 Montag` |

`aus` is a `datum`, a `zeitpunkt` or a month like 202701 with `erlaubt: monate`. The last one gives only the parts of a year. `typ` can be left out.

- Every report, filter, `werte` of a role and planning whose `sicht` has the month can use them. So a planning by month can stand beside `ist` by year.
- If a table has a column of that name itself, it counts only in rows without the month, for example costs that are known only by year.
- A planning takes only one of them, because year and month typed separately could contradict each other. Only `stunde` goes with all others, and `wochentag` with all but the day. To plan by month and read by quarter, plan by `monat`.
- `vorschlag` adds `jahr` and `quartal` when it adds a month.
- With `beginnt: 4` a year begins in April. That goes for `jahr`, `quartal`, `kalenderquartal` and `kalendermonat`, which then count from there: April is 1. The year from April 2027 to March 2028 is 2027, or 2028 with `benannt_nach: ende`. Calendar and financial year can be two `merkmale` of the same month.

### Allowed values

`erlaubt` says which values a `merkmal` can have, so that a typing error does not become a new month or region:

```yaml
erlaubt: monate              # whole numbers like 202701
```

Instead of `monate` it can be `stammdaten` (only what is in the table that `stammdaten` names), a list such as `[Nord, Süd]`, or `{von: 2020, bis: 2040}`. A missing value is always allowed.

Without `erlaubt`, too, a run warns if more than half of the values of a table are missing in the `stammdaten`, as when one system writes `1101` and another one `00001101`. Reports would show no names for them, and nobody would get to see them who may only see one unit.

- **In a planning** a value that is not allowed is refused, whether somebody types it or a function computes it. What `ist` or the plan has already can still be planned and corrected.
- **In a run** it is only a warning, once for each changed table, with one of the values and the number of rows. The rows stay, because without them the sums would be wrong. A rule in `regeln` can stop the run.

### Planning functions

A function computes new values for a planning, such as last year with some percent more. The page offers it above the form, with a field for each of its `eingaben`.

```yaml
# funktionen/vorjahr_plus.yaml
funktion: vorjahr_plus
planung: absatzplanung
bezeichnung: Vorjahr plus Prozent
eingaben:                    # optional: typed on the page, ':name' in the query
  prozent: {typ: "dezimal(5,2)", vorgabe: 5, bezeichnung: Prozent}
aus: funktionen/vorjahr_plus.sql
```

```sql
-- funktionen/vorjahr_plus.sql
SELECT produkt, monat + 100 AS monat, menge * (100 + :prozent) / 100 AS menge FROM ist
```

- The query yields the `Merkmale` of the planning and its `Kennzahl`, at most one row for each combination. It may read `ist`, `aktuell` (the version that is being edited, with the draft if it is one) and every version by its name. These hide tables of the model with the same names.
- A row sets the value of its cell. Cells without a row, or with NULL, stay as they are. All values are stored in one step, or none, and **Rückgängig** takes them back together.
- Results are rounded to the decimal places of the `Kennzahl`, half away from zero. So a sum can differ from the exact one by the rounding of its parts. An integer divided by an integer is cut off by the database before that; divide by `100.0`.
- Whoever may plan may use the functions of the planning. `ist` and the versions contain only what they may see, and other cells are not changed. **Other tables of the model are read in full**, so a query could show somebody values that their role does not allow.
- Locked values stay, and the message says how many.

### Forecasts and outliers

With `prognose: ja` the form of a planning by month or quarter offers **Prognose**: what may come next, how well that would have fitted to months that are known, and values of `ist` that stand out. A click puts the forecast into the version that is being edited, where people adjust it. **Rückgängig** takes all of it back.

```yaml
prognose: ja                 # in the file of the planning: one series for each combination of the rows
# prognose: {je: [produkt]}  # or only for each produkt; its rows share it as in the last twelve months
```

The last `merkmal` must be a month (`erlaubt: monate`, or `zeit` with `teil: monat`) or a quarter. Use `je` if single rows have few or very uneven values, such as each product of each customer: a sum is easier to foresee than its parts.

**Methods.** Each series gets one of four:

| Shown as | What it does |
|---|---|
| Vorjahr | The value of the same month a year ago |
| Vorjahr mit halber Veränderung | The same, moved by half of what the last year changed against the one before |
| Niveau | The present level, by exponential smoothing |
| Trend | The level with half of the trend (Theta method) |

The last two also follow the time of the year, if the series does and has at least two years.

**The test.** From four places in the last twelve months, each method foresees the rest of them, knowing only what came before. The one with the least error is taken, and only if it is better than the value of last year. Otherwise that value stays. The page shows both errors, as the share of the sum of the known values. With less than a year and a half there is no test: the forecast is the value of last year, or the present level in the first year, and is marked `ungeprüft`. With two years or less the test may reach only as many months ahead as are known beyond the first year, and the page says so, because errors grow with the distance. Since the best of four is chosen by the same test, its error in the future tends to be a little larger than the one shown.

**The range** holds 80 of 100 values. It comes from the errors in the test and grows with the distance. Without a test there is none. Taking the lower end for every row gives a plan that is much more pessimistic than 80 of 100, because not everything goes wrong at once.

With 3,000 monthly series of the public M4 competition and five years of history, the mean error a year ahead was 12.0 % against 15.0 % for the values of last year, and 80 % of the values were in the range.

**Which months count.** The month of today never does. If a day in the `sicht`, or in the tables that it comes from, tells the month, the last month also counts only if it has values until about its end: it may lack three days, or as many as any of the twelve months before it. So a delivery that ends on the 9th does not look like a slump. The first month is treated the same way. The page says what was left out, and one can choose another last month. Missing months count as 0. If only the month is known, an old delivery that ends within a month cannot be recognised; choose the last month yourself then.

**What is filled.** All months after the last one that counts, as far as `planen` allows, otherwise a year. More than three years after the last value are refused. If `planen` includes months that are over, the page offers to fill them with `ist`. Locked values stay. Series with less than three values, or with none for a year, get no forecast and their cells stay as they are.

**Outliers** are values that are more than four times as far from the usual as most others, compared with the year around them and the same month of other years. The page lists those of the last two years. The first two methods do not repeat an outlier of last year but take what would have been usual, which made their error a fifth smaller in the measurement above. The other two keep them, because there it made no difference. In the first year there are none, because nobody knows yet whether a high December is normal. A run (but not the one every few seconds) adds a remark when values of the last whole month stand out that did not before, with their number only.

Everybody gets the forecast for what they may see. With `je` two people with different rights can therefore get different values for the same cell.

The same data give the same forecast on every computer. It needs neither an assistant nor the internet. `jssdb app prognose PROJEKT PLANUNG` prints it, and with a role the tool `prognose` of [the read access](#read-access-mcp).

Not covered: days and weeks, influences from outside such as prices or holidays, and trained models. Whoever needs those computes them elsewhere and loads the result as a table.

### Hierarchies

A hierarchy is a tree of any depth over the values of one `merkmal`. Branches can be of different length, and a `merkmal` can have several hierarchies.

```yaml
hierarchie: sortiment        # in hierarchien/sortiment.yaml
merkmal: produkt
bezeichnung: "Sortiment"     # optional
baum:
  Lebensmittel:
    - Obst: [A, B]           # a node with values
    - C                      # a value directly below Lebensmittel
  Technik: [D]
```

Large ones can come from a table instead, which is loaded like any other: `tabelle: kostenstellen_baum` in place of `baum`. It must be a `bestand` with `schluessel: [knoten]` and `felder: [eltern]`, or `[eltern, bezeichnung]`, all of the type `text`. A row without `eltern` stands at the top, and so does a parent that has no row. A row that nothing is below is a value. One with something below it can be both: what is booked on it stands below it as a line of its own.

A table can also keep how the tree changes: with `schluessel: [knoten, gueltig_ab]`, where the second is a `datum`, each row holds from that day until the next one of the same node. An empty `eltern` moves the node to the top from then on. `gilt` works here too. Without `bezeichnung` a node shows the text of the `merkmal`. A report takes the tree of today (UTC) or of its `stichtag`, for all its columns; a planning takes the one of today. A `baum` in a file has one state.

Nodes in a circle are an error in every report that uses the hierarchy, and so is a value that stands there twice, such as `1` and `01` for a number.

- **In a report** the name of the hierarchy stands in `zeilen` in place of the `merkmal`: `zeilen: [sortiment]`. Each node gets a line with its sum, and its values follow below it. On the page nodes can be folded. Only one per report, and not in `spalten`.
- **In a planning** `hierarchie: sortiment` adds the nodes to the form. The `merkmal` must be in `merkmale`, but not as the last one, which runs across. A sum entered on a node is spread over the values below it, like every other sum.
- **In a role** a node allows all values below it: `werte: {sortiment: [Obst]}`. With a `tabelle` a new delivery can change who sees what, see [Users and roles](#users-and-roles).
- **As a filter** in `filter`, `aufriss` or the `filter` of an overview a node stands for everything below it.

Values that no node contains stand under `(nicht zugeordnet)`, so that nothing is missing from a sum. Nodes without data are left out. A value can stand in a tree only once.

## Databases as sources

`Rohdaten` can come from a table or query in a database instead of a file in the project, and files can come [from the cloud](#files-from-the-cloud). Databases are read from PostgreSQL directly, from others through their [ODBC driver](#other-databases-through-odbc), and there is [InfluxDB](#influxdb). Services of shops, customer relations and other systems that answer in JSON are described in [REST services as sources](rest.md), messages from Kafka or MQTT in [streams as sources](streams.md), and how to load only changes from SAP systems in [changes from SAP systems](sap.md). From PostgreSQL and SQL Server, new, changed and deleted rows can also be taken [from its log](database-log.md), without reading the table each time.

```
jssdb app quelle    verkauf erp postgresql://leser@db.firma.de:5432/erp   set up, asks for the password
jssdb app quelle    verkauf erp                                           list its tables
jssdb app vorschlag verkauf vertrieb.auftrag --quelle erp                 propose a model for one of them
```

The model only names the source. Address and password are in `zugang/quellen.yaml` on each computer, so a test and a live server can read from different databases, and nobody who changes a model can have the password sent elsewhere.

In `tabellen/auftrag_roh.yaml`:

```yaml
tabelle: auftrag_roh
art: rohdaten
quelle: erp
abfrage: abfragen/auftrag_roh.sql   # one SELECT in the SQL of the source
neu_ab: geaendert_am                # optional: load only new rows
ueberlappung: 30                    # optional, with neu_ab
felder:
  auftrag: {typ: ganzzahl, spalte: "id"}   # spalte: column of the query
  geaendert_am: zeitpunkt
  betrag: dezimal(15,2)
```

**Without `neu_ab` the table is a copy.** Each run reads the whole result and, if it differs, replaces the table with it. So rows that were changed or deleted in the source are right here too, and everything computed from them is computed anew.

**With `neu_ab` each run adds what is new** by a column that only grows: a number, a date or a time. Use it for large tables, and know what it cannot see:

- **Deleted rows stay,** and so do changes that leave the column as it was. `ausfuehren --neu` reads the source anew and puts both right. It is refused if the oldest rows are gone in the source, because they may exist only here by now. If they may go, `ausfuehren --tabelle NAME --verwerfen` reads the table without them. With PostgreSQL and SQL Server, [the log](database-log.md) tells both.
- **Changed rows come again** if the column is the time of the change. A `bestand` with `ueberschreiben` then has the new value; with `addieren` both would count.
- **Rows that were committed late** can have a smaller value than one that is loaded already. `ueberlappung` goes back a little in every run: minutes for a `zeitpunkt`, days for a `datum`, otherwise numbers. Choose it longer than transactions in the source take. Rows that are here already are not added twice.
- **A new column or another query** reads the source anew. This is refused if the source does not go back as far as the table, because the older rows would be lost.
- The column must be a number, a date or a time in the source too, not a text with numbers in it, because `'10'` comes before `'9'` there. Convert it in the query, for example `CAST(nr AS bigint) AS nr`.
- An empty value in the column stops the run, and `falsche_zeilen: aussortieren` is not possible.

**Reading does not disturb or change the source.** All tables of a run are read in one read-only transaction, so they fit together. Still, set up a user of its own for it that may only `SELECT` what is needed. A run stops with an error, and the old data stay, if the source does not answer, a table stays locked for a minute or a query takes longer than an hour.

**Encryption.** Another computer must have a certificate that this one trusts; `--ca DATEI` accepts those of your own authority instead. If the database offers no encryption, `--unverschluesselt` allows that: then others in the network can read the data. Connections to the own computer are not encrypted.

**The password** is stored as it is, because the database asks for it. On Linux only the owner can read the file; on Windows the rights of the folder decide. Backups leave the file out, so set up the sources again after `wiederherstellen` and before the first run on a server. `--loeschen` forgets a source.

**Time.** 1 million rows with four columns take about 5 seconds until all tables are stored, 2 seconds if nothing has changed, and 0.4 seconds with `neu_ab` and 1,000 new rows (one run each, PostgreSQL 16 on the same 4-core cloud machine, 2026-12-31). The first run needed 0.6 GB of memory.

Times with a time zone arrive in UTC (other than from [MySQL](#other-databases-through-odbc)). Types that do not exist here, such as `uuid` or `json`, arrive as `text`.

### Other databases through ODBC

```
jssdb app quelle verkauf erp "odbc:Driver={HDBODBC};ServerNode=hana.firma.de:30015;UID=LESER;encrypt=TRUE;sslValidateCertificate=TRUE"
jssdb app quelle verkauf erp "odbc:Driver={ODBC Driver 18 for SQL Server};Server=sql.firma.de;Database=erp;UID=leser;Encrypt=yes"
jssdb app quelle verkauf erp "odbc:Driver={MariaDB Unicode};Server=db.firma.de;Port=3306;Database=erp;UID=leser;FORCETLS=1;SSLVERIFY=1"
jssdb app quelle verkauf erp "odbc:Driver={MySQL ODBC 9.7 Unicode Driver};Server=db.firma.de;Database=erp;UID=leser;SSLMODE=VERIFY_IDENTITY;SSLCA=ca.pem"
```

After `odbc:` stands what the driver expects; its documentation lists the keywords. `DSN=NAME` uses a data source that is set up on the computer. The password is asked for and must not be in the address. If the driver is not found, the message lists those that are installed.

**Drivers are not part of JSSDB.** Install the one from the maker of the database, for 64 bits, under its license. Windows has the driver manager already; Linux needs the package `unixodbc`. SAP HANA has its driver in the SAP HANA client; on Linux give its path, such as `Driver=/usr/sap/hdbclient/libodbcHDB.so`. Before reading from the database below an SAP system, check that your SAP license allows other programs to do so: it may not.

| Database | Tried | All tables of a run as of one moment |
|---|---|---|
| MariaDB 10.11 and 12.3 | by hand | yes |
| PostgreSQL 16, through ODBC | in the automatic tests on Linux | no, use the direct way |
| SQL Server 2022, driver 18 | by hand | only if the database allows `SNAPSHOT` isolation |
| SQLite | by hand, two rows | no |
| SAP HANA | **no**, prepared from public sources | meant to be |
| MySQL 8.0, 8.4 and 9.7, with the driver of MySQL (9.7) and that of MariaDB (3.1) | by hand, and 8.4 with the driver of MariaDB in the automatic tests on Linux | yes |
| Oracle 23.26 (Free), driver 23.26 on Linux | by hand | yes |
| Db2 11.5.8 for Linux, with its own driver | by hand | no |
| others | **no** | no |

Everything said above about copies, `neu_ab`, passwords and backups holds here too, with these differences:

- **Encryption is up to the driver,** so `--ca` and `--unverschluesselt` are refused, and nothing checks whether the connection is encrypted.
- **Give the user no more than `SELECT`.** Connections are never committed and a query with a second statement is refused, but only the rights in the database are a real limit. For that check, `;` may stand only at the end of a query, a backslash not before a quotation mark, and brackets must be complete.
- **The query runs within another one.** SQL Server therefore refuses `WITH` and `ORDER BY` in it; put them into a view.
- **Time limits** (15 seconds to connect, an hour for a query) count only if the driver obeys them.
- FreeTDS, a free driver for SQL Server, was tried too. It refused a password with characters such as `{` and `;`.
- SQLite does not tell the types of some columns. Check the proposed ones.

1 million rows with four columns take about 6 seconds from MariaDB until all tables are stored, and 5 if nothing has changed. From SQL Server it is 4 and 2 seconds (one run each, same 4-core cloud machine, 2026-12-31).

**MySQL and MariaDB.**

- **Encryption:** the driver of MariaDB (3.1) did not encrypt by itself, so add `FORCETLS=1;SSLVERIFY=1`, as above. The driver of MySQL encrypts if the server can, but checks the server only with `SSLMODE=VERIFY_IDENTITY` and the file of the authority in `SSLCA`.
- **Choice of the driver:** both read MySQL. For a MariaDB take its own: that of MySQL 9.7 knows the sign-in `mysql_native_password`, usual there, no longer.
- **Memory:** the driver of MySQL keeps the whole result in memory. For large tables add `NO_CACHE=1`: a run over 1 million unchanged rows then needed 100 MB instead of 190, and was no slower.
- **`TIMESTAMP` columns** arrive in the time zone of the server, not in UTC, as every other program sees them too. When the clocks go back in autumn an hour comes twice, so use `ueberlappung: 60` if such a column is in `neu_ab`.
- **Dates such as `0000-00-00`** arrive empty. `2027-00-00` arrives empty with the driver of MySQL and stops the run with that of MariaDB.
- **`BIGINT UNSIGNED`** beyond 9,223,372,036,854,775,807 stops the run. `CAST(nr AS CHAR) AS nr` makes it a text.
- **Binary columns** arrive as text such as `00FF10`.

1 million rows with four columns take 4 seconds with the driver of MySQL until all tables are stored and 2.5 if nothing has changed, with that of MariaDB 6 and 5 (MySQL 8.4, one run each, 4-core cloud machine, 2027-01-02).

**Oracle.**

- **The driver** is part of the Instant Client ("Basic" and "ODBC"), under a license of Oracle. On Linux unpack both into one folder, enter that in `/etc/ld.so.conf.d/oracle.conf`, run `ldconfig`, and give the file: `Driver=/opt/oracle/instantclient_23_26/libsqora.so.23.1;DBQ=db.firma.de:1521/ERP;UID=LESER`. Ubuntu 24.04 also needs the package `libaio1t64` and the old name for it: `sudo ln -s libaio.so.1t64 /usr/lib/x86_64-linux-gnu/libaio.so.1`.
- **Passwords** go in as they are, but cannot contain a `;`. This needs `Driver=` in the address; with `DSN=` only letters, digits and a few other characters work.
- **Umlauts:** the driver loses them beside long texts unless `NLS_LANG` ends in `.AL32UTF8`. On Linux and Windows JSSDB sets that if nothing is set. It tries this out with every connection and refuses to read if something would be lost.
- **`DATE` columns** have a time of day there and arrive as `zeitpunkt`. For a `datum` write `TO_CHAR(x, 'YYYY-MM-DD') AS x`, but not for the column in `neu_ab`.
- **`NUMBER` without digits,** which is also what `SUM` gives, gets its type from the first rows. Check it, and correct it to `dezimal(18,2)` or the like where needed.
- **Times with a time zone** arrive in UTC. An empty text is the same as no value there. `INTERVAL` columns need `TO_CHAR(x) AS x`, which `vorschlag` writes by itself.
- A long run can end with "snapshot too old" (ORA-01555) if much is written meanwhile. Then the old data stay. A table that was created or changed a few seconds ago cannot be read yet (ORA-01466).

**Db2.**

- On Linux take `libdb2o.so`, which IBM names for unixODBC: `Driver=/opt/ibm/clidriver/lib/libdb2o.so;Hostname=db.firma.de;Port=50000;Protocol=TCPIP;Database=ERP;UID=leser`. Tried was the one that comes with the server, not the separate package from IBM, and not Windows.
- Passwords are as with Oracle: no `;`, and `Driver=` in the address.
- Each table is read with what was committed then, so the tables of a run are not as of one moment. A locked table ends the run after a minute.
- A primary key that is `NOT ENFORCED` is not used, because its values can occur twice. The same holds for one that is disabled or not validated in Oracle.
- A query can change data there (`WITH x AS (SELECT * FROM FINAL TABLE (INSERT ...))`). JSSDB takes that back at the end of the run, but the rows are locked until then, so give JSSDB a user who may only read.
- Not tried: Db2 for z/OS and for i. They need a license of their own from IBM, for the client or the server.

1 million rows with four columns take about 5 seconds from Oracle until all tables are stored and 4 if nothing has changed, from Db2 6 and 4 (one run each, 4-core cloud machine, 2027-01-02).

**SAP HANA.** None of this has been tried with a real system.

- **Names** are written as the catalog has them, in quotation marks: `"SAPABAP1"."/BIC/AZSALES2"`. `jssdb app quelle` lists what the user may see, with activated calculation views in `_SYS_BIC`.
- **Calculation views** are read like tables. `vorschlag` cannot fill in their input parameters; write them into the query, right behind the name:

  ```sql
  SELECT "REGION", "MONAT", SUM("UMSATZ") AS "UMSATZ"
  FROM "_SYS_BIC"."firma.vertrieb/CV_UMSATZ" (PLACEHOLDER."$$P_JAHR$$" => '2027')
  GROUP BY "REGION", "MONAT"
  ```

- **Dates** are often texts such as `20270131` in SAP systems. Convert them with `TO_DATE("BUDAT", 'YYYYMMDD') AS "BUDAT"`. Without that, `neu_ab` refuses the column.
- **Clients:** tables of ABAP systems hold all clients, so add `WHERE "MANDT" = '100'`.

### InfluxDB

```
jssdb app quelle    halle messung influxdb:https://influx.firma.de:8086/werk            versions 2 and 3: asks for a token
jssdb app quelle    halle messung "influxdb:https://leser@influx.firma.de:8086/werk"    version 1: asks for the password
jssdb app vorschlag halle luft --quelle messung                                         propose a model for a measurement
```

Behind the server stands the database, which version 2 calls a bucket; write a blank in its name as `%20`. `?rp=NAME` at the end chooses a retention policy. A token that may only read this database is enough. Certificates, `--ca`, `--unverschluesselt` and the place of the secret are as for PostgreSQL. Without `https`, `--unverschluesselt` is needed unless InfluxDB runs on the same computer. A server in `HTTPS_PROXY` or `HTTP_PROXY` is used unless `NO_PROXY` names InfluxDB.

**The query** is in the language that the version speaks: InfluxQL for versions 1 and 2, SQL for version 3. Flux does not work.

```yaml
tabelle: luft_roh
art: rohdaten
quelle: messung
abfrage: abfragen/luft_roh.sql
neu_ab: time
ueberlappung: 60        # minutes
felder:
  time: zeitpunkt
  halle: text
  temp: gleitkomma
```

```sql
SELECT mean("temp") AS "temp" FROM "luft" WHERE time <= now() GROUP BY time(1h), "halle" fill(none)
```

In InfluxQL the tags behind `GROUP BY` are columns of the result too. Times arrive in UTC, as everywhere in the platform, and with millionths of a second; what is finer is cut off.

**Only new values.** A proposal has `neu_ab: time`, so each run asks for what is not older than the newest value here, and goes back 60 minutes for values that came late. Choose `ueberlappung` longer than a device can be without a connection, or its values from that time are missing here. A value that was written again within that time replaces the old one, because time and tags are the key of the proposed table. A point without one of the tags has an empty text there.

- **What InfluxDB deletes after its retention time stays here.** So the history can be longer than in the source. `--neu` is refused if it would lose rows.
- **Groups of time,** such as `GROUP BY time(1h)`: the last one is not complete yet. Go back at least as long as a group, so that the next run replaces it. Groups of which only a part would be read are left out.
- **Only some functions,** because a run reads only the last part of the time. With `neu_ab`, InfluxQL may use `COUNT`, `SUM`, `MEAN`, `MEDIAN`, `MODE`, `SPREAD`, `STDDEV`, `MIN`, `MAX`, `FIRST`, `LAST`, `PERCENTILE` and `DISTINCT` with `GROUP BY time(...)`, and functions of a single value such as `ROUND`. Others, such as `DIFFERENCE`, `INTEGRAL`, `TOP` and `fill(previous)`, and `LIMIT` are refused. Compute them in the `umrechnung`, or leave out `neu_ab`.
- **Clocks that are ahead.** One point from the year 2036 would hide everything that comes after it. So proposed queries end with `WHERE time <= now()`. Keep that in your own.

**Only reading.** InfluxQL could write with `INTO`. So that word and a `;` before the end are refused anywhere in a query, also in names, texts and comments.

**Names that do not exist.** InfluxQL says nothing about them. A wrong database or measurement stops the run if nothing comes, but a field with a wrong name is only empty.

**InfluxDB 3 Core** reads only about the last 72 hours in one query. For the first run, limit the query, for example with `WHERE time >= now() - INTERVAL '2 days'`, or raise `--query-file-limit` on the server until all is loaded. Later runs only ask for new rows.

**Averages.** Numbers with decimals are proposed as averages over time, because most are measured states such as a temperature. For a counter or an amount change `zusammenfassen`.

InfluxDB knows no transactions: tables of one run can differ by what was written meanwhile. A run stops and the old data stay if the answer ends too early.

| Version | Tried by hand |
|---|---|
| 1.8.10 | yes, without sign-in |
| 1.12.4 | yes, with user and password |
| 2.7.12, 2.10.3 | yes, with a token |
| 3.12.4 Core | yes, with a token |
| 3 Enterprise, InfluxDB Cloud, company proxies | **no** |

1 million points with two tags and two fields take 5 to 7 seconds until all tables are stored, and 1 second if nothing is new (versions 1.8, 2.7 and 3.12, one run each, 4-core cloud machine, 2027-01-02). The first run needed 0.9 GB of memory. The automatic tests use a stand-in that answers as these versions did.

### Files from the cloud

CSV, Excel and Parquet files can also come from Amazon S3, from services that speak its protocol (such as MinIO, Ceph, SeaweedFS, Cloudflare R2 or those of other providers) and from Azure Blob Storage. JSSDB lists and reads them, and never writes there:

```
jssdb app quelle    verkauf ablage s3://SCHLUESSEL@s3.eu-central-1.amazonaws.com/BUCKET/ORDNER     set up, asks for the secret key
jssdb app quelle    verkauf ablage azure://KONTO@KONTO.blob.core.windows.net/CONTAINER/ORDNER      the same for Azure
jssdb app quelle    verkauf ablage                                     patterns for the files there, with their number and size
jssdb app vorschlag verkauf "auftraege/*.csv" --quelle ablage          propose a model from the last one by name
```

```yaml
# in the file of a table with art: rohdaten
quelle: ablage
datei: "lager/jahr=*/monat=*/*.parquet"   # below the address of the source
felder:
  jahr: {typ: ganzzahl, aus_dateiname: 1}   # the first *
  monat_nr: {typ: ganzzahl, aus_dateiname: 2}
  filiale: text
  menge: ganzzahl
```

Everything said about [files and patterns](#files) holds here too: each file is a delivery and counts once, `lieferung: vollstaendig` takes only the last one by name, and `blatt` chooses a sheet. What is different:

- **Each part of the path may have one `*`.** What it stands for can be a column: `aus_dateiname: ja` or the number of the `*`. `vorschlag` turns folders like `jahr=2027` into columns and puts them into the key. In folders, capitals make a difference.
- **Only new files are fetched.** Each run lists the files that fit and fetches those whose size or tag (`ETag`) is new. With the same content as an earlier one, such as a copy under another name, a file does not count again. One that was changed is another delivery, and as in the project folder, rows of the old one stay unless the key replaces them.
- **Files deleted there stay here.** But a change to the description of the table reads all files anew. If some are gone by then, their rows are kept, and a column that they have cannot be changed or removed any more.
- **A file is stored on this computer only while it is loaded,** in a folder inside the database directory that nobody else may open. That takes room for up to 16 files at once, or for one large one.
- **If a transfer breaks off** or a file is replaced meanwhile, the run stops and the data stay as they were. Short failures are tried again first.

| Sign-in | Address | Secret |
|---|---|---|
| S3: access key | `s3://SCHLUESSEL@SERVER/BUCKET` | The secret key that belongs to it |
| Azure: shared access signature | `azure://KONTO.blob.core.windows.net/CONTAINER` | The SAS token, with `sig=` in it |
| Azure: application in Entra ID | The same with `?mandant=MANDANT&anwendung=ANWENDUNG` | The secret of the application |
| Azure: key of the account | `azure://KONTO@KONTO.blob.core.windows.net/CONTAINER` | The key. It can do everything, so take one of the others if you can |
| Public files | Without `SCHLUESSEL@` or `KONTO@` | None |

**Rights.** Give this access nothing but listing and reading: `s3:ListBucket` and `s3:GetObject`, in Azure the role "Storage Blob Data Reader" or a SAS with `r` and `l` for the container. The region is taken from the name of an Amazon server; for others `?region=...` sets it, and without it is `us-east-1`. Certificates, `--ca`, `--unverschluesselt` and storing the secret are as with databases. If the computer reaches the internet through a proxy, set `HTTPS_PROXY`.

**Limits.** Not possible are roles and temporary keys of AWS, compressed CSV files (`.csv.gz`) and files in an archive tier. More than a million files for one table are refused. New files come with each run, not with `alle_sekunden`. Deleting [a person](#the-data-of-one-person) does not touch files in the cloud: delete the person there too. Later runs leave them out here in any case.

**What it was tried with:** SeaweedFS (S3) and Azurite (Azure) on the same computer, with signatures checked, and listing a public bucket of Amazon. Not tried: a private bucket at Amazon, a real Azure account and a real sign-in with Entra ID. 5,000 small files and one of 164 MB with 6 million rows took 18.5 seconds in the first run and 0.13 in the second, when nothing was new (one run each, 4-core cloud machine, service on the same computer, 2027-01-02).

## What a run does

1. **Deliveries.** [Databases](#databases-as-sources) are read as described above. If a file of a `rohdaten` table is not in the database yet (told by a checksum, for workbooks of the values in the sheet), all its rows are appended, with the delivery number in `ladung` and the checksum in `pruefsumme`. A file that has come before is not loaded again, so nothing is added up twice; if others came after it, a warning says so. Columns that the model does not know are ignored; a missing one is an error. While the page runs, it remembers the checksum of a file as long as its size and time of change stay the same. On Windows this means that a file replaced by another of the same size, with the old time set by hand, is noticed only after the next start.
2. **Tables.** Every table with an `umrechnung` is filled, in the order in which they read each other. If it reads `rohdaten`, its query runs once per delivery, oldest first, and sees only that delivery. A `bestand` merges the results by key: a new value replaces the old one or is added to it. Two different values for one key in the same delivery are an error, because there the order means nothing, unless `reihenfolge` names a column that gives it.
3. **Plannings** get a table `<name>_journal` for entries. A run never changes what is in it.

**Wrong data.** A line of a file that does not fit, because a value has another type or a column is missing, stops the run. With `falsche_zeilen: aussortieren` it goes to the table `plattform_fehler` instead, with file line, column, value and reason, and the run continues with a warning. There is a limit of a million such lines in a file, and a line may have 16,384 columns and 16 MB, because these are in memory; a file beyond that stops the run. `regeln` are checked for every new or changed row of a table. A row breaks a rule if the condition is false; an unknown result (NULL) does not. The message counts the rows and shows one.

**All or nothing.** Everything is computed first and then stored in one step. After an error or a crash all tables are as they were.

**Only what is new.** The table `plattform_stand` remembers from which definition, deliveries and versions of other tables each table was computed. If only new deliveries have come, a table takes in just those. If its query or its columns have changed, it is computed anew from all deliveries. A table that reads only other tables [follows their changes](#following-changes). If nothing has changed, it is left alone. `--neu` computes everything anew; use it after changing tables of the platform with other tools. `vorschau` says for each table which case applies.

If the description of a file changes, such as its decimal separator, the delivery that the file still holds is read again.

A new column can be added to `rohdaten` later; old deliveries have no value there, unless the file still is the current one. Removing or changing a column is refused while old deliveries exist only in the database.

**The log.** The table `plattform_laeufe` gets a row for every run: `beginn` and `ende` (UTC), `anlass` (`Befehl`, `Seite`, `Zeitplan` or `Neue Zeilen`), `nutzer`, `ergebnis` (`in Ordnung`, `mit Hinweisen` or `Fehler`) and `meldung`. The row of a successful run is stored together with its data. A run that was killed leaves no row.

The table `plattform_schritte` says what each run did to each table: `lauf` (the `beginn` of the run), `tabelle`, `quelle` (file or database), `beginn`, `dauer_ms`, the rows `gelesen`, `neu`, `geaendert`, `entfernt` and `aussortiert`, the `zeilen` afterwards, `ergebnis` and `meldung`. Tables without news get no row. If a run fails, only the table where it failed has one, because nothing else was stored. A table that is read or computed as a whole counts all its rows as `neu` and those before as `entfernt`.

```
jssdb app laeufe verkauf               the last 20 runs, and how fresh each table is
jssdb app laeufe verkauf absatz_roh    the same for one table, with the rows that are set aside
jssdb app ausfuehren verkauf --tabelle absatz_roh    load this one anew, and compute what follows from it
```

The page **Ladeläufe** shows the same to everybody with `laden: ja`: the run that is under way with its progress, how fresh each loaded table is, and the last runs with what they did to each table. From there a run starts or a failed one is repeated, and a single table is loaded anew. The name of a table leads to its own runs and to the rows that are set aside, the first 200 on the page and up to a million in an Excel file. An open page follows a run by itself. The quiet looks for new rows (`alle_sekunden`) do not show while they run, only afterwards if they found something.

How fresh a table is: when it last changed, how far the column in `neu_ab` reaches, how many rows are set aside, and since when loading it fails. While `starten` runs, it has the database, so the command line cannot read it; use the page then.

About 10,000 runs and 20,000 rows of `plattform_schritte` are kept. Then the oldest go, except the last whole run and the last good step of each table. `jssdb app protokoll` shows only the runs that are left, too.

### Messages when something is wrong

Whoever looks after the data or the server can be told by mail or in a channel of Microsoft Teams:

```
jssdb app nachricht verkauf team teams                     asks for the address of the webhook
jssdb app nachricht verkauf it smtp://lader@mail.firma.de:587 --an it@firma.de,chef@firma.de --von jssdb@firma.de
jssdb app nachricht verkauf it --testen                    send a trial
jssdb app nachricht verkauf it --loeschen                  no more messages
```

A message goes out while `starten` runs, when

- **a run fails,** also one that somebody started on the page. A run of one table (`--tabelle`) does not count, one of an area is told with the name of the area, and a source that is asked every few seconds only after five minutes. With `wiederholen` nobody is told as long as another try follows, for an hour at most.
- **a run did not begin** 15 minutes after its time, or two hours if another one is still under way. For an area with times of its own the same holds, and the message names the areas that it waits for, two hours after its time. If the platform was not running then, the message comes with its next start, which makes up for the run.
- **the platform itself is in trouble:** a backup failed or there is none for 27 hours, a table is damaged, a disk is almost full, the certificate ends soon, or a renewed one does not work. See [watching the platform](#watching-the-platform).
- **data are too old.** `hoechstens_alt` in a table of `rohdaten` says how long it may stay without a change: `30 Minuten`, `26 Stunden` or `7 Tage`, at least 5 minutes and at most 365 days. The page and `jssdb app laeufe` show it, too.

**Once for each trouble, and once when it is over.** If the same comes back soon, it is told again after 15 minutes at the earliest, then after 30, up to 12 hours; after a calm day it counts as new. If a message cannot be sent, the page **Ladeläufe** says why, and it is tried again after 1, 2, 4 and up to 60 minutes.

**What is in it:** the project, the computer, the table with its file or source, and since when. No values from the data and no text of an error of a run, because that can quote a row. What is said about backups, files and the certificate has the text of the error, with paths and names of tables. The page shows those.

**Secrets.** What is used is only in `zugang/nachrichten.yaml` on each computer. Passwords and addresses of webhooks are neither in Git nor in backups nor in the protocol; the protocol, which backups contain, names server, sender and recipients of mails, so that `jssdb app einrichten` can tell what a restored project lacks. So a test server does not write to the people of the live one. Whoever knows the address of a webhook can write to its channel. The password or the address can also come from the environment variable `JSSDB_PASSWORT`.

**Teams.** In the channel choose *Workflows* and the template that posts to a channel when a webhook request is received, and copy its address. The old connectors (*Incoming Webhook*) were retired by Microsoft in May 2026. An HTTPS proxy is taken from `HTTPS_PROXY`.

**Mail.** `smtp://` asks for encryption before anything else and gives up without it, `smtps://` is encrypted from the beginning (port 465). `--ca DATEI` trusts another certificate authority besides those of the system. `--unverschluesselt` is for a server in the own network that wants no password. Microsoft 365 turns off signing in with a password for sending mail, for existing customers by default from the end of December 2026; use a mail relay of the company or Teams there. OAuth is not built.

**Not noticed:** the platform cannot tell anybody that it is not running itself. Let the monitoring of the server watch its port.

Tried with stand-ins for a mail server and a webhook, not with Teams or Exchange themselves.

### Schedule

`zeitplan.yaml` in the project folder says when runs start by themselves:

```yaml
taeglich: ["06:30", "18:00"]   # clock of this computer
alle_minuten: 15               # counted from the beginning of the last run
alle_sekunden: 10              # only new rows from databases and streams, 5 to 3600
```

One of them, or `bei_datei` below, is enough. Only `starten` follows the schedule, so the platform has to be running. A run that was missed while it was not is made up once, right after the start. Every run counts, whatever started it and however it ended: with `alle_minuten: 15` a failed one is tried again after 15 minutes. A change of the schedule takes effect with the next run or start. The page shows the last run and the next one.

**Areas have schedules of their own.** The same lines in `bereiche/NAME.yaml` start runs that load only this area, and there are more of them:

```yaml
bereich: logistik
taeglich: ["05:00", "13:00"]
wochentage: [mo, di, mi, do, fr]   # or monatstage: [1, letzter]
bei_datei: ja                      # also as soon as a new file is there
nach: [vertrieb, gemeinsam]        # but only after these were loaded anew
wiederholen: {hoechstens: 3, nach_minuten: 5}
```

| | |
| --- | --- |
| `taeglich`, `alle_minuten` | the clock, as above |
| `wochentage`, `monatstage` | on which days `taeglich` holds: `mo` to `so`, or 1 to 28 and `letzter`, the last day of the month |
| `bei_datei: ja` | a file of a table with `datei` is new or has changed |
| `bei_datei: daten/fertig.txt` | this file is new or has changed, whatever happens to others. For deliveries of several files: whoever sends them writes this one last |
| `nach` | areas that must have been loaded, without a failure since, after the last run of this one. Not for the whole project |
| `wiederholen` | a run that started by itself and failed is tried again, at most 10 times and after at most 60 minutes each. Whatever else starts a run begins a new count |

`zeitplan.yaml` takes all of them but `nach`, for the whole project. What belongs to no area gets its own times there, below `gemeinsam:`, for example master data before everything else:

```yaml
gemeinsam:
  taeglich: ["04:00"]
```

- **Triggers and a condition.** The clock and files are triggers, each of them is enough. `nach` is a condition that always holds: at 5:00 logistics waits until sales is done, also if that takes until 7:00. An area with `nach` alone starts as soon as all that it names are done, whoever started those. If one of them fails, it waits until that has worked. `pruefen` refuses circles, and areas to wait for that never start by themselves.
- **Order is only for sources.** Tables computed from others follow in the same run, across areas, without `nach`.
- **A run of the whole project counts for every area** if it worked. Runs of one table, files that somebody uploads and `alle_sekunden` count for none; an upload into an area with `bei_datei` is followed by a run of it, so that others can wait for that.
- **New files** are looked for every 5 seconds and have to stay as they are for 30 seconds, and on Windows nobody may be writing them. The clock, `nach` and `wiederholen` wait for that too, for an hour at most while the same file grows, and for 5 minutes if there are always others. Whoever starts a run by hand does not wait. If a sender pauses for longer in the middle of a file, its first part is loaded, and with the whole file once more; the run warns about that. Such a sender should write it under another name and rename it, or send a file that says it is done: `bei_datei: daten/fertig.txt` starts within seconds. What came while the platform was not running is noticed at its start. A file that was there when a run began starts no other one, also if that run failed: then `wiederholen` or a corrected file does. Files that are taken away start nothing. Sources in the cloud are not watched, use `alle_minuten`.
- **One run at a time.** If several are due, that of the whole project goes first, then the one whose time came first.

The page **Ladeläufe** lists under *Ladesteuerung* what starts each run, how the last one ended and what comes next, such as `wartet seit 05:00 auf Vertrieb`, with a button that loads one area now. `jssdb app laeufe` shows the same at its end. In the log the `anlass` is `Zeitplan`, `Neue Datei`, `Nach vertrieb` or `Wiederholung 1 von 3`.

**New rows within seconds.** `alle_sekunden` asks only [streams](streams.md), tables that follow [the log of a database](database-log.md) and the databases of tables with [`neu_ab`](#databases-as-sources), and only for new rows, then computes what follows from them. So it needs at least one such table. Everything else waits for the next whole run: files, [REST services](rest.md), copies of tables without `neu_ab`, and changes of the model. Give the project a whole run too, for example `taeglich`. The seconds count from the end of one look to the beginning of the next, so a slow source is not asked without a pause. The database needs an index on the column in `neu_ab`; otherwise it reads the whole table each time.

In the log these runs have the `anlass` `Neue Zeilen`. If nothing is new, no row is written, and runs one after the other that say the same share one, with the `beginn` of the first and the `ende` of the last. If the source cannot be reached, the page says since when, and the platform goes on asking.

Measured in the cloud (4 cores, 2026-12-31): 100 new rows from PostgreSQL into 3 million, with three tables computed from them, took 0.1 seconds from the question to the stored result.

People can enter plans during a run. They wait only while its results are stored.

### Following changes

A table that reads no `rohdaten`, only other computed tables, is not computed as a whole when some of their rows have changed. A run looks for columns that the query takes from the changed tables and passes on as they are, such as `kunde` and `monat` in

```sql
SELECT kunde, monat, SUM(betrag) AS betrag FROM einzeln GROUP BY kunde, monat
```

All rows of the result for one customer and month depend only on the rows of `einzeln` for the same ones. So the run computes just the combinations that occur in changed rows, and replaces them. The result is the same as that of computing everything; the tests compare both for joins, unions, window functions and subqueries. `vorschau` and `ausfuehren` say `100 Zeilen neu berechnet, 3 davon anders`. Rows that come out as before are left alone, and so are tables that read only those.

Everything is computed as before if

- no column is passed on, as in the sum of everything, a share of a total, `LIMIT`, or a grouping only by something computed. For a `bestand` it must be a column of the `schluessel`;
- a `kommazahl` is added up, because the last digits depend on the order. Use a decimal type for amounts;
- a table that is read was itself computed as a whole, or more than half of the rows would be needed anyway;
- the table reads `rohdaten` as well as another table that has changed.

## Reports and planning in the browser

`starten` serves a page on `http://127.0.0.1:4080` (`--port` changes that). It is not reachable from other computers unless you [open it to them](#for-other-computers). Until there are [users](#users-and-roles), every program and user of this computer can read and plan. Pages from elsewhere cannot, because the server checks where a request comes from.

**Pages follow what changes.** An open page asks every three seconds whether anything that it shows has changed: by a run, by an entry of somebody else, or in the model. Only then it gets the new values, only for the tiles, the report or the planning concerned. Filters, scroll position, folded lines and whatever somebody is typing stay. If somebody else changes the very value that you are typing, yours is refused with a message, as always. While text is marked in a report, it waits. A page in the background asks again once it is looked at. If the platform does not answer, the page says from when its values are.

A planning form shows the last `Merkmal` of the planning across and the others down. Each cell has the plan in the field and `ist` below. Every entry is saved when the field is left, and the answer brings all sums anew. New products or months are added by name.

- **Nothing is overwritten.** An entry adds a row to `<name>_journal`: version, `Merkmale`, the difference to the value before, the user and the time (UTC). The plan is the sum of the differences.
- **Sums can be entered too.** A new sum of a row, a column or everything is spread over the values below it, in one step and exact to the last digit. The shares follow the plan; where nothing is planned yet, `ist`; if that says nothing either, all get the same. In a new month or for a new product, which have no values yet, the shares are those of the other columns or rows. Deductions among larger values keep their share and their sign, but where negative and positive values largely cancel each other out, they count as saying nothing. The message says which way it was.
- **Months without values are not passed over.** If the last `Merkmal` is a month, a quarter or a year, the plan and `ist` count only if they cover the time that the sum fills: the one column, or all that `planen` and `erlaubt` name. A month without a value is a gap, unless the same rows had none in that month of the year before either while others had some. A row without a value is one if it had some in the year before. What would put a sum into another unit than the values that are there is not offered. Then nothing is saved: the page says what is missing and asks by what to spread. It proposes what covers the time, first the plan or `ist`, then `ist` of the year before, then the plan of that year, and otherwise the same for all. With neither plan nor `ist` the year before is used without asking if it covers the time. A year counts as covered if each of its months has a value in some row, since a product may well sell nothing in one of them. If `planen` or `erlaubt` leaves the months open, nobody knows which are missing, and a sum over them goes to those with values. `spread` in the crate refuses in the same way, so no other caller can pass over a gap; the command line has no command that enters sums, and Excel files and functions set single values.
- **A scenario** shows the version that it builds on plus its own differences, without a copy. If the value below changes from 100 to 90, a scenario that had made 120 of it shows 110. Scenarios can build on scenarios that stand above them.
- **Rückgängig** takes back your latest entry, a spread sum as a whole, and then the one before. It is refused if somebody has changed one of its values since. It writes new differences, so the journal keeps both. The page forgets what can be taken back when the platform stops.
- **Locks.** Whoever has a role with `sperren: ja` can lock a version, or single values of the last `Merkmal`, such as the closed months. Then nobody can enter anything there, and a new sum goes to the open values only. A scenario is not locked with the version that it builds on. The table `plattform_sperren` tells who locked what and when.
- **Approval.** With `freigabe` in the planning, whoever may change all of it can submit a version. From then on nobody can change it, by whatever way. Somebody with `freigeben: ja` in a role approves it or returns it with a remark, also later if it has to be opened again. Until then the person who submitted can withdraw. A scenario has an approval of its own, but goes on moving with the version that it builds on, so approve that first. The table `plattform_freigaben` keeps all steps.
- **Comments.** Choose a value and write below the table. A mark in the corner shows where comments are. Everybody who sees the value sees them, also while the version is locked. They cannot be changed or deleted, and stand in the table `plattform_kommentare`.
- **A draft** is a version with changes that only you see. Tick `Entwurf`, enter values and sums as usual, and publish everything in one step, or discard it. The values below stay live: if somebody else changes one, your draft moves with it, and publishing is refused once so that you look at the new sums first. What has been locked meanwhile stays in the draft. The journal keeps a draft as the version `plan/<user>`, so whoever reads that table with SQL sees it, and a sum over a version must name it exactly.
- **Excel.** `Als Excel-Datei` saves the form with its values, `ist` on a second sheet and formulas for the sums of the rows. Change the plan there, also with formulas, add lines or months, and `Excel-Datei einlesen` first shows every value that the file would change, now and new, and marks those that had none so far, because a name may be mistyped. Nothing is written until you agree; then everything is entered in one step, which `Rückgängig` takes back as one. Text instead of a number and a formula that no program has computed yet are refused, results with too many decimal places are rounded, and an emptied cell counts as 0. Lines that are missing in the file stay as they are, and so do gray columns, which are locked. If somebody has meanwhile changed a value that you changed too, theirs stays unless you tick yours in the list, which shows both. If the planning changes while you look at the list, nothing is entered and you see it anew. Rights, locks and allowed values hold as in the form. A file fits only the planning and version that it was saved from, or a draft of that version.
- **Several windows.** The page sends the value it had shown. If the plan has changed since, the entry is refused and the page shows the new value.
- **Ist-Werte übernehmen** starts a version with the values of `ist`. It is offered only while the version is empty or all 0.
- **Modell und Daten laden** does what `ausfuehren` does and reads the model again. Use it while the page runs, because the other commands that need the database cannot open it then.

- **Rows and columns with nothing but zeros** in the plan and nothing in `ist` are left out, such as a mistyped product whose entry was taken back.

A form is limited to 2,000 rows and 200 columns.

### Time of an entry

From a typed value to a form with new sums, without browser and network: 10 million rows of `ist`, 500 products, 12 months, median of 50 entries, two runs each on a shared 4-core cloud machine (2026-12-31).

| | JSSDB | DuckDB 2.0.1 |
|---|---|---|
| Sums of `ist` kept until the next run, as the page does it | 10 ms | 11 ms |
| All sums computed anew | 24 to 25 ms | 41 to 46 ms |
| Only checking and storing the entry | 3 ms | 6 to 7 ms |

Before [grouping by packed keys](decisions.md#experiments), computing all sums anew took 146 ms on this machine. Keeping the sums that cannot change still saves more than half of the time. The programs are `measure_planning.rs` and `measure_planning.py` in `crates/jssdb-platform/examples`.

Queries of reports, forms and rules that read a table of at least 20,000 rows and do more than filter and group it go through the [optimizer](optimizer-design.md#rewrites). A report over 5M rows with five small tables of master data (4 threads, cloud) took 15 instead of 112 ms with a filter on two of them, and about as long as before without a filter. What fills a table is run as it is written, because the order of its rows is kept.

### How many people it serves

Measured on 2026-12-31 with [measure_users](../crates/jssdb-platform/examples/measure_users.rs) on a shared 4-core cloud machine: 3 million rows, compressed table files, a memory limit of 1 GB for the platform, encrypted connections, everybody signed in with a user of their own. On average each person clicks every 8 seconds; the pauses vary. Four of five read: overviews with four tiles, and reports that they filter and drill down. One of five plans. Every page also asks for changes every 3 seconds. The program that plays the people ran on the same machine and took part of its time. Milliseconds until the answer was complete, median and 95th percentile, over 15 seconds; the time of the browser is not included. Memory is the most that the platform has held up to then; the rows of each half were measured one after another.

| | whole overview | report | entry in a planning | processor (of 400 %) | memory, at most |
|---|---|---|---|---|---|
| **People look at much the same** | | | | | |
| 200 people | 4 / 7 | 3 / 4 | 7 / 42 | 35 % | 262 MB |
| 200, while 150,000 changed rows are loaded | 5 / 24 | 3 / 10 | 9 / 49 | 42 % | 299 MB |
| 500 | 5 / 11 | 3 / 5 | 5 / 97 | 74 % | 331 MB |
| 500, while loading | 6 / 37 | 3 / 25 | 8 / 142 | 90 % | 386 MB |
| **Nearly everybody filters differently** | | | | | |
| 50 | 29 / 32 | 10 / 15 | 10 / 16 | 36 % | 190 MB |
| 200 | 31 / 55 | 11 / 27 | 7 / 54 | 134 % | 279 MB |
| 200, while loading | 31 / 55 | 11 / 41 | 8 / 51 | 149 % | 317 MB |
| 500 | **5,440 / 9,211** | 51 / 6,300 | 15 / 731 | 293 % | 328 MB |
| 500, while loading | **7,025 / 10,799** | 178 / 7,739 | 63 / 1,899 | 302 % | 418 MB |

The times vary with the load of the shared machine, most of all in the last two rows. So a machine with 4 cores serves 200 people with this much data, whatever they look at. With 500 it depends: if they all filter differently, it is too small. No request failed in these runs, and every accepted entry counted exactly once in the plan, also when several people changed the same cell: the first one wins, and the others see the new value.

**Over a longer time**, with 200 people who look at much the same: for 10 minutes without loading the platform held 99 MB throughout. With a run every 4 seconds, each with 150,000 changed rows, it held 88 to 104 MB between the first runs and 102 to 128 MB after 140 runs, when there were 24 million raw rows. What still grows is the kept answers, up to their limit of 64 MB. With 36 million raw rows and the limit of 1 GB a run needed 247 MB at most and 2 to 3 seconds. Three things made that so ([the first](decisions.md)): freed memory goes back to the system on Linux, a run reads the raw rows of the new delivery alone, and it finds out from the index of the table file where deliveries begin. Before, the platform passed 1 GB after three minutes with a run every 30 seconds and was ended by the system.

Everybody waits only while a run is stored, and that does not take longer with more raw rows: with 200 people and a run every 30 seconds the longest answer in 7 minutes took 0.19 seconds. With 36 million raw rows and runs one after another it took 0.25 seconds. Every few runs the log is folded into the table files. That happens [beside the work](storage-design.md#database-directory); before, everybody waited for it, 2.3 seconds in the same measurement. If more than 64 MB are written meanwhile, further entries and runs wait for its end.

- **What decides is the computing of reports.** It grows with the rows that a report reads. As many reports are computed at once as there are cores, and the others wait. Equal ones are computed once: an answer is kept until the data, the model or the day changes, for everybody who may see the same rows and figures. All kept answers together take at most 64 MB.
- **At most 512 connections at a time,** of them 256 from one address whose request has not been read yet or who have not signed in. Up to 1,024 more wait for a place, for example when a whole company behind one proxy signs in at the same moment. If the program may have fewer than 4,096 files open, only 384 wait; the service of the Linux package may have 65,536. Measured on 4 cores, with 800 files of the page asked for besides (400 in the case of 200 people): 200 and 400 sign-ins at once all succeeded in each of 12 rounds, within 2.9 and 4.3 seconds. With room for only 384, in some rounds with 400 up to a third of the files and 6 % of the sign-ins failed. Who has sent something goes first. A place gets free when a request has come from somebody who is signed in. For somebody who has sent something also a stranger from the same address makes room, after a second without a whole request, or after 5 while it is answered, such as while a password is checked. If more come than can wait, silent ones go first, and if that goes on for 2 seconds, it counts as a flood until a minute has passed without it: strangers from there then have a quarter of a second, and new ones take the places of those who have not sent a whole request. In this way people at the same address as an attacker still get their answers, in the tests after about a second, but a sign-in from there can fail. If all 512 are taken, strangers make room after a second, those who have been there longest first. A page needs one only while it asks for something.
- **Signing in** takes about 22 ms of one core and 19 MB for each person, because passwords are made slow to guess. All cores but one check them at the same time, as long as that needs at most a sixteenth of the memory. When 500 people signed in at the same moment, half of them were in after 2.6 seconds and the last one after 4.7. Whoever was already in opened a planning in 13 ms meanwhile. For one name passwords are checked one after another, so many tries at once do not get around the wait after five wrong ones.
- **Not measured:** more rows with many people, other machines, real browsers in this number, a slow network, and longer than an hour at a time.

## Users and roles

Without users nobody has to sign in, and whoever uses this computer may do everything. The first `jssdb app nutzer PROJECT NAME --rollen ROLE,ROLE` changes that: from then on the page asks for name and password. The command prints a random password once; people change it on the page. `--rollen` alone changes the roles of somebody, `--neues-passwort` replaces the password, `--loeschen` removes them. What they planned stays, also a draft that they never published and the views that they saved: whoever gets the same name later finds it, so give a name to one person only. All of this works while the platform runs and holds from the next request on.

Roles belong to the model and into Git, users to one computer and not into Git:

```yaml
rolle: vertrieb_nord
berichte: [absatz_bericht]   # or alle
planungen: [absatzplanung]   # or alle; to see and to change
ansehen: [kostenplanung]     # or alle; plannings to see only
verborgen: [marge]           # optional: figures that the role does not see
werte:                       # optional: only rows with these values
  region: [Nord]
  produktgruppe: [Obst, Gemüse]
laden: nein                  # ja: may load data and read messages of runs
freigeben: nein              # ja: may approve the plannings of which they see all
sperren: nein                # ja: may lock and unlock the plannings of which they see all
testdaten: nein              # ja: may fetch disguised test data, of all tables
hochladen: [absatz_roh]      # or alle: rohdaten for which the role may send files
```

- **What no role allows is refused.** The role `alles` always exists and may do everything.
- **`werte` limit the rows before anything is added up**, so a sum never contains hidden rows. All `Merkmale` listed must fit. Those from `stammdaten` work too. A row without a value is hidden.
- **A node of a hierarchy** in `werte` stands for all values below it: `werte: {organisation: [Produktion]}`. Whoever leads a unit sees what belongs to it.
- **Values from a table.** `werte: {organisation: {aus: zustaendig}}` takes the values from a table or `sicht` with the columns `nutzer` and the `Merkmal`, so one role is enough for all who lead a unit. Somebody without a row there sees nothing. Rows of a table with `gilt` count while they hold. With the key `[nutzer, gueltig_ab]`, where the second is a `datum`, each row holds until the next one, as in `stammdaten`. In any other table without `gilt` all rows count, also those with a later date.
- **Rights are those of today**, whatever `stichtag` a report shows: the tree, the `stammdaten` and the table with the values are read for today. Who leads a unit sees the past of what belongs to it now. Units that have left it stay hidden, also for the time when they were part of it.
- **Data can change rights.** If a role uses a hierarchy from a `tabelle`, attributes from `stammdaten` or `aus`, the next delivery can change who sees what, without a change in Git. Let only those deliver these tables who may decide about rights. With a `baum` in a file and values in the role this cannot happen.
- **Several roles add up.** Somebody sees a row if one of their roles allows both the report and the row.
- **Seeing more than changing** takes two roles, or one with both keys: with `planungen` and `werte` for one region and a second role with `ansehen` for all, somebody plans their region and sees the others beside it. Fields they may not change are fixed, and so are sums that contain one of them. A function computes only with the values that they may change.
- **`verborgen` hides a figure everywhere:** in reports, tiles, charts, exports, plan values and AICA's read access, together with every computed figure made from it, because that would give it away. A report sorted by it loses that order, and a planning of it cannot be opened. With several roles a figure shows only if a role that shows it covers all the rows of the roles that hide it. Three things it cannot do: a figure is hidden by its name, so hide a copy under another name too; whoever sees revenue and costs can work out the margin; and with `laden: ja` somebody reads the messages of runs and the rows that are set aside, which can contain any value.
- **`pruefen` refuses a role** whose `werte` name a `Merkmal` that one of its reports or plannings lacks, because it would be open what may be seen. `alle` leaves such reports and plannings out instead, so that a new subject in the project does not break the roles of another one, and `pruefen` gives a hint with their names. To show them, use a second role without these `werte`. A planning needs it among its own `merkmale` or in their `stammdaten`.
- **A changed role file counts from the next successful run on**, or from the next start. While the model has an error the old roles stay in force. To take a right away at once, change the roles of the person with `jssdb app nutzer`.
- **Ist-Werte übernehmen** and submitting need a role without `werte` that may change the planning. For `freigeben` and `sperren`, `ansehen` is enough.

Passwords are stored as Argon2id hashes. A new one needs 12 characters and must not be one that many people have. After five wrong ones a name has to wait, up to a minute, but only [at the address they came from](security.md#signing-in), so that a stranger cannot simply keep others out. A session ends after 12 hours, when the platform stops, and with a new password. People can also [sign in with the account of their company](#signing-in-with-the-account-of-the-company).

This protects the page, not the files: whoever can read the project folder can read the database with `jssdb sql`. `jssdb app bericht` shows everything, too. To go back to no users, stop the platform and delete the file `zugang/nutzer.yaml`.

### The administration in the browser

Who has signed in and has the role `alles` gets **Verwaltung** in the menu. It creates and deletes users, gives them roles and new passwords, and shows the state of the server, its backups, and which models were shipped to it and released on it. Everything it knows comes from the same places as the commands, `/health` and the messages. The state can be asked for (`/api/verwaltung/zustand`) also while the tables are damaged or somebody holds them.

It opens a way that only accounts on the server had before, so it has rules of its own:

- **Each change needs the password once more**, and a wrong one is counted as when changing one's own password and written into the protocol. A session that somebody took over cannot make a user.
- **Nobody changes themselves.** Since whoever changes something must still have the role `alles` at that moment, one administrator always remains, also if two delete each other at the same time.
- **Only local users change users.** For people with a company account the platform has no password to ask for. Roles of people from the company follow from their groups and are only shown.
- **One person must not become two** on a server where models are [released](#by-way-of-a-test-server). Names in `--freigeber` get neither created nor a new password there, and who may release cannot change users at all, unless `--auch-eigene` is given. Who may release is shown, and changed only on the server.
- **Roles are given, not edited.** They belong to the model.
- **What may this person do, and why?** A click on a name shows every report, planning and overview with the rows the person sees and changes, the figures that are hidden, and through which role; then what they do not see, with the reason. It is computed by the same code that guards the pages, with the model in force and the data of today, so also for `aus` and hierarchies. For people with a company account it takes the roles of their last sign-in and names the groups that give them. Looking changes nothing and needs no password. `/api/verwaltung/rechte?name=NAME` has the same as JSON.
- **Secrets go in and never come out.** Sources and messages can be set, tried and deleted. The page learns only whether there is a secret, and of a Teams webhook only that it exists. A new address needs the secret again, so that nobody sends a stored one to a computer of their own. Nothing is saved before the other side has answered.
- **An address is only an address.** One with `odbc:` names a driver, a library that the platform would load, so it is set only on the server; its password can be changed in the browser. Addresses for the metadata of cloud machines are refused. Other addresses in the own network are allowed, because most sources are there. So an administrator can find out which computers answer.
- **Whoever got the messages is told** when the browser changes or deletes where they go.
- **An update is only asked for.** See [updating](running-on-a-server.md#updating-the-program). It has to be allowed on the server first.
- **Only on the server** remain: who may release, addresses with `odbc:`, the company sign-in, the certificate, the secret for `/metrics`, restoring, and whether the browser may update.

What it cannot prevent: an administrator who gives somebody a new password can sign in as this person. The protocol shows it.

### Signing in with the account of the company

People can sign in with the account of their company: from an Active Directory in the own network, from Microsoft Entra ID, or from another provider that speaks OpenID Connect. Nobody has to be created here, because the groups there decide about the roles. `jssdb app anmeldung PROJEKT --einrichten` asks for everything, tries it, asks again with the answers so far as proposals if it does not work, and writes `zugang/anmeldung.yaml`; it needs a local administrator first. The file can also be written and changed by hand. For an Active Directory:

```
art: active-directory
server: [dc1.firma.local, dc2.firma.local]   # the next one is asked if one does not answer
basis: DC=firma,DC=local                     # where people and groups are searched
konto: jssdb-leser@firma.local               # an account that may only read
ca: firma-ca.pem                             # optional: the authority of the company, beside this file
name: sAMAccountName                         # optional, or userPrincipalName: what people are called here
pruefung_minuten: 15                         # optional, 1 to 60
gruppen:
  JSSDB Vertrieb: [vertrieb_nord]            # name of a security group, or its distinguished name
  JSSDB Leitung: [alles]
```

```
jssdb app nutzer    verkauf notfall --rollen alles   a local administrator, without whom nothing starts
jssdb app anmeldung verkauf --geheimnis              asks for the password of the account, or the secret of the provider, tries it and keeps it
jssdb app anmeldung verkauf                          whether it works, groups that do not exist, who has signed in
jssdb app anmeldung verkauf anna                     which groups and roles somebody has
```

For **Entra ID** there is a [guide in German](anmeldung-entra.md). For **another provider**:

```
art: oidc
aussteller: https://sso.firma.de/realms/firma     # as the provider calls itself (issuer)
anwendung: jssdb                                  # client id; with a secret, for the authorization code flow
seite: https://jssdb.firma.de                     # where people open the platform
bereiche: [groups]                                # optional: more scopes than openid and profile
name: preferred_username                          # optional: the claim with the name
gruppen_feld: groups                              # optional: the claim with the groups, in the ID token
knopf: Mit dem Firmenkonto anmelden               # optional: text of the button
gruppen:
  Vertrieb: [vertrieb_nord]
```

The provider has to know `https://jssdb.firma.de/anmeldung/zurueck` as the address to send people back to. `ca` and `pruefung_minuten` are as above. What follows holds for all of them, unless it says otherwise.

- **Providers** get people through their browser, with PKCE, and the platform never sees a password. It checks signature, issuer, audience, time and nonce of the ID token. The name `email` is taken only if the provider says that it has checked the address. **People must not be able to change the claim in `name` at the provider themselves:** rights in tables hang on it, and Keycloak, for example, can allow it. Names of groups count with their capitals. To be asked again later, a provider has to give a refresh token; otherwise people sign in again after about an hour. If it then answers without a new ID token, they sign in again after `pruefung_minuten`. `ausliefern` needs a local user, because it sends a password.
- **Encryption of the directory.** Only LDAPS (port 636, or `server: dc1.firma.local:PORT`), with a certificate that this computer or `ca` trusts. The directory checks the passwords; the platform does not keep them.
- **Groups within groups** count in an Active Directory, as Windows counts them. A provider decides itself what it sends. Several groups add up like [several roles](#users-and-roles). Whoever has none of the groups is refused, and with a provider the message names those that it sent. Keycloak sends none before a mapper *Group Membership* is added to the client, and with *Full group path* it writes `/Vertrieb`.
- **Everything else stays as with local users:** limited rows, hidden figures, `aus` a table with the column `nutzer`, and the log, all by the name of the person.
- **Leaving the company or a group** counts after `pruefung_minuten` at the latest, also in an open session: the platform then asks the directory again. A blocked, expired or deleted account and another name end the session, and in an Active Directory a new password, too. A new sign-in is refused at once. A change of `gruppen` counts from the next request on, so removing a group there is the quickest way for all in it. With another `basis` or `aussteller` everybody has to sign in again; other lines count from the next question to the directory on.
- **If the directory does not answer,** nobody can sign in with it, and whoever is signed in can go on for about an hour after the last answer. Local users are not affected: at most 16 requests at a time wait for the directory, 10 seconds at most, and then nobody asks for 20 seconds. Keep the password of the local administrator where it can be found without the platform.
- **A name belongs to one person.** Who has signed in stands in `zugang/personen.yaml` with the identifier that the directory never gives twice. Somebody else who gets the same name later is refused, because drafts and rights in tables hang on it. `jssdb app anmeldung PROJEKT NAME --loeschen` gives it free. A name that a local user has cannot come from the directory, and the other way round.
- **The log** has the first sign-in of everybody, changes of their roles and changed lines of `anmeldung.yaml`.
- **Another directory** has other identifiers for the same people. After such a change stop the platform and delete `zugang/personen.yaml`, or everybody is refused.
- **Wrong passwords** in an Active Directory make a person wait here, whichever of their names they type, and wherever the tries come from: otherwise strangers could make the directory lock the account. A browser in which the person has signed in during the last 180 days still gets in. The directory counts them too, and may lock the account.
- **Secret.** The password of the account is in `zugang/anmeldung-geheimnis.yaml`, on Linux readable only for the owner. Backups leave it out: run `--geheimnis` again after restoring, see `jssdb app einrichten`.

Tried on 2026-12-31 with Samba 4.19 as the Active Directory and made-up people: groups within groups, a second server when the first one hangs, blocked accounts, changed groups and passwords. With Keycloak 26 as the provider, in a browser: signing in, a refused person, a code in another browser or used twice, a blocked account, a changed group, and another account after signing out; there also `--einrichten` with typical mistakes: unknown certificate authority, wrong address, client id or secret, a missing redirect address, and no groups. **Not tried:** Entra ID, an Active Directory of Microsoft, and one with several domains; people and groups must be in the domain of `basis`.

### Who changed what

**Protokoll** on the page, for people with the role `alles`, and `jssdb app protokoll PROJEKT` list who changed what and when:

- **Rechte:** users created, deleted or given other roles, new passwords (never the passwords themselves), changed lines in `rollen/`, and what the [company sign-in](#signing-in-with-the-account-of-the-company) changes.
- **Modell:** [releases](#by-way-of-a-test-server), and every changed line of the model, from the run on that put it in force. Shipping counts as such a run, starting the platform too.
- **Daten:** runs, [files sent to the server](#sending-files-to-a-server), sources of data set up, changed or deleted, and restored backups.
- **Planung:** changed values per entry, locks, submissions and approvals. Private drafts stay out until they are published.
- **Zugriffe:** who signed in or out, wrong passwords for names that exist, exports, templates for Excel, rows set aside that were fetched, and what was refused. The line for a name that does not exist leaves it out, because people type passwords there. Kept for 365 days, or as `--behalten DAYS` says.

A change of users or sources that cannot be written down does not happen. If the change of a model cannot be written down, the run says so. On the command line the name is that of the account on the computer. Nobody can change the list on the page, and AICA's read access does not show it. But it consists of files, `zugang/protokoll.jsonl` and `zugang/zugriffe.jsonl`: whoever can write to the project folder can change them, and whoever edits `zugang/nutzer.yaml` by hand leaves no line. Looking at a report leaves none either, and so do most commands on the server itself. Backups contain it. While the platform runs, the command shows only what is in the file; the page shows everything.

**Seals.** Each line has a number, a seal (SHA-256 of its content and a random salt) and a chain value over the seal before. `jssdb app protokoll PROJEKT --pruefen` finds lines that were changed, moved or removed from the middle. Alone this does not stop somebody who can write the file: they can compute everything anew, or cut off the end.

**Passing it on.** That is what a copy elsewhere is for:

```
jssdb app protokoll verkauf --weitergeben syslog+tls://logs.firma.de:6514 [--ca DATEI]
jssdb app protokoll verkauf --testen                     send one line now
jssdb app protokoll verkauf --pruefen empfangen.log      compare with what arrived there
jssdb app protokoll verkauf --datei alles.log                     write everything into a file instead
```

- **Format:** syslog messages (RFC 5424) over TLS (RFC 5425), with the line as JSON. `syslog+tcp://` needs `--unverschluesselt`. Lines go out within seconds while the platform runs.
- **Every line arrives at least once,** sometimes twice after a broken connection; `--pruefen` knows that. Plannings and runs are in tables and go out too, without a seal.
- **If the other system is away** lines wait in the file. After 15 minutes this is a [problem that is reported](#messages-when-something-is-wrong), and also shown by `/health` and `/metrics`.
- **Not in backups** is where to, so that a copy does not send as if it were the server. A restored project goes on with numbers that the other system already knows with other contents; `--pruefen` shows these as differences from that moment on.

### The data of one person

```
jssdb app person verkauf kunde=4711 "Erika Muster" erika@beispiel.de      where something is
jssdb app person verkauf kunde=4711 "Erika Muster" --datei auskunft.xlsx  all of it
jssdb app person verkauf kunde=4711 "Erika Muster" --loeschen             what deleting would change, then with --ja CODE
jssdb app person verkauf https://server --nutzer chef kunde=4711 ...      while the platform runs, role alles
```

Over the network deleting needs the password of a user of JSSDB with the role `alles`; an account of the company is not enough.

This says what the program does. Whether that is enough for a law is not for a program to say.

**Who is meant.** `merkmal=WERT` covers every column that holds this `merkmal`, also under other names in `Rohdaten` if the model takes it from there unchanged. `tabelle.spalte=WERT` is one column, `nutzer=NAME` somebody with access. Everything else is looked for as whole words in all texts, without regard to case, order of first and last name, and `ä`/`ae`. A number is found in texts only next to the name of its `merkmal`.

**Where it looks.** All tables, also journals, drafts, comments, saved views, rows set aside, messages of runs and tables that left the model; both files of the protocol; users and people of the company sign-in; every file of the project.

**Deleting** computes everything in memory first and stores it in one step:

- Rows with the key go, from `Rohdaten`, plannings and comments, and what follows from them is computed anew. In other rows, texts get `gelöscht 1` in the place of the name. If the person would still be in a table afterwards, nothing is deleted and the message says where.
- **`--summen-behalten`** keeps the rows: keys become `gelöscht 1` or `-1000001`, and columns of `Rohdaten` that have values of nobody else are emptied unless the model computes with them. The preview lists those that keep their values; `--leeren tabelle.spalte` empties them too.
- **Files:** CSV deliveries are written anew without the person, byte for byte as before otherwise. Excel and Parquet files are deleted if the database has their rows, and so is a CSV file of which only lines would be left that cannot be loaded. Files of the model and others are only named, for you to change. Uploads that wait are deleted.
- **The database** is written into new table files, the log is emptied, and the copies from before a change of format (`format-1`, `format-2`) are deleted.
- **Protocol:** lines that name the person lose the name and their salt, but keep seal and chain, so `--pruefen` still works and says how many lines were blacked out. Compared with the copy of another system it lists them: only there stands what they said, so only there somebody can see whether they named the person.
- **Cut off,** by a crash or because a file cannot be written, a deletion goes on at the next start or load. Until it is finished nothing is loaded from files, because files and tables may not fit together; reports and plannings work. A delivery that somebody replaces meanwhile stays as it is, and the protocol names it.
- **The last user** with the role `alles` and a password of JSSDB cannot be deleted.

**Later.** `zugang/geloescht.json` has an HMAC-SHA256 of each value, with the secret in `zugang/geloescht.schluessel`. With it runs leave out the person in later deliveries, and restoring leaves them out of older backups. Whoever can read both files can test a guess. A key stays taken: somebody who comes back needs another one.

**Backups.** Those that `--sicherungen` and `--zweite-sicherung` make lose the person 14 days after the deletion: older full copies are deleted however few there are, and points end after 14 days anyway. One full copy always stays, so if all backups have failed since, it has the person for longer.

**Not reached** are backups and copies made by hand, `vor-update` and `neuer-stand` of the [Linux package](running-on-a-server.md), projects put aside in an emergency, earlier exports, test data on other computers, the history of Git, the sources outside, the system that receives the protocol, spellings that you do not give, and blocks of the disk until they are written over. Whoever knows other things about a person can perhaps still recognize what remains with `--summen-behalten`.

## For other computers

```
jssdb app starten verkauf --adresse 0.0.0.0 --port 443 --zertifikat kette.pem --schluessel schluessel.pem
```

Without `--adresse` only this computer can connect. Any other address is refused unless there are a certificate and users, because passwords and data cross the network. There is no unencrypted port beside it.

- **Certificate.** Two files in PEM format: the certificate followed by the ones that lead to its root, and the key. They come from the authority of your company or from a public one, such as Let's Encrypt. `starten` does not make one itself, because browsers warn of such certificates and people would learn to ignore that. A renewed certificate is used from the next connection on, without a restart. If it cannot be read, the old one stays in use and the platform writes the reason to its log.
- **Encryption** is TLS 1.2 or 1.3 by [rustls](https://github.com/rustls/rustls).
- **Only the platform** listens there. The server of the database and its PostgreSQL port stay on 127.0.0.1.
- **For a company network or a VPN.** The page [answers up to 512 connections at a time](#how-many-people-it-serves) and has not been examined by outside security testers, so do not put it on the open internet. What was examined, known gaps and the limits for strangers: [Security of the platform](security.md).

## Watching the platform

`src/watch.rs` is a board to which each part of the platform reports: `fine`, `wrong` with a text for people, and `expect` with the time after which silence is a trouble of its own, because what hangs never fails. Messages, `/health` and `/metrics` all read it.

| Watched | How often | A trouble if |
|---|---|---|
| `sicherung` | after each daily backup | it failed, or the last good one is older than 27 hours |
| `sicherung_laufend`, `sicherung_zweite` | every 10 minutes, for the first and the second folder | three attempts in a row failed, or there was none for 30 minutes |
| `datenbank` | at the start what was not read by opening, then all table files every day, every hour while one is damaged | a checksum is wrong or a file cannot be read; also if the platform cannot open the database at all |
| `speichern` | every 5 seconds | a write failed and could not be taken back |
| `platte`, `platte_sicherungen`, `platte_zweite_sicherung`, `platte_zwischenstaende` | every 5 seconds | less than 10 % or 20 GB is free, whichever is less, or `--frei-mindestens` (not for temporary files); folders on the same disk count once; over with a fifth more room |
| `zertifikat`, `zertifikat_dringend`, `zertifikat_neu` | every 5 seconds | it ends in 30 days or a quarter of its time, whichever is less; in 3 days; new files do not work for 10 minutes |
| `protokoll` | while lines wait, if it is [passed on](#who-changed-what) | the other system has taken none for 15 minutes |
| `loeschung` | at the start and with each load | [deleting a person](#the-data-of-one-person) could not be finished, and nothing is loaded from files until it is |

- **`GET /health`** needs no sign-in and says `ok`, `warnung` (both 200) or `fehler` (503: a damaged table, or nobody could work with the tables for two minutes). Those who may read the numbers also get `probleme`. It answers without the lock on the tables, so also when they hang.
- **`GET /health/live`** is 503 only if the platform hangs. Use this one where a failed answer leads to a restart, because a damaged small table keeps the platform from starting. While a run is stored, both wait two hours instead of two minutes: writing large tables anew, as the first run, `--neu` and shipping a model do, keeps the tables from everybody else until it is done. `/health` says `warnung` after two minutes of that, and `/metrics` does not answer meanwhile, so the rule `JSSDBNichtErreichbar` can set off an alarm.
- **`GET /metrics`** has the text format of Prometheus. It wants the secret of `jssdb app ueberwachung PROJEKT --neu` as `Authorization: Bearer ...`, or somebody signed in who may load. `zugang/ueberwachung.txt` has only its fingerprint. Names of tables are in there, values are not.

Settings for Prometheus are in `packaging/linux/ueberwachung`. Tried on 1 January 2027 with Prometheus 3.5 on the same machine: a disk of 100 MB that was filled was told after 6 seconds, and a killed or frozen platform set off the alarm after 29 and 40 seconds. What is not watched: the log between two starts, and whether a full copy of a day is still readable later. Points are read again.

## When a newer version is out

`starten` asks GitHub once a day whether a newer version of JSSDB is published. If so, a link to its changes and files stands on the page, for people with the role `alles` and while nobody signs in, and a line in the log. Nothing is downloaded or installed, unless an administrator [asks for it](running-on-a-server.md#updating-the-program).

GitHub sees the address from which the computer reaches the internet and the word `jssdb`, but not which version runs, and nothing about the project. Without a way to the internet nothing happens and nobody is told. A proxy is taken from `HTTPS_PROXY`. `--ohne-versionshinweis` switches it off.

## Backups

```
jssdb app sichern          verkauf E:/sicherungen                    make a backup now
jssdb app starten          verkauf --sicherungen E:/sicherungen --zweite-sicherung //rechner2/sicherungen
jssdb app staende          E:/sicherungen/verkauf-laufend            list the points
jssdb app wiederherstellen E:/sicherungen/verkauf-laufend verkauf --zeitpunkt "2027-01-31 10:15"
jssdb app wiederherstellen E:/sicherungen/verkauf-2027-01-31-020000 verkauf
jssdb app probe            E:/sicherungen/verkauf-laufend D:/platz   restore, compute all reports, delete
```

There are two kinds: a full copy of every day, and a point every 10 minutes that saves only what has changed.

### Full copies

A backup is a folder with the whole project: model, deliveries in the project folder, users, and all tables as they were at one moment. It is itself a project, and `wiederherstellen` copies it to a folder that does not exist yet. The passwords of [databases](#databases-as-sources) and messages of [MQTT](streams.md) that no run has stored yet are left out, and so is the key that signs [releases](#by-way-of-a-test-server). Both ways the copy is read again and compared with its checksums and numbers of rows before it gets its name, so a folder without `.unfertig` at the end is complete.

**What is missing after restoring.** Sources, messages and the secret of the company sign-in belong to one computer and are not in a backup. `wiederherstellen` lists those that the model needs or the protocol knows, each with the command that sets it up; `jssdb app einrichten PROJEKT` shows the list again, also for a project that came through Git. Addresses come from the protocol, never passwords. The options of `starten`, such as the certificate, are not known there.

- **While the platform runs,** `sichern` cannot open the database; use `--sicherungen`. The first backup is made at the start unless the last one is less than a day old. People go on working meanwhile. After a failure it is tried again every hour, and those who may load see the error on the page. No backup is made of a damaged table; the older ones stay.
- **The last 14 stay.** Older ones are deleted, but only folders named like a backup of this project whose `sicherung.txt` contains its full path. So projects of the same name can share a folder. After a project has moved, its older backups are neither counted nor deleted.
- **Put them on another disk or computer.** They contain all data and the hashed passwords, unencrypted, so not everybody should be able to read that folder.
- **Not included** are the `.git` folder and files that the model or the certificate need from outside the project.

### Points every 10 minutes

`--sicherungen` also keeps the folder `verkauf-laufend`, and `--zweite-sicherung` keeps the same in a folder on another computer. A project that lies elsewhere and has the same name gets `verkauf-laufend-2`. The format is described in `src/points.rs`.

- **A point is the whole project at one moment.** Files are cut into pieces of about 1 MiB where their content says so, and each different piece is stored once. So a large table that was computed anew with a few other rows costs little. If nothing has changed, there is no new point.
- **How much can be missing.** A round begins every 10 minutes, and a point counts when it is written. So it is at most 15 minutes as long as writing one takes less than 5. The first one saves everything and can take longer.
- **How long they stay.** All points for 48 hours, then the last one of each day for 14 days. Once a day pieces that no point needs are deleted. At most two points go in each round, so a clock that is wrong for a while does not cost all of them. Points made meanwhile keep the wrong time.
- **Damage.** The blocks of the tables are checked while they are copied, so a damaged table gets into no point. Every piece is read again about once a day, and all points are compared with the pieces that are there. What is damaged, gone or cannot be read is stored anew if the project still has it, and is reported. A point that stays incomplete is renamed to `.kaputt`, so that nobody relies on it. Restoring checks every file and refuses if one is wrong.
- **The second folder has a thread of its own,** so a network drive that hangs does not stop the first one. It is refused while it is on the disk of the project, of the first backup or of the system (on Linux `/`, `/var`, `/home` and `/tmp`, on Windows the drive from which it was started), because then the other computer is most likely not mounted. An empty folder on some further disk of this computer is not recognized.
- **One folder for each server.** Two servers with the same path and name of a project would mix their points in a shared folder. The one that started first notices it, stops saving there and reports it. That is also what an old server does that still runs after the project has moved.
- **Failures** are tried again every minute and told after the third in a row, or if there was no point for 30 minutes.
- **Left out** is the same as in a full copy. A point that is made while a model is shipped goes back to the old model when it is restored.

`probe` restores a backup of either kind into a folder of its own below the one that is named, checks every file, opens the database, computes every report and deletes the folder. It needs as much room as the project. It changes neither the project nor the backup.

**Measured** on 1 January 2027 on a cloud machine with 4 cores and a local disk, with a project of 10.6 GB (90 million rows, a delivery of 3.9 GB, a file of 3.7 GB that cannot be compressed):

| | Time |
|---|---|
| First point | 29 s, 32 MB of memory |
| Restoring on an empty disk, nothing in memory | 27 s |
| `probe` with the sum of 90 million rows | 29 s |

Over a network the speed of the line decides: 10 GB take at least a minute and a half with 1 Gbit/s. That was not tried, and neither was Windows with a network drive. Losing a whole server is described in [running on a server](running-on-a-server.md#what-was-tried-with-a-lost-server).

## Developing with AICA

[AICA](https://github.com/Exc3pt10n/ai-code-assistant) finds the two parts of the guide in `.agents/skills` by itself and asks once for each whether it may use it, and again whenever `jssdb app anleitung` has changed it. `jssdb` must be in the search path (`PATH`), because AICA calls it like any other command.

- **Undo in AICA takes back the model, not the data.** The database is left out, so entries of others stay. The next run computes what the older model needs. A file in `daten` is taken back too if Git does not ignore that folder.
- **`zugang` and `datenbank` are closed to the model** since AICA 0.60.0, also when its JSSDB plugin is switched off. This is no sandbox: a script that the model writes and starts can still reach both, and a database elsewhere (`--data`) is not recognized. Older versions close neither. So do not work on a project with real users in it: develop in one project and [ship](#shipping-to-a-server) to the other.
- **The plugin** that comes with 0.60.0 runs `pruefen` after each change and has tools for proposal, preview, run and report. It asks before every run.
- **Tried** with AICA 0.60.0 on Windows and a local language model (muse-glimmer-1.5 in Ollama): from one sentence that names three files and three figures, it built model, reports and a dashboard, in 3 to 5 minutes including its questions. All sums by month, article, customer and cost centre were those computed apart from JSSDB. These were two sets of made-up files and few runs; other models may do worse. AICA 0.60.0 does not list Excel files in its overview of a project, so once the model said one was missing. `vorschlag` therefore names what else lies in the folder.

### Read access (MCP)

`jssdb app mcp` lets an assistant look at a project through the [Model Context Protocol](https://modelcontextprotocol.io), over standard input and output. It works with AICA and other programs that start such servers. How much it gives out is up to who sets it up:

| Started with | Tools |
|---|---|
| nothing | `modell`: overview of all parts and the mistakes in them. `suche`: what fits a wish. `verwendung`: what depends on a part. `datei`: the text of one model file |
| `--rollen vertrieb` | also `bericht`, with the reports and rows that the [role](#users-and-roles) allows |
| `--rollen alles` | also `tabellen` and `abfrage`: one `SELECT` on any table, for at most 45 seconds |

**Setting it up in AICA:** `vorschlag` and `anleitung` write a `.mcp.json` for the first line of the table, unless there is one. AICA shows it under Einstellungen → Erweiterungen → MCP-Server, and it counts once you accept it there. For data, enter a server there yourself with the command `jssdb` and the arguments `app mcp C:\Projekte\verkauf --rollen vertrieb`. The path must be complete, because AICA starts such programs in a folder of its own. AICA asks before every call unless you allow a tool for good.

- **Whatever a tool returns goes to the language model.** If that runs in the cloud, so does the data. Without `--rollen` the database is not even opened; but model files can contain values too, such as the `werte` of a role or a constant in a query.
- **Never given out:** `zugang/`, deliveries in `daten/`, files that do not belong to the model, the names of users in the tables of the platform, and drafts. Names of people in your own data are data like any other.
- **It cannot write.** Only `SELECT` is understood, and the files of the database are opened for reading.
- **It does not lock an assistant in.** One that may also read files or run commands gets everything with those, `jssdb sql` for example. The roles count for assistants that have only this access.
- **Not while the platform runs.** `starten` keeps the database to itself, so then only `modell`, `suche`, `verwendung` and `datei` answer. The other way round, a command can fail with "the database is open elsewhere" in the moment in which a tool reads the tables.
- **Every call reads the whole database.** Answers end after 18,000 characters, with a note.

## Shipping to a server

How to set one up, update it and get it back is described in [running on a server](running-on-a-server.md).

```sh
jssdb app ausliefern verkauf https://server.firma.de:4080 --nutzer chef                          # only show
jssdb app ausliefern verkauf https://server.firma.de:4080 --nutzer chef --ja 19f229e479112b4f    # do it
```

The first command sends the model to the server, which checks it, computes it with its own data and answers which files and tables would change. Nothing is stored. The second one, with the code from that answer, does it: the server makes a backup, puts the files in place and computes the tables. If the model here or on the server has changed since the preview, it refuses. If the run fails or the computer stops in the middle, the old model stays; after a stop, `jssdb app starten` brings it back, and until then the other commands refuse the project.

- **Only a commit.** The project must be in Git without open changes. The log of runs on the server names the commit.
- **Several developers:** every shipping replaces the whole model, or the whole [area](#areas). The preview names the commit that runs on the server and who shipped it. If the server has a file in a version that is in no commit up to yours, it warns: somebody else has shipped it, and you have not pulled it, or you go back. It does not refuse. The warning needs the new version on both sides, and compares contents with the history in Git, so a clone without the whole history can warn for no reason.
- **What is sent:** the files `.yaml` and `.sql`. Deliveries go along only if they are named, each with `--lieferung DATEI`. That is for the first file of a new table; [for tables that are there](#sending-files-to-a-server) it needs no shipping. The files must lie in the project, where the model looks for them. Database, users and plan values belong to each computer and stay there.
- **What the server needs:** a project folder, which may be empty but for its users, the deliveries of the model, its own [databases](#databases-as-sources) if the model names some, `--sicherungen`, and a user with the role `alles`. Without users nobody can ship.
- **What it can reach:** a model can load every file in the project folder except those in `zugang` and `datenbank`, and send any query to the databases set up on the server. Keep the key of the certificate and other secrets outside.
- **Password:** asked for, or taken from the environment variable `JSSDB_PASSWORT`. It is only sent encrypted, except to the own computer.
- **Own certificate authority:** `--ca DATEI` trusts the certificates in that file instead of those that the system trusts.
- **The way back:** check out the earlier commit and ship it. Plan values entered since then stay. The backup is for the case that the data is wrong too; it goes back to a new folder, without what was entered later.

### By way of a test server

Without any settings whoever may ship to a server does so directly. `jssdb app transport PROJEKT` changes that for each server, where the project lies. The settings are in `zugang/transport.json` and not part of the model, so nobody can ship other ones.

```sh
jssdb app transport verkauf --freigeber tina,max                      # test server: who may release, prints its key
jssdb app transport verkauf --nur-freigegeben KEY                     # live server: take only what that one released
jssdb app freigabe https://test.firma.de --nutzer tina                # what runs there and whether it is released
jssdb app freigabe https://test.firma.de --nutzer tina --ja c5b8cf7ecb994b5a --datei freigabe.json
jssdb app ausliefern verkauf https://server.firma.de --nutzer dora --freigabe freigabe.json
```

- **A release is a signed file** (Ed25519). It has the SHA-256 checksums of all files of the model that runs on the test server, and of each [area](#areas), the commit, who shipped and who released it. The live server compares them with what it is sent. It needs neither a connection to the test server nor the word of whoever ships, and no particular Git host. The name of the commit is only what whoever shipped has sent, and could be a wrong one; the checksum decides, and the page and the command show every changed line since the last release, the first time all of them. Line ends of Windows make no difference.
- **What can be released** is only what was shipped to the test server and computed there. If somebody changed files on the server by hand, or the service stopped before the shipping was written down, it has to be shipped again, and all of it, not only an area. The same holds once after the settings are made.
- **Who:** the users named in `--freigeber`, whatever their roles. They can only be changed on the server itself. Nobody who has shipped there since the last release can, before the first one nobody who ever did, also if others shipped on top of it, unless `--auch-eigene` is given. For an area those count who changed it, also through a query that two areas share. People with `alles` see the page and can fetch releases.
- **Areas:** a release of everything also holds for each area. One of an area holds only for it, with `--bereich`. If what all areas share is different on the live server, the preview warns, because nobody has tested that combination.
- **The way back** is a state released earlier, with its file. The preview says so. A release cannot be withdrawn and does not expire. After `--neu`, a new key, old releases are worth nothing once the live server knows the new one.
- **Emergency:** `--notfall KENNUNG --grund TEXT` on the live server lets through the one state with this sign, which the preview shows, once and for four hours.
- **The secret key** is in `zugang/transport.schluessel`, is not in backups, and no model can read it. `jssdb app einrichten` tells if it is missing after a restore.
- **Several steps:** a server can have both settings, for one more stage in between.
- **Limits:** whoever can write to the project folder of a server, as its administrator, gets past all of this. Settings, releases and emergencies are in the [protocol](#who-changed-what), on the command line with the name of the account there. Deliveries sent along are data and not part of the release. Settings that cannot be read let nothing in.

## Sending files to a server

A new delivery need not be copied to the server by hand. On the page it is **Dateien hochladen**, for everybody with a role that has `hochladen`, and on the command line, without a project on this computer:

```sh
jssdb app hochladen https://server.firma.de absatz_roh absatz_2027.csv --nutzer bea                          # only show
jssdb app hochladen https://server.firma.de absatz_roh absatz_2027.csv --nutzer bea --ja 8c1f0e5a7d3b2946    # do it
```

The server computes what a run with this file would change, with the same checks as for a file that lies there: columns, values, rules, rows that came before, unknown names. Only with the agreement the file goes to its folder and the run begins, which loads this table and what follows from it. If that run fails, the file is taken away again. A file that would change nothing is refused.

- **Who:** `hochladen` names tables of the kind `rohdaten` with a `datei`. `laden: ja` is not needed for it, and does not include it. If two tables read the same file, the right is needed for both. Without users nobody can send files.
- **Which files:** CSV, `.xlsx` and `.xlsm`. For `.xls`, `.xlsb`, `.ods` and Parquet nobody can say beforehand how much memory they take, so they still have to be copied there.
- **Where to:** only the folder and the names that the model gives for that table. If it knows only one name, the file gets that one, whatever it is called here. `zugang`, `datenbank`, files of the model and names with a dot in front cannot be reached.
- **Nothing is overwritten unnoticed.** With a `*` in `datei`, a name that is there is refused. With one fixed name the new file replaces the old one, which the preview says, and only if the old one is in the database already.
- **Limits:** 2 GB for a file, 50 MB for a workbook. Since a workbook is read into memory and a small one can unpack to very much, it is measured first and refused if it would take more than a quarter of the memory (at most 2 GB). One cell far away from the others counts too. A CSV file is refused if it has too many lines for the memory: with two fields about 220 million on a server with 16 GB, fewer with more fields or less memory. Of each person 10 files with 2 GB together may wait for their preview or the agreement, of all 100 with 8 GB. The disk must keep 512 MB free besides twice the size of the file.
- **What is left behind:** nothing. Files wait in `.hochgeladen` in the project, which no run and no backup looks at. They are deleted after a refusal, after an hour (five minutes if a file did not come completely) and when the platform starts. If the computer stops in the middle of the run, after the agreement, the file can be in its place already, and the next run loads it.
- **What the preview shows:** rows and messages of all tables that follow from this one, and a message can contain a value. So does a message of a run. And whoever sends the files of a table that [decides about rights](#users-and-roles) decides about rights.

## Test data from a server

```sh
jssdb app testdaten verkauf https://server.firma.de:4080 --nutzer chef                          # only show
jssdb app testdaten verkauf https://server.firma.de:4080 --nutzer chef --ja 4fe5192e8ea8e872    # fetch
jssdb app testdaten verkauf                                                                     # which tables are test data
jssdb app testdaten verkauf --loeschen                                                          # back to the own sources
```

This brings an excerpt of the data of a server to the computer where the model is developed. The server disguises it before it sends anything. Only the `rohdaten` travel; the computer computes everything else from them with its own model. There they take the place of the files, databases and streams, which need not exist, and `ausfuehren` leaves them alone until `--loeschen`. A column that is new in the model stays empty, with a warning. Plan values, users and the log stay on the server.

What happens to a column follows from its type and from how the model uses it:

| Column | Treatment |
|---|---|
| Texts, whole numbers that are no figure | `ersetzen`: another value of the same kind, the same one wherever the model connects columns, and at every fetch. Numbers and codes keep their length, and two values never become one. Names and free texts become two invented words |
| Figures | `verfaelschen`: times a secret factor for each figure, and up to 10 % more or less for each value |
| Figures that any role hides with `verborgen`, columns called like them, those added to or subtracted from them, and those that go only into hidden ones | `leer` |
| Days that only describe something, and birthdays, recognized by their name | `jahr`: 1 January of the same year |
| Yes and no that the model does not use | `leer` |
| Other days, points in time, yes and no | `offen`: as they are |

**What is the same stays the same only where the model says so.** Columns belong together if they become the same `Merkmal` or the same figure, if a query compares or joins them, or if the model leaves them out and they are called like a `Merkmal`. Every other group gets replacements of its own. Otherwise a running number in one table would be a key to the numbers in all others. To join two columns that have nothing to do with each other yet, ship a model that does, and fetch again. The rows of a delivery arrive in a secret order, because lists are often sorted by what is replaced in them.

Values that the model names stay, because it would no longer work without them: those that SQL compares with, and those in filters, roles, `erlaubt` and hierarchies. The preview lists the treatment of every column.

`testdaten.yaml` in the project folder says what should be different. It is part of the model, so the server follows the version that was shipped to it:

```yaml
hoechstens: 50000                   # rows per table; otherwise 100,000, at most 1,000,000
auswahl: {kunde: 10}                # all rows of 10 % of the customers, in every table that has one
felder: {warengruppe: offen}        # a Merkmal or a column, in all tables
tabellen:
  kunden_roh: {bemerkung: leer}     # single columns
  gehaelter_roh: leer               # no rows of this table
```

Without `auswahl`, a table with more rows than allowed sends every nth one. Then an order may arrive without all of its lines.

- **Who may:** people with the role `alles` or one with `testdaten: ja`. That gives parts of all tables and figures, so `pruefen` refuses it in a role with `werte`, `verborgen` or `bereich`. One fetch runs at a time. Each one stands in the log of the server before data leaves it.
- **The secret** is in `zugang/testdaten.schluessel` on the server. It is made at the first use and is part of backups. Without it nobody can compute the replacements. If it is deleted, the next fetch replaces everything differently.
- **Order and parts are lost.** `konto BETWEEN 5000 AND 6999` or `LIKE '50%'` no longer fit to replaced values. The preview says for which columns the model does this. `offen` helps if they are not confidential. A constant that a query writes into a column, such as an account of its own, is not among the values that stay.
- **Keys put together from parts,** such as `firma || '-' || teil`, no longer match the same key that another table has as a whole. The preview tells for which `Merkmale`.
- **Figures are only blurred.** Who knows one value of a figure, such as their own salary, knows its factor, and then all others to within about 20 %. Use `leer` for figures where that is too much.
- **It is a disguise, not anonymity.** How often something occurs, when, and roughly how large it is compared with others remains, or the data would be useless for development. Who knows the company can recognize the largest customer by that. Treat test data as confidential, and use `leer` for what must not leave the server in any form.

## Testing the pages

The tests in `crates/jssdb-platform/browser` use the pages in Chromium as people do: they filter reports, fold hierarchies and structures, click charts, plan (also two people at once), run functions, approve, load data and sign in. They need Node.js 22.

```
cargo build --bin jssdb
cd crates/jssdb-platform/browser
npm ci
npx playwright install --only-shell chromium
npm test                             # or: npm test -- planning -g "two people"
```

`prepare.js` loads the small project in `project` once, and every test gets a copy with a platform and port of its own (`platform.js`), so tests neither disturb each other nor touch your projects. `JSSDB` names another program than `target/debug/jssdb`. If a test fails, `results` contains what the page showed. When you add a test, wait for something that the page shows, never for a time, and look for elements by the text and names that people see.

## Limits

- The first run over 1 million rows takes about 6 seconds on a 4-core cloud machine, half of that to load the file. A later delivery costs its own size plus one pass over the keys of each `bestand`.
- A table that reads only tables, not `rohdaten`, is computed in full whenever one of them changes.
- An `umrechnung` reads at most one `rohdaten` table. To join two, give each its own table first.
- A `sicht` with a query is computed for every report and every day of a `verlauf`. With 400,000 relations of 20,000 made-up persons a report for one day took 0.5 seconds on a 4-core cloud machine, and 12 days of a course 1.7 seconds.
- Tables may be larger than the memory: CSV and Parquet files and the results of databases are read in pieces, and what a run computes goes to temporary files where it does not fit. A large delivery for a `bestand` is spread over parts by its keys, and one part after the other is applied. See [the measurements](performance-results.md#through-the-platform). These still have to fit into memory:
  - what a run reads from an Excel file or a stream.
  - with `neu_ab` and `ueberlappung`, the stored rows that the source sends again.
  - the rows of a report, and the rows that a run sets aside.
- `vorschlag` reads files up to 32 MB as a whole. Of a larger CSV or Parquet file it looks at eight places from the beginning to the end and says so, because a type or a key that fits there may not fit everywhere.
- A database is used by one command at a time, and not while `jssdb serve` has it open.
- Columns of large tables are read from the database when a request needs them. Between requests they take at most half of the memory, or of the limit that a container sets, see [loading on demand](storage-design.md#loading-on-demand).
