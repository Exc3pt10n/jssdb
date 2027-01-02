# Storage

Tables are sets of columns, which are in memory or [loaded when a query needs them](#loading-on-demand): 8 bytes per number or [fewer](#narrow-numbers), bitmaps for bool,
and offsets plus bytes for text. A validity bitmap exists only if a column has NULLs.

Each column records its NULL count, minimum and maximum. Integer and float columns also
have a zone map: the minimum and maximum of every 65,536 rows. Zone maps skip data for
`column op literal` conjuncts. They help only when values are clustered in row order.
Plain text gets such bounds only in memory, with the second query that compares the column with a literal (`textzones.rs`). They are not
in files and are gone with the next change of the column.

## Dictionary-encoded text

A utf8 column can also be stored as 32-bit codes into a sorted dictionary. The logical type,
the schema fingerprint and all results stay the same. Because the dictionary is sorted,
comparing codes orders like comparing strings, so `eq`, `lt` and the rest against a literal
need one dictionary lookup and then only integer comparisons. Grouping by several such columns
[packs their codes into one integer](execution-engine.md), and a join looks up each distinct string once, not each row.

`encode_text` applies it to columns with at least 16 rows per distinct value and at most
65,536 distinct values, if memory shrinks. It reports size before and after and build time.
This is a static rule based on the data. It does not look at the workload, and nothing is
converted back. Of a long column, one thread encodes the first 131,072 rows, which shows whether it pays, and all threads the rest.

## Narrow numbers

Most numbers need far fewer than 8 bytes. `narrow_numbers` stores a column of integers, dates or decimals as
distances from a base, in 1, 2 or 4 bytes, whichever holds the range from minimum to maximum. A float column whose values are
decimal numbers with up to 6 places becomes such integers too: 12.34 is kept as 1234, if 1234 / 100 gives back exactly
the same bits. One NaN, infinity, -0.0 or value like 1/3 leaves the whole column plain. Type, schema and all
results stay the same.

It happens where text is encoded: when a file is loaded, for `CREATE TABLE ... AS`, for tables that the platform builds, and for every table when a
database is opened. A table filled by many small inserts starts plain. From 65,536 rows on, its columns become narrow when they next have to
move to a larger array.

- **NULL.** The slot of a NULL holds 0, so 0 must be within reach of the base. Large numbers in a narrow range stay plain if there are NULLs.
- **Timestamps** count microseconds, so 4 bytes span only 71 minutes and most such columns stay plain.
- **Appending** a value out of reach writes the column anew with another base or width, or as plain numbers. The base leaves the unused
  room on both sides, so a slowly growing range needs that rarely. Older versions of the table keep the old form.
- **One width per column**, not per block. A single outlier can cost a column its small form. In return every backend reads
  row `i` with one addition.
- **The log** holds 8 bytes per number. Table files are [compressed in another way](#compressed-table-files), which does not depend on the form in memory.

The vectorized backend decodes a batch when an expression reads the column, and only the selected rows if they are few. JIT kernels
read the codes directly. For the GPU, columns are decoded while they are uploaded, so they take 8 bytes per row there. The
cost model and the layout advice count 8 bytes as before. [Measurements](performance-results.md#narrow-numbers).

## Loading CSV

`read_csv` reads the input in chunks of about 1 MiB, each ending where a record ends, and parses them on
all threads straight into typed column parts, which are joined at the end. Finding the ends happens in
order, because a line break inside quotes ends no record. Chunk size and thread count change neither
the table nor the error: the first bad record of the file is reported, by number.

`read_csv_as` also takes other delimiters, files without a header, and the types from a table.

The tests compare it with a simple loader on 30,000 randomly damaged files.

## Loading Parquet

`read_parquet` loads a whole file into a table; files are not queried in place. One column of one row group is
one piece of work for a thread, so a file with one row group and one large column gains nothing from threads.
A column allows NULL if the file says so, and most writers say so for every column.

| In the file | In the table |
|---|---|
| boolean, text, enum, date | bool, utf8, utf8, date |
| integers of 8 to 64 bits, signed or not | i64; a larger value is an error |
| float, double | f64 |
| decimal with up to 38 digits | decimal |
| timestamp without a time zone, in ms, us or ns | timestamp; a fraction of a microsecond is an error |
| point in time (`isAdjustedToUTC`), in ms, us or ns | timestamptz |

Dates and times outside the years 0001 to 9999 are errors, also DuckDB's `infinity`. Everything else is refused, and the message names all
such columns with the reason. `--without COLUMN` leaves one out. `--as COLUMN=TYPE` loads it nevertheless,
where that has a clear meaning:

| `--as` | For |
|---|---|
| `utf8` | bytes without a declared type, and JSON. `--binary-as-utf8` does it for all columns of bytes |
| `timestamp` | points in time, which lose their time zone and become their UTC time, and INT96 as stored |
| `date` | integers that count days since 1970-01-01 |
| `timestamp_s`, `timestamp_ms`, `timestamp_us` | integers that count seconds, milli- or microseconds since then |

Files with only the older `TIMESTAMP_MILLIS` or `TIMESTAMP_MICROS` note count as points in time, as the format defines it.
DuckDB writes `HUGEINT`, which is also the type of its integer sums, as double, so such columns arrive as f64.

The compressions Snappy, gzip, Zstandard, LZ4 and none are supported, Brotli and LZO are not, nor is encryption.

The tests compare 26 columns of different types in five kinds of files with what DuckDB reads from them, load random files
from another writer, and load 6,000 damaged ones, which must give an error or a table. Without checksums in the file, which are optional,
a damaged value can go unnoticed.

Loading 5M rows with six columns, two of them text, took 0.38 s from an 87 MB Parquet file and 0.46 s from the same data as 348 MB of CSV,
on a cloud machine with 4 cores, best of three and two runs. DuckDB 2.0.1 loaded the Parquet file in 0.19 s, in one run.
`cargo run --release -p jssdb-parquet --example measure_parquet -- FILE.parquet` repeats this.

## Appending rows

`Table::append` adds the rows of another table with the same column names and types, or
changes nothing and fails. Statistics, zone maps and validity end up as if the whole table
had been built at once. Appending changes the table itself, so clone it first to keep the old version.

**Clones share memory.** Numbers, codes and text are kept in arrays with room at the end (`jssdb-buffer`). A clone of a table refers to the
same arrays and remembers how many rows it has. Appending writes behind them, where no older version looks, so neither version is
copied, however many queries still read old ones. Three things do cost more:

- Only one version can go on in the same place. If a table and its clone are both appended to, the second one gets a copy.
- When the room is used up, all values move to a larger array, with a quarter more room than needed. Tables that were just loaded have
  no room, so the first append copies them.
- Bitmaps, for bool columns and for NULLs, are copied each time, one bit per row.

This needs a few lines of `unsafe` code. They were also run under [Miri](https://github.com/rust-lang/miri), which finds
forbidden memory accesses and data races: `cargo +nightly miri test -p jssdb-buffer`. The checks on GitHub do not do that.

A clone of a `Database` is cheap, because both share their tables, so it is a snapshot. `Database::replace_rows` removes and adds rows and
leaves older clones as they are.

Codes of a dictionary-encoded column follow the sorted order, so a string that is not in the
dictionary means renumbering the whole column. If the column would then break the rule of
`encode_text` and plain text takes no more memory, it becomes plain instead. Appending never
turns a plain column into an encoded one, except in a table without rows: it takes over 65,536 rows and more as they are, and then gets
the forms that a new table has.

## Removing rows

`Table::remove` takes rows out, given as ranges of positions, and moves the others together. A column in memory is
written anew, whether one row goes or a million, but [only when somebody reads it](#noted-changes). In return nothing else in the engine has to know about deleted
rows, and queries are as fast as on a table that never had them. A dictionary keeps only the strings that are still used.

Beyond copying, little is done again: zones before the first removed row stay, and a dictionary is only renumbered if one of its strings is gone.
Rows to change are searched in pieces of 1,048,576. `Column::slice` lends numbers and codes to these without copying, together with their zones,
so searching 10M rows for a number takes about 3 ms.

There is no changing in place. An update removes the old rows and [appends the new versions](#deleting-and-changing-rows),
so changed rows move to the end. If a table is clustered by some column, zone maps skip less after many updates.

### Noted changes

Writing all columns anew is mostly wasted: the next query reads a few of them, and the next change may come before any is read. So a column
in memory with at least 65,536 rows only notes a change (`changed.rs`). It keeps its old values, the places of the removed rows, which all columns of
the table share, and the added rows. Further changes are merged into this note.

- **The first reader puts the column together**, before the query starts and on several threads, like a column that is loaded from a file. All clones of the column
  then have the result, and the old values are freed, unless another version of the table uses them. Others wait meanwhile.
- **The cost moves, it does not vanish.** A query on two or three columns right after a change of 5M rows takes 10 to 19 ms instead of 3.
  Columns that nobody reads cost nothing, and a checkpoint puts together what is still noted.
- **Some changes are done at once:** if less than half of the rows would be left, if there is more than one range of removed rows for 16 rows,
  or if the added rows are more than half of the old ones. Otherwise the note would take more memory or time than it saves.
- **An `UPDATE` reads only the rows it changes** of the columns that it neither searches nor computes with (`Column::piece`, `Table::read_rows`), without putting them together.
- Nothing on disk depends on this. The log entry is written and synced before the change is noted, as before.

`Column::from_parts` builds a column from unchecked parts. It verifies lengths, offsets,
codes, dictionary order, padding bits and that NULL slots hold zero, and derives statistics
and zone maps from the values.

## Database directory

The crate `jssdb-persist` keeps tables in a directory. Queries work on columns in memory, which are
[loaded when a query needs them](#loading-on-demand).

| File | Content |
|---|---|
| `MANIFEST` | format version, and per table: name, schema, row count, representation of each column, block checksums, file id; also the [views, defaults and constraints](#views-constraints-and-format-version-3) |
| `MANIFEST.copy` | the same bytes, for [recovering](#recovering-a-database); never read to open the database |
| `table-N.dat` | the columns of one table, [compressed](#compressed-table-files), with or without a dictionary; never modified |
| `log-N.wal` | rows added, deleted and changed since the last checkpoint |
| `format-1` | the database as it was before it changed to [format version 2](#compressed-table-files), if it is that old |
| `format-2` | the database as it was before it changed to [format version 3](#views-constraints-and-format-version-3), if it did |
| `LOCK` | locked while the directory is open |

Checksums are CRC-32C: one per MiB of a table file, one for the manifest, and one each for
the head and the content of a log entry. They detect accidental damage, not forgery.

**Create, replace, drop.** The new table file is written and synced, then the directory is
synced, then the manifest is replaced: write `MANIFEST.tmp`, sync it, rename it over
`MANIFEST`, sync the directory. The rename is the commit point. Then `MANIFEST.copy` is written in
place and synced, and only after that are files no longer named deleted, by the next open if necessary.
`Store::switch_tables` does this for any number of tables with one manifest, so all of them change or none.
`Store::commit_with` also changes rows of other tables in the same step: it copies the log, adds the entry for these rows, and lets the
manifest name the new log together with the new tables.

**Append.** One log entry holds all rows of the call. It is written and synced before the
call returns. Entries name the table's file id, so entries for a table that was since dropped
or replaced are skipped. Small batches are expensive, because each one is synced.

<a id="deleting-and-changing-rows"></a>
**Delete and change rows.** `Store::replace_rows` removes rows and appends others in one log entry, so both happen or
neither. It is synced like an append. The entry holds the positions of the removed rows, usually 2 to 6
bytes per range, and the added rows with all columns, changed or not. It also says how many entries of the same table
came before it and how many rows the table had. Positions mean nothing if an earlier entry is missing, so an entry
that does not fit is damage and never applied.

While the log is replayed, removed rows are only noted, and each table is rewritten once at the end.
The entries are an addition to format version 1. Older databases open as before. A build from before
this addition refuses a log with such entries as damaged and changes nothing; after a checkpoint it can open the database.

**Change several tables.** `Store::commit` does what `replace_rows` does for any number of tables, each named once. All parts
are in one log entry with one checksum, so after a crash all are there or none. A build from before this addition
refuses a log with such an entry as damaged; after a checkpoint it can open the database. If one of the tables is damaged later,
its part is kept like any [other entry](#damaged-table-files), while the other parts count.

**What it costs**, on a cloud machine with 4 cores, 10M rows of two integers, a float and an encoded text, one run each:

| Statement | Find rows | Store | Log |
|---|---|---|---|
| `DELETE` of 1 row | 48 ms | 102 ms | 141 bytes |
| `DELETE` of 10,000 scattered rows | 56 ms | 107 ms | 30 KB |
| `UPDATE` of 10,000 scattered rows | 118 ms | 111 ms | 400 KB |
| `UPDATE` of 1M rows | 456 ms | 230 ms | 38 MB |
| `UPDATE` of all 5M remaining rows | 1.3 s | 0.9 s | 182 MB |

The command line also opens the database for each statement, which took 0.5 to 1.2 s here.
So one statement for many rows is far cheaper than many statements for one row each. The space of
deleted rows in the table file is freed by the next checkpoint, and until then their content stays on disk.

**Checkpoint.** Tables with log entries are written to new files, a new empty log is created,
and one manifest replacement switches to all of them. The old log is never emptied in place.
Checkpoints happen only when somebody asks for one; `log_bytes` helps to decide when, and [the server](server.md#checkpoints)
does it by itself. If a new file cannot be written, nothing has changed and the store goes on.
Log entries of [damaged tables](#damaged-table-files) move along.

`Store::checkpoint` does all of it at once. In three steps, the store can be used meanwhile:

1. `Store::begin_checkpoint` takes a snapshot of the tables with log entries and reserves the ids of their new files.
2. `Checkpoint::write` writes and syncs these files. Only this takes long. It needs no store, so it can run on another thread.
   What is written meanwhile goes to the present log, as always, and is acknowledged once it is durable there. The store also
   keeps these entries in memory.
3. `Store::finish_checkpoint` writes the new log, which starts with those entries, and commits the manifest. In the
   entries of tables with a new file, the file id is the new one and the number of entries before is smaller; positions and
   the number of rows stay, because the file has the rows in the same order. Each is read back as opening would read it, and the number
   of rows compared, before anything is switched.

Until the manifest is renamed, the old files and the old log count, and from then on the new ones. Both have every
acknowledged change, so a crash at any time loses none; the other files are removed by the next opening. The format of the files
is the same as before. A table that is replaced or dropped meanwhile does not get its new file. There is one checkpoint at a time. It is given up,
and nothing changes, if another operation fails to sync the directory meanwhile, because then nobody knows whether its files are there after a loss of power.
Whoever writes without pause should wait once `bytes_since_checkpoint` is large.

**Open.** The manifest and the log are read and checked completely, and each table file must exist and have the right size. Files up to
1 MiB are also read and checked, larger ones stay open and are read [on demand](#loading-on-demand). Then the log is replayed.

A column is checked when it is read: the checksums of its blocks and all rules of `Column::from_parts`. Statistics are
not stored but computed again. Zone maps are stored and compared with the values when the whole column is read. No memory is reserved
for a size that the length of the file does not allow.

### Compressed table files

Every 65,536 rows of a column, a piece, are compressed on their own, so any of them can be read without the others. A piece holds which
values are NULL, unless all or none are, and then the values in the smallest of these forms:

| Values | Forms |
|---|---|
| integers, dates, decimals, codes of a dictionary | distance from the smallest value in as few bits as the largest distance needs; the same for the differences between neighbours; runs of equal values; 8 bytes each |
| floats | as integers, if all have at most 6 decimal places; otherwise their bits as integers |
| texts | lengths and the text itself, as it is or with LZ4; each different text once, and which one it is; a common beginning and a number with a fixed count of digits, as in `B0000004711` |
| bools | one bit each, or nothing if all are the same |

Behind the pieces of a column come its dictionary, if it has one, and an index: where each piece ends, and the smallest and largest number in it.
A query on a column that stays in the file finds the zones there and reads only the pieces that it needs.

- **Every piece takes the form that is smallest for it.** Differences must save an eighth over the simple distance, repeated texts
  an eighth and LZ4 a fifth over the plain ones, because they take longer to read.
- **LZ4 only for texts.** For numbers the forms above are smaller and faster. For free text without a dictionary it is what helps;
  text that hardly shrinks stays as it is.
- **In memory nothing changed.** A column has the same form there as before, so a query on loaded columns takes as long as before.
- **Checksums** still cover each MiB of the file as it is stored, so any damage is found before something is decoded. The decoder trusts nothing
  either: every size and code is compared with what is there, and what a few bytes can stand for is limited.
- **Format version 2.** The manifest says 2 as soon as one table is compressed, and which columns are. Version 1 opens as before, and its files are
  read as they are. They are compressed when a checkpoint or a replacement writes the table anew; there is no step to
  convert a database. Programs from before refuse version 2 with `unsupported storage format version 2` and change
  nothing. The log has not changed.
- **The way back.** Before the first manifest of version 2, the store keeps the database as it was in the folder `format-1` inside its directory: the manifest and the log as copies,
  the table files under a second name where the file system can do that, so without time or space of their own. If that fails, the change fails and nothing has changed.
  To go back, close all programs, move the folder out, put it in the place of the database directory and install the old program. What was entered after the change is missing then.
  The folder stays until somebody deletes it, which is safe at any time, and keeps the space of the old files. It is on the same disk, so it is no [backup](running-on-a-server.md).

[Measurements](performance-results.md#compressed-table-files).

### Decimals with more than 18 digits

Their integers need 128 bits. A column holds them as texts that sort as the numbers do, and each number has exactly one text. So whatever compares, groups, joins,
sorts, skips, packs or stores texts does the same with these numbers and has no code for them. Only the plan functions `long-...` compute, and only whoever shows a value knows the decimal places.

A text has one sign for each 6 bits of the number, highest first, from `-0...9A...Z_a...z` in this order. In front is a sign for how many there are: `V` for none, which is 0, `W` for one and so on.
For a negative number `n` it is `U` for none, which is -1, `T` for one and so on, and the signs are those of `-1 - n`, counted from the end of the alphabet. The column has the type byte 26 plus the decimal places.

A sum adds four parts of 32 bits each as i64 and joins them at the end, which makes it exact for 2^31 rows. An extra type with 128 bits would compute faster, but every operator, backend and encoding would need it.

## Views, constraints and format version 3

A [view](sql.md#views) is a name, a text and names for its columns. The manifest holds all views, because creating one must take effect together
with changes of tables. They stand in a section behind the tables: a number for the kind, the length and the content.

[Defaults and constraints](sql.md#defaults-and-constraints) stand in another one, with the name of their table. A column of points in time (`timestamptz`) or of [decimals with more than 18 digits](#decimals-with-more-than-18-digits) needs version 3 as well, but no section. A default is a value, and the condition of a `CHECK` is a text. What names
a column that is not there is refused, both when it is written and when it is read.

**A table whose columns stay the same keeps its file** and its entries in the log when it gets other constraints or another name. Only the manifest is new then. That is not done
while a [checkpoint](#database-directory) is open, because its new files belong to the old names.

- **The manifest says 3 only while it has such a section or column.** Any other database stays at version 1 or 2, and 0.2 opens it. So whoever uses nothing
  new can go back to the old program as before. When the last of them is dropped, the next manifest is one of version 2 again.
- **Programs up to 0.2 refuse version 3** with `unsupported storage format version 3` and change nothing. Unknown sections are refused, too.
- **The way back** is that of [version 2](#compressed-table-files): before the first manifest of version 3, the state is kept in `format-2`, or in `format-1`
  if it still was one of version 1. An older folder of that name is replaced.
- Table files and the log have not changed.

### Codes for text with many different values

A dictionary in the file pays only for few different values, see above: more would have to be numbered again with every new one, and be read completely for
every query. For a query that groups by such a column, codes are much faster nevertheless. So they are made in memory, next to the plain text (`Column::code_text`, `coded.rs`):

- **Only after queries grouped by the column for as long as making the codes takes**, by an estimate from rows and bytes. So at worst, the time doubles once.
  The query that finds this makes the codes, with all its threads, and stops doing so when it is cancelled. Columns below 100,000 rows never get any.
- **Never at the expense of a query with a time limit.** It makes codes only if twice the estimated time fits into half of what is left after setting aside twice the time of the
  longest query so far, and gives up at that half and runs without them.
- **The memory on the way counts**: the arrays are added up before they are allocated, and with more than the query may hold, it gives up and runs without codes. That sum is an upper bound,
  up to 1.7 times of what was really allocated. After each time that it was given up, queries have to spend twice as much time before the next try.
- **Only if there are at least two rows for each different text.** If there are fewer, that is noted until the column changes.
- **Only if there is room**: at most a quarter of what queries may load, and nothing else has to go for it. The codes count as memory of the column and are given
  back with it.
- **Every change of the column drops them.** The time starts at zero then, so a table that changes often does not get any, unless queries group by it for long between two changes.
- **Files, log and checkpoints do not know them.** After a start they are made anew when they are needed.

A query with codes at hand runs on a copy of the database in which the column is a dictionary column (`Database::with_codes`), so the backend needs nothing new for it. But only for columns
that it groups by and otherwise at most compares with constants or NULL, counts, or sorts groups by. `LIKE`, sorting single rows, joins, `MIN` and `MAX` read the plain text,
since looking up the text of each row in a large dictionary takes several times as long as going through the plain text (`jssdb-execution/src/coded.rs`).
Queries that read columns in pieces, `CREATE TABLE ... AS` for large results, the JIT and the GPU do not use them.

### Loading on demand

A column of a stored table is either in memory or only known by its place in the file. `Database::load_for` loads those that a plan
reads, on several threads, before the plan is executed. The backends and the engine do that by themselves. Other code that reads
values calls `Table::load` or `Table::load_columns` first, which can fail. Reading a value of a column that is not there loads it as
well, but panics if that fails.

- **Snapshots stay as they are.** Table files are never modified, and an open file can be read after it was replaced and deleted.
  Clones of a database share what is loaded, also if it is loaded after the clone was made.
- **Small changes load nothing.** Rows added to or removed from a column that is not in memory are only noted, and applied when it is
  loaded. So opening with a log, an `INSERT` and a checkpoint do not need the table in memory; a checkpoint reads one column at a time,
  and one that takes more than an eighth of the memory in pieces.
- **Memory can be given back.** `Store::release(limit)` forgets the columns that were not used for the longest time, until those
  that are the same in a file take at most `limit` bytes. Older clones keep theirs until they are gone. Columns that were changed while
  they were in memory stay until the next checkpoint, since the file lacks the change. The [server](server.md#limits) and the platform do this
  between queries.
- **What does not fit is read in pieces.** `Store::set_room` says how many bytes queries may load, by default half of the memory.
  If a query needs more, `Database::load_within` leaves its largest columns in the file, and the vectorized backend reads those 65,536
  rows at a time, on every thread for itself, and keeps nothing but dictionaries and the zones below. Such a query always reads the
  file, so it is slower. The other backends are not used for it. Every block is checked when it is read, as usual. Numbers that are packed in up
  to 4 bytes [become narrow numbers](#narrow-numbers) at once, each piece with a base and a width of its own, and batches share them instead of copying.
- **Checked blocks stay while there is room.** What the loaded columns leave of `Store::set_room` is filled with blocks of files that were read in pieces (`persist/src/blocks.rs`), so the
  next query need not read and check them again. When columns are loaded, blocks go first. Which block goes is left to chance: with the one that was not used for the
  longest time, a column that does not quite fit would never be found.
- **Zones of a column in pieces** (the smallest and largest number of every 65,536 rows) are in the index of a compressed column. For a file
  of format version 1, the first query that filters, joins or groups by a number column reads it once completely to find them. They stay in memory until the file is closed.
- **What a loader has no room for goes to a temporary file** (`Spool`). A value that repeats in all rows is kept once (`Spool::repeat`). The parts of a CSV or Parquet file stay in memory up to two thirds of
  the room, a third of the memory by default, and all further ones are written as they are. If there are any, text is encoded as `encode_text` would do it, by reading
  the parts once more, and the columns of the table refer to the parts. `create_table` and `replace_table` then write the table file
  piece by piece, reading text and columns with NULLs several times. The file has the same bytes as without a limit.
- **Too much for the log.** If such a table is added to another one, `commit` and `append` do not write its rows to the log, but both
  tables to a new file, which takes time for the old rows, too. The same goes for every change that takes more than a quarter of the room (and 16 MiB), because
  opening keeps all rows of the log in memory. It also goes for changes of 64 MiB and more whose new rows are at least as many as the others of the table. The log has
  rows as they are, and a checkpoint would soon write them once more, so this writes much less. When the log has a quarter of that size (and 16 MiB), `Store::is_log_too_large` asks for a checkpoint, which
  the command line and the server then make. Whoever uses the store directly has to do that, too.
- **`UPDATE` and `DELETE`** load those columns they need that fit into the room (`Database::load_some`) and read the others in pieces of 2^20 rows. The new versions
  of rows go to a temporary file when they take a quarter of what a loader may keep. The columns of a table share the list of removed rows.
- **At most 400 files stay open.** Tables beyond that are read when the database is opened.
- **Statistics of the optimizer** cover a column from the first query on that reads it.

Measurements are in [performance results](performance-results.md#loading-on-demand).

### What survives a crash

The unit of atomicity is one call: `create_table`, `replace_table`, `drop_table`, `switch_tables`, `commit_with`, or one
`append`, `replace_rows` or `commit` with all its rows. There is nothing that spans calls.

- After a crash of the process, opening yields every call that had returned successfully, in
  order, plus possibly the one that was running, completely or not at all.
- The same holds after a crash of the operating system or loss of power, if the
  system calls keep their word (next section).
- If a call returns an I/O error, such as a full disk, it did not take effect, and the handle goes on. What the files may have of it is
  taken back at once: the log is cut off behind the last acknowledged entry, whose block is written again, or the manifest in force is written again
  in place of the new one. Only then are the new files removed.
- If taking back fails, too, `has_failed` says so. Reads show the state without that call. Every further write first tries again and fails
  with `Failed` until it works. Whoever opens the database before that finds the call done or not done.
- After a panic while memory changes, the handle refuses writes for good. Reopening helps.

A `Store` itself knows no transactions over several calls. The [server](server.md#transactions) builds them on `commit_with`,
with snapshot isolation. It also does not check [keys and conditions](sql.md#defaults-and-constraints), but only keeps them: whoever calls it asks `check_changes` first. One `Store` may have the
directory open; readers in other processes are locked out too.

### What the platform provides

- **Syncing a file** is `File::sync_all`: `FlushFileBuffers` on Windows, which
  [writes all buffered data of the file to the device](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers).
  A device that acknowledges a flush without performing it defeats every guarantee here.
- **Renaming** is `std::fs::rename`: `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`, without
  the write-through flag. Microsoft's
  [documentation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw)
  does not promise that replacing a file is atomic if the system crashes. JSSDB relies on
  it. NTFS journals such metadata changes, which makes it plausible but is not a promise.
- **Syncing a directory** opens it with `FILE_FLAG_BACKUP_SEMANTICS` and write access and calls
  `FlushFileBuffers`. The documentation of that function speaks of files and volumes and does
  not state that this makes a rename durable. So on Windows, durability of create, replace,
  drop and checkpoint after a **power loss** rests on observed practice, not on a documented
  guarantee. An `append` needs no rename and does not depend on this once the log it goes to
  is durable. If a file system refuses the call, opening or writing fails with an error.
- **The lock** is `File::try_lock`. Windows
  [releases it](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex)
  when the process ends, possibly with a delay. Network file systems were not considered.

### Torn writes and damage

Behind each synced entry the log carries an unsynced end mark, which the next entry
overwrites. An intact mark or entry behind a broken one proves that the broken one had been
acknowledged, so opening fails with `Corrupt`. A broken entry with nothing intact behind it is
what an interrupted append or change leaves; it is cut off and `Recovery` reports the number of bytes.

One case cannot be told apart: if the end of the log is cut off or overwritten together with
its mark, acknowledged appends are lost and it looks like an interruption. `Recovery::sealed`
is then false. It is also false after a real crash, so it is a hint and no proof.

A damaged manifest or log makes the whole directory unopenable, also for salvaging, until it is
[recovered](#recovering-a-database). Formats other than versions 1 and 2 are refused.

### Damaged table files

A table is damaged if its file is missing, has the wrong size, fails a checksum or breaks a
rule of the format.

`Store::open` is strict: it fails, names every table whose damage it sees and changes nothing. A program that
does not expect damage would otherwise run on with tables silently missing. In files larger than 1 MiB it sees only a missing file
and a wrong size. Wrong content is found when a column is read, and never becomes a result:

- The query fails with an error that names file and table. Other tables and columns can still be used.
- `Store::verifier` compares the checksums of all these files, on another thread if wanted. `jssdb serve` and the platform do that after
  each start, at no more than 200 MiB per second, and print what is damaged.
- A checkpoint that meets such a table leaves its file and its log entries alone, writes the others and returns `Corrupt`. The store goes on.

`Store::open_salvage` checks everything. It opens the intact tables, with all guarantees above, and lists the others
in `damaged()`: name, file, reason, rows expected in the file, rows in the log and rows that the log removes.

- A damaged table is not in `database()`, but its name stays taken. `create_table`, `append`
  and `replace_rows` are refused.
- `replace_table` and `drop_table` are the ways out. They commit like any other and then delete
  the damaged file and give up its logged rows for good. [Recover](#recovering-rows) what is intact first.
- Until then no operation touches the file or loses the logged rows. **A checkpoint copies the
  log entries of damaged tables into the new log** before the manifest switches to it. Refusing
  the checkpoint would have let the log grow without limit. Entries name a file id, so they
  stay valid: if a good copy of the file is put back, the table opens with all its rows.

**A file that cannot be read** (access denied, out of memory, a device error) is not proof of
damage. Both ways of opening fail with `Error::Io` and change nothing, so that whatever is in
`damaged()` is certainly damaged and nobody drops a table over a passing error. If the error
persists, as with a bad sector, copy the directory to another disk. A file that cannot be copied
is then missing there, which counts as damage.

`Store::check` reads everything and reports each table and the log without changing any file. It
takes the lock only for shared reading and does not create a missing `LOCK`, so if there is none,
a store that opens during the check could make it report damage that is not there. While a check
runs, stores cannot open.

### Recovering rows

`Store::recover_table` reads what is left of a damaged table and changes nothing. It yields a table
with the rows in which every column is intact, in their old order and followed by the rows in the log,
without those that the log deletes, and says which rows are missing and which rows each column has lost. `jssdb recover NAME` prints that;
`--into NEW` stores the rows as another table, and `--replace` puts them in the place of the damaged one,
which gives up the rest. Both are an ordinary create or replace, with the same guarantees after a crash.

- Checksums cover 1 MiB, so one wrong byte costs all values in its block, and in a compressed column those of all pieces that begin or
  end in it. So the better a column is compressed, the more rows one block costs: 2 million with 4 bits per value. In files of format version 1 it is 131,072 rows of an i64
  column. Files up to 1 MiB are lost completely, and only rows in the log remain.
- A row that was changed since the last checkpoint is intact, because the log has all of its columns.
- A value is lost if any byte it needs is in a broken block or breaks a rule of the format. Text
  needs its offsets too, encoded text its dictionary entry. A NULL needs only its validity bit. In a compressed column all
  values of a piece are lost together, and all of an encoded text if anything of its dictionary is. Without the index, the pieces up to the first broken block are still found.
- Lost values are never filled in, neither with NULL nor with anything else, because later nobody
  could tell them from real ones. If one column has lost much, leaving it out (`--without`) saves
  the rows.
- **The recovered table does not know that it is incomplete.** Only the report says so. The CLI
  refuses to store a table if no row is intact.
- If the file was cut off, everything in front of the cut is still used. If bytes were inserted or
  removed, all blocks behind that place are lost. For a disk with bad sectors, copy the file with
  a tool that fills them with zeros.

### Recovering a database

`Store::survey` reads what is left if the manifest or the log is damaged or missing, and changes nothing.
`Store::copy_remains` puts it into a new directory, with the same names and file numbers. The CLI has
`jssdb recover --data DIR` and `--into NEW_DIR` for that. The damaged directory is never written to, so a
second attempt or another tool remains possible. Damaged table files are copied as they are, and
their rows can be [recovered](#recovering-rows) in the new directory.

- **Manifest.** Only the manifest says what a table file contains, so its copy takes its place. If
  that is damaged too, nothing is guessed. Because the copy is written after the commit and
  before the call returns, it has every acknowledged operation; the last interrupted one may be missing.
- **An outdated copy** is possible if an older version of JSSDB, which writes none, changed the
  database. Files with a higher number than the copy knows are then reported, and tables whose file is
  gone count as damaged. What such a version only dropped looks damaged too. Opening the database
  writes a missing or outdated copy again; `Store::check` reports one and leaves it as it is.
- **Log.** Reading goes on behind the damage. The checksum of an entry's head also covers its position
  and the salt of the log, so the next intact head can be searched for byte by byte. The header with the salt is
  not needed as long as two heads are intact: the salt changes every head's checksum by the
  same value, which they then agree on. Bytes without an intact entry are listed.
- **Which table a lost entry belonged to is unknown**, so any table may lack appended rows, and later
  rows of the same table may be there. If the end of the log is cut off, nobody can say how much is missing.
- **Deletes and updates behind a lost entry of the same table are not applied**, because it is unknown which rows
  they mean. Deleted rows are then back, and updated ones have their old values. The report says how many statements of
  which table that concerns. Rows appended behind the loss are kept. Of a commit that
  changed several tables, only the parts of the other tables are then applied.
- If bytes were inserted or removed in the log, all entries behind that place are lost.
- A file that cannot be read stops the copying, as it may be readable later.
- **The new database does not know that it is incomplete.** Only the report says so.

### How this was tested

A simulated file system fails at each step of random histories, for process crashes, power
loss (any unsynced 512-byte sectors and name changes lost), single errors including failed
syncs, and up to 13 errors in a row, as on a full disk, also during recovery. After errors the same handle has to go on, or the next one has to
find the state before the failed call. On the real file system a child process is killed while it
writes. Every byte of a small database was changed and every file cut at every length. For table
files, the other tables had to stay readable each time. The histories with failures at each step
were repeated with one and two damaged tables; at the end the good files were put back and had to
yield every row. For recovering, every block of small tables was broken, with blocks of 1 to 4096 bytes,
and the result compared with the rows that can be intact according to the original table; files with
wrong content but matching checksums had to yield valid tables or an error. A database that the last program with format version 1 wrote is
kept with the tests and must open, change and recover. For the copy of the
manifest, `MANIFEST` was taken away after every operation and after every simulated failure, and had to be
replaceable without losing an acknowledged operation. Stretches of 1, 30 and 100 bytes were damaged at each
place of a log and had to cost exactly the entries they touch. Removing and changing rows is part of all
these histories. Logs with such entries were also damaged at random, and the result compared with
the rows that follow from the intact entries alone. These tests cover
tables that are read at once and ones that are read on demand. No test cut the power of a real machine. The file systems were NTFS on Windows and those of Linux containers, [also when full](running-on-a-server.md#when-the-disk-is-full).

`cargo run --release -p jssdb-persist --example measure -- NEW_DIR` measures create, append,
checkpoint and open.

## Next

1. Sorted projections, which make zone maps effective on more columns.
2. Dictionary codes in 1 or 2 bytes, and text offsets in 4, in memory.
3. Choosing representations from observed queries, with a budget and invalidation rule.
