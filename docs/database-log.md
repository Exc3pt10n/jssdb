# Changes from the log of a database

A database writes every change into its log before anything else. `Rohdaten` of the [platform](platform.md) can follow a table through that log: the first run reads all rows, and each later one only what was added, changed or deleted since. This is often called CDC, for change data capture. So far it works with PostgreSQL from version 14 on.

| | Copy (`abfrage`) | New rows (`neu_ab`) | Log (`aenderungen_von`) |
|---|---|---|---|
| Work for the source in each run | reads everything | reads what is new | reads its log, not the table |
| Changed rows | yes | only if a column tells | yes |
| Deleted rows | yes | no | yes |
| Needs something from an administrator | no | no | yes, once |
| If JSSDB stands still for long | nothing happens | nothing happens | **the disk of the source fills up**, unless it has a limit |

Use it for large tables in which little changes, for changes that shall be seen within seconds, and where deleted rows matter. For small tables, a copy is simpler.

## Preparing the source

An administrator of the database does this once:

```sql
ALTER SYSTEM SET wal_level = 'logical';               -- then restart the database
ALTER SYSTEM SET max_slot_wal_keep_size = '20GB';     -- what it keeps for JSSDB at most
ALTER ROLE leser REPLICATION;
GRANT SELECT ON vertrieb.auftrag, vertrieb.position TO leser;
CREATE PUBLICATION jssdb FOR TABLE vertrieb.auftrag, vertrieb.position;
```

- **Restarting** interrupts everybody who works with the database. `SHOW wal_level` says whether it is needed at all.
- **The publication must be called `jssdb`.** It names the tables that may be followed. More come with `ALTER PUBLICATION jssdb ADD TABLE ...`.
- **Each table needs a primary key,** or `ALTER TABLE ... REPLICA IDENTITY FULL`, before it is added. Otherwise PostgreSQL refuses `UPDATE` and `DELETE` on it from then on, for everybody.
- **`REPLICATION` is a strong right.** The user can then read the log of all published tables and copy the whole server with other programs. Use a user of its own with a good password.
- At Amazon RDS and some other providers, the setting is called `rds.logical_replication` and the right `rds_replication`. This was not tried.

If something is missing, `vorschlag` and the runs say what, with the command for it.

## Setting up a table

```
jssdb app quelle    verkauf erp postgresql://leser@db.firma.de:5432/erp
jssdb app vorschlag verkauf vertrieb.auftrag --quelle erp --aus-log
```

This writes, among others, `tabellen/auftrag_roh.yaml`:

```yaml
tabelle: auftrag_roh
art: rohdaten
quelle: erp
aenderungen_von: vertrieb.auftrag     # instead of a query
felder:
  id: ganzzahl
  kunde: text
  betrag: {typ: "dezimal(12,2)", spalte: "Betrag €"}
  nummer: {typ: ganzzahl, aus_nachricht: nummer}
  geloescht: {typ: ja_nein, aus_nachricht: geloescht}
```

**The `rohdaten` hold what happened, not how things are.** Each change is a row of its own, and a row that is deleted in the source comes as one more row, in which only the key is certain to be filled. The present state is in the `bestand` that the proposal builds from it, with `reihenfolge: nummer` and `geloescht: weg`, see [changes instead of rows](platform.md#changes-instead-of-rows). Its key must be the primary key of the source, unless the table there has `REPLICA IDENTITY FULL`.

`aus_nachricht` can be:

| Value | Meaning |
|---|---|
| `nummer` | a running number, in the order in which the changes were committed |
| `geloescht` | whether the row is gone |
| `zeit` | when the change was committed, in UTC; for the rows of the first run, when it read them |

`alle_sekunden` in the [schedule](platform.md#schedule) works with such tables. Values that do not fit their type are set aside, as with [streams](streams.md).

## What the source keeps

**From the first run on, the database keeps its log until JSSDB has read it,** in a so-called slot. If no run succeeds for a long time, its disk fills up, and a database with a full disk stops for everybody. Therefore:

- **Set `max_slot_wal_keep_size`.** Beyond it the database throws the log away, and the next run reads all tables anew. Without it there is no limit, and the run that creates the slot warns about that.
- **Let yourself be told** when [runs fail](platform.md#messages-when-something-is-wrong).
- **End it properly.** Once no table of the model follows the source any more, the next run ends the slot. So does `jssdb app quelle PROJEKT NAME --loeschen`. If the project folder is simply deleted, nobody does, and an administrator has to: `SELECT slot_name, active, pg_size_pretty(pg_wal_lsn_diff(pg_current_wal_lsn(), restart_lsn)) FROM pg_replication_slots` shows all slots, and `SELECT pg_drop_replication_slot('jssdb_...')` ends one.
- **Each copy of a project has a slot of its own,** also one on a PC that is used once a month. For developing, [test data from the server](platform.md#test-data-from-a-server) are better. `vorschau` creates none.

Whoever copies a project folder by hand, without `sichern`, must delete `zugang/log.txt` in the copy. Otherwise both use the same slot, take changes from each other, and read everything anew each time.

## What is certain

**Each change counts exactly once.** How far a table has read is stored in the same step as its rows. Only the next run tells the database that it need not keep that part any longer. So it does not matter when JSSDB, the database or the connection breaks off. Changes of transactions that were taken back never come.

**All rows of the first run belong to one moment,** and the changes begin right behind it. To be sure, the first run waits for transactions that are changing something in the database at that time, up to two minutes, and then gives up with a message.

**A table is read anew as a whole,** with a note in the run, when

- the log no longer reaches back far enough, or the slot is gone, for example after restoring the source or the project from a backup, or when another server of a cluster has taken over;
- the table was emptied with `TRUNCATE`, was created anew, or was taken out of the publication and put back;
- its `felder` have changed, or somebody asks for it with `ausfuehren --tabelle NAME` or `--neu`.

The `rohdaten` then begin again, without the changes that were there before. So they are no archive. Reading anew is also the way to make them small again when many changes have piled up.

**Long texts** that an `UPDATE` leaves as they were are not in the log. JSSDB asks the table for them, so an intermediate state can for a moment have a newer text than it had then. The state after the last change is right.

## What does not work

- **Changes of the table itself** are not in the log. A new column is not noticed. If one that the model uses is renamed or removed, runs stop until the model fits again.
- Views, tables with `INHERITS`, computed columns (`GENERATED`), rows that the user may not see (row level security), and publications with `WHERE`. Each is refused with a reason; a query with `abfrage` does it.
- **Partitioned tables** need `publish_via_partition_root = true` in the publication. Attaching or detaching a part with rows in it is not in the log; read the table anew afterwards.
- Reading from a standby. The address must be that of the main server.
- A run takes about 500,000 changes of a source at once, or one larger transaction, and says if there are more.
- Other databases than PostgreSQL.

## What was tried

On 2027-01-02, in the cloud, with the database on the same computer (4 cores):

- **Versions:** the automatic tests ran by hand with PostgreSQL 15, 16, 17 and 18, and with 14 except for one that needs newer SQL. In the GitHub checks it is one version.
- **Crashes:** three programs wrote while runs were killed at random moments, 73 times with version 16, 49 with 18 and 53 with 14, and the database itself was stopped hard 5, 4 and 5 times. Afterwards both sides were equal, with up to 1.9 million rows, and no change was there twice.
- **Speed** (one run each): 2 million rows with four columns in about 8 seconds and 1.1 GB of memory in the first run; 1 million changes in one transaction in 7.4 seconds; 200,000 in 1.9 seconds; a look without any changes in less than 0.1 seconds.
- **Not tried:** databases of cloud providers, clusters that change the main server, a slow network, and real systems under load.
