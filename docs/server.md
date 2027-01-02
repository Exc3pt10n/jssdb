# Query server

`jssdb-server` is an optional library that answers SQL and text JQIR over TCP, using only
the standard library.

```rust
let listener = std::net::TcpListener::bind("127.0.0.1:5480")?;
let server = jssdb_server::serve(listener, Arc::new(db), Options::default())?;
server.shutdown(); // dropping the handle does the same
```

**There is no authentication or encryption.** `serve` therefore refuses a listener that is
not bound to a loopback address. Every program and user on the machine can still connect
and read all tables. The data is read-only, unless [writing is switched on](#writing).

## Protocol

A connection carries any number of requests, one after the other.

```
request   SQL <bytes>\n   or   JQIR <bytes>\n   then exactly that many bytes of UTF-8
success   COLUMNS name:type\tname:type\n     a nullable type ends in '?'
          ROW value\tvalue\n                 once per row
          END <rows> ordered|unordered\n
          DONE <rows> inserted|deleted|updated\n   instead, if the statement changed a table
          DONE <rows> created|replaced|altered|dropped|unchanged\n   instead, for CREATE, ALTER and DROP
          DONE <rows> begun|committed|rolled back\n   instead, for a transaction
failure   ERROR <code> <message>\n
```

In names, text values and messages, backslash, tab, line feed and carriage return are written
`\\`, `\t`, `\n` and `\r`, so data cannot contain a raw separator. NULL is `\N`; the
text `\N` is `\\N`. A column name may contain `:`, so split at the last one. Floats are
written so that they parse back to the same value, including `NaN`, `inf` and `-0.0`.

A response is either complete or an error: the result is computed before the first
byte is sent. A response without `END`, `DONE` or `ERROR` was cut off.

| Code | Meaning | Connection |
|---|---|---|
| `sql`, `plan` | The query is invalid | stays open |
| `execution` | Overflow, division by zero or an engine limit | stays open |
| `read-only` | The server does not allow changes, or an earlier write failed and cannot be [undone](#writing) yet. Nothing was changed | stays open |
| `file` | The [file](#loading-files) to load cannot be read, does not fit the table, or is none that may be loaded. Nothing was changed | stays open |
| `storage` | Storing a change failed. Nothing was changed, unless the message says that it could not be [undone](#writing) | stays open |
| `transaction` | There is no transaction to end, or one is already open | stays open |
| `conflict` | Another client has changed the same rows, or a table that the transaction replaces. The transaction is over and nothing was stored; repeat it | stays open |
| `aborted` | An earlier statement of the transaction failed. For `COMMIT`: nothing was stored, and the transaction is over | stays open |
| `limit` | Too many result rows | stays open |
| `internal` | The query panicked | stays open |
| `timeout` | The query ran longer than `query_timeout` | stays open |
| `cancelled` | The client closed its sending side and the query took too long | stays open |
| `shutdown` | The server stopped the query because it is shutting down | closed |
| `request` | Bad header, or text that is not UTF-8 | closed after a bad header |
| `too-large` | Announced size above the limit | closed |
| `busy` | Too many connections | closed |

**Keep the sending side open until the answer is there.** A client that closes only that side
cannot be told apart from one that has left, so its query is stopped two seconds after the server
notices. A shorter query is still answered.

After `busy` the server closes at once, so a client that has already sent data may see a
reset instead of the message.

## Writing

```rust
let checkpoint_at = Some(64 << 20);
let writes = Writes { store, run, changed, checkpoint_at, checkpoint_failed, files: None };   // `run` executes the queries of the changes
let server = jssdb_server::serve_writes(listener, writes, options, run_queries)?;
```

`jssdb serve --write --data DIR` also accepts [`INSERT`](sql.md#insert), [`DELETE` and `UPDATE`](sql.md#delete-and-update), [`MERGE`](sql.md#merge), and
[`CREATE TABLE` and `DROP TABLE`](sql.md#create-table-and-drop-table). An empty directory is a database without tables, so a server can start with one.
Without `--write` they are refused with `read-only`. **Every program and every user on the machine can then
change and delete all rows and tables**, and there is no undo. The server keeps the database directory locked, so
no other `jssdb` command can use it meanwhile. JQIR only reads.

- **Queries see one version.** A query works on the tables as they were when it arrived, whatever is written while it
  waits or runs. Neither waits for the other, apart from sharing the processor and the places for queries.
- **Writes take turns**, in order of arrival. Each sees the result of the one before, so two
  `UPDATE t SET n = n + 1` add two. One statement is the unit, unless a [transaction](#transactions) is open.
- **`DONE` means durable.** The change is synced to the [log](storage-design.md#database-directory) first, then queries
  can see it, then the client is told. After a crash each statement is there completely or not at all, and one that was
  acknowledged is there.
- **A change is stored at most once.** Finding the rows is a query like any other: it waits for a place, may be
  [tried](#many-clients-at-once) and repeated, and can be stopped. Storing comes after that, once, and nothing stops it.
  So `timeout`, `cancelled` and `shutdown` mean that nothing was changed.
- **If the connection breaks before the answer**, the client cannot know whether the change was stored. Look before
  repeating it.
- **If storing fails**, for example on a full disk, the answer is `storage`. What may have reached the files is undone at once, so
  nothing was changed and writing goes on: the next write works as soon as there is room. If even undoing fails, the message says so. Queries see the
  state without the change, but it may be there after a restart. Every further write first tries again to undo it, and is refused with `read-only` if that fails.
- **Deleting needs some room, too.** `DROP TABLE` writes a few KB before it frees anything, and `DELETE` frees disk only with the next
  [checkpoint](#checkpoints). If nothing at all is left, make room elsewhere on the disk first.

**Adding rows is cheap, changing them is not.** `INSERT` writes behind the rows that are there, and running queries do not
notice. After an `UPDATE` or `DELETE` the next statement that reads a column [copies it](storage-design.md#noted-changes), since running queries may still read the old one. For a moment it then exists twice, and
old versions stay in memory as long as a query uses them. Measured on a cloud machine with 4 cores and one client, median of
20 statements, with an integer key, another integer, a float and an encoded text:

| Statement | 100,000 rows | 10M rows |
|---|---|---|
| `INSERT` of 1 row | 0.2 ms | 0.2 ms |
| `INSERT` of 1 row between `BEGIN` and `COMMIT` | 0.3 ms | 0.3 ms |
| `INSERT` of 1000 rows | 2.5 ms | 2.2 ms |
| `INSERT` of 1 row with a new text | 0.4 ms | 44 ms |
| `DELETE` of 1 row | 1.0 ms | 28 ms |
| `UPDATE` of 1 row | 1.2 ms | 30 ms |

Larger changes of a table with 5M rows and 11 columns, beside DuckDB 2.0.1 on the same machine, from the [comparison](comparison-with-duckdb.md), medians of three runs:

| Query | JSSDB before | JSSDB | DuckDB |
|---|--:|--:|--:|
| `update_a_month`: two columns of 0.2M neighboring rows | 379 ms | 65 ms | 25 ms |
| `update_from_table`: values from another table, 0.16M scattered rows | 362 ms | 110 ms | 93 ms |
| `delete_a_month`: 0.2M neighboring rows | 119 ms | 8 ms | 6 ms |
| `delete_scattered`: 0.13M rows | 136 ms | 32 ms | 29 ms |
| `merge_large`: 1M rows, half of them new | 1,901 ms | 502 ms | 427 ms |
| `merge_small` | 149 ms | 54 ms | 18 ms |

Since then `merge_large` takes 227 and `merge_small` 16 ms (medians of five runs, DuckDB 371 and 12 that day). The numbers of the rows are made as
4 bytes each instead of 8, new rows are told from old ones by a set that takes rising keys 64 at a time, and a text that comes back is looked up in
the dictionary of its column once.

The first query on two or three columns after that takes 10 to 19 ms instead of 3. In `update_a_month`, about 20 of the 65 ms are for writing and syncing the log, which gets
all columns of changed rows.

- The first `INSERT` into a table that queries have [loaded](storage-design.md#loading-on-demand), and one from time to time when the reserved memory is used up, copies what is loaded: 49 ms here for the whole table.
- **A new text in an encoded column** renumbers all rows, see [dictionaries](storage-design.md#dictionary-encoded-text).
- Beside a client that inserted without a pause into the large table, a grouping of its 10M rows took 39 ms instead of 34, and an `INSERT` 0.2 ms.

`cargo run --release -p jssdb-server --example measure_writes -- NEW_DIR` repeats this.

### Creating and replacing tables

`CREATE TABLE`, `CREATE [OR REPLACE] TABLE ... AS SELECT`, [`ALTER TABLE`](sql.md#alter-table) and `DROP TABLE` follow the rules above, so a table can be rebuilt while others read it:

- **Queries see the old table or the new one, never a part or none.** One that runs keeps the old one to its end.
- The new content is computed first and then written to a file of its own. Until that is durable, nothing has changed.
  If it cannot be written, for example on a full disk, the answer is `storage` with the note that nothing was changed, and writing goes on.
- **Other writes wait** while the content is computed and stored, since it may depend on them.
- **A statement that waited meanwhile may no longer fit**, because its table has got other columns or is gone. It then fails with
  `execution` and changes nothing. If the table has the same columns as before, it applies to the new table.
- An open transaction that has changed the table gets `conflict` at `COMMIT`.
- [Views](sql.md#views) are created and dropped in the same way. If others have meanwhile dropped what a new view needs, or made a view
  that needs what is dropped, `COMMIT` answers `conflict`.
- To replace several tables in one step, do it in a [transaction](#transactions).
- With `--salvage`, damaged tables are left alone: no statement creates, replaces or drops one. That takes `jssdb recover` or `jssdb drop`.

On a cloud machine with 4 cores, from a table with 5M rows of an integer key, another integer, a float and an encoded text, two or three runs each:

| `CREATE OR REPLACE TABLE a AS` | New rows | Time |
|---|---|---|
| `SELECT g, k, sum(x) ... GROUP BY g, k` | 1,000 | 0.07 s |

Large results are gathered column by column, never as single values. Medians of three runs in the [comparison with DuckDB](comparison-with-duckdb.md), 5M new rows each:

| Query | JSSDB before | JSSDB | DuckDB 2.0.1 | Largest memory of JSSDB |
|---|--:|--:|--:|--:|
| `transform`: two joins, 14 columns | 9.29 s | 0.85 s | 1.02 s | 1.6 GiB |
| `totals_as_table`: grouping with three keys | 2.29 s | 0.42 s | 0.52 s | 0.8 GiB |

### Loading files

`jssdb serve --write --data DIR --files FILES` lets clients load the CSV and Parquet files in the directory FILES with
[`COPY`](sql.md#copy) and `CREATE TABLE ... AS FROM`:

```sql
COPY orders FROM '2027/january.csv' (DELIMITER ';')
CREATE OR REPLACE TABLE customers AS FROM 'customers.parquet'
```

**The server reads the file, with its own rights, and whoever loads a file can then read it.** So without `--files` no file is
loaded, and with it only what lies in that directory or below:

- A path is relative to the directory. Absolute paths, drives, `..` and, on Windows, any colon are refused.
- A link is followed only if it ends in the directory. Pipes and devices are refused.
- Whoever can write to the directory decides what is in it, so it should not be the database directory, or one that others can change.

Everything else is as for other writes: all rows of a file are stored or none, and running queries keep the old table.

- **Others can write while the file is read.** Only storing the rows takes a turn. If the table got other columns
  meanwhile, the statement fails and changes nothing.
- **Files are loaded one after the other**, since each uses all cores. `--memory` does not limit loading, but `--cache` does:
  what does not fit into two thirds of it [goes to a temporary file](storage-design.md#loading-on-demand).
- `query_timeout` includes reading the file, so very large ones may need a higher `--timeout`.
- In a [transaction](#transactions) `COPY` works like `INSERT`, so `DELETE` and `COPY` can exchange the rows of several tables at once.
  So can `CREATE OR REPLACE TABLE ... AS FROM`, which does not need the log.

On a cloud machine with 4 cores, a file with 5M rows of two integers, a float and a text (117 MiB as CSV), two or three runs each unless noted:

| Statement | CSV | Parquet, one run |
|---|---|---|
| `CREATE OR REPLACE TABLE ... AS FROM` | 0.7 s | 0.5 s |
| `COPY` into a table that has 5M or 10M rows | 1.1 to 1.5 s | 0.9 s |

A small query that another client repeated during the CSV runs never took longer than 9 ms.

### Checkpoints

A thread of the server makes a [checkpoint](storage-design.md#database-directory), so that the log does not grow for ever and starting
does not take longer and longer. It does so once the log has 64 MiB and at least half as many bytes as the changed tables, which
have to be written completely, or once it is [too large for the memory](storage-design.md#loading-on-demand). `jssdb serve --write --checkpoint MIB` sets the size, and 0 switches checkpoints off.

- **Queries and writes go on** while the files are written. Writes wait only for the change to the new files at the end, which takes
  a few syncs and the time to write down again what came meanwhile.
- If more than the size above (at least 16 MiB) is written meanwhile, further writes wait until the checkpoint is over, because that
  much is kept in memory. This counts towards `query_timeout`.
- A crash at any time loses nothing that was acknowledged: until the new files are complete, the old ones and the log count.
- If the new files cannot be written, for example on a full disk, they are removed, the server prints the reason, and writing goes on
  with the old log. The next attempt follows when the log has doubled. Only an error while switching to the new files
  ends writing, as in a failed write.
- A shutdown waits for a checkpoint that has begun.
- It needs room on disk for a second copy of the changed tables.

On a cloud machine with 4 cores, three checkpoints of a table with 10M rows of two integers, a float and an encoded text (268 MB) took 0.51 to
0.57 s each. A grouping of all rows, repeated all the time, never took longer than 42 ms meanwhile.

## Transactions

```
BEGIN [TRANSACTION | WORK] [mode, ...]    or   START TRANSACTION [mode, ...]
COMMIT                                    or   END
ROLLBACK
```

A transaction belongs to its connection. Between `BEGIN` and `COMMIT` it can read and change any number of tables,
and also create, replace, [load](#loading-files) and drop them.

- **It sees one version of the tables**, the one that was current at its first statement after `BEGIN`, plus its own changes.
  Others see nothing of it before `COMMIT`.
- **`COMMIT` stores all changes or none**, in all tables at once, also if the machine crashes. Changed rows are one entry of the
  [log](storage-design.md#database-directory), synced once. New tables are written to files of their own, as without a transaction. The answer has the number of rows that all statements have changed.
- **The first one wins.** If another client has updated or deleted a row since then that the transaction also updates or
  deletes, `COMMIT` answers `conflict`, and nothing is stored. The client then repeats the whole transaction. Other rows of the same table
  do not matter, nor do inserted ones. A single statement outside a transaction never conflicts, since it waits for its turn instead.
- **Whoever replaces or drops a table needs it unchanged.** If others have changed anything in it since the transaction began, `COMMIT` answers
  `conflict`, because the new content may have been computed from the old one. The same holds if somebody else has created a table of that name.
- **What a transaction has only read is not protected.** Two that each read what the other changes can both succeed,
  though one after the other they would have done something else (write skew). This is snapshot isolation, not serializability.
  [Keys and other constraints](sql.md#defaults-and-constraints) hold nevertheless: if others have stored something since the transaction began, all of its changes are checked again,
  and what would break a rule together with theirs answers `conflict`.
- **After any error only its end is accepted**, everything else is answered with `aborted`. `COMMIT` then stores nothing and
  answers `aborted`, too. Nothing remains of a transaction whose connection ends, for example because the client was idle for longer than `read_timeout`.
- **Modes:** `READ ONLY` refuses changes. `ISOLATION LEVEL` accepts `READ UNCOMMITTED`, `READ COMMITTED` and `REPEATABLE READ` and
  means the same for all three. `SERIALIZABLE` is refused, and so are savepoints, which only the [PostgreSQL protocol](postgres.md) has.

An open transaction keeps its version of the tables in memory, and its own copy of every table it has changed. This is not limited by
the memory limit of queries. After an `UPDATE` or `DELETE` the columns that are read next are copied, and after `COMMIT` once more. Rows that were only inserted are kept aside. If the transaction
then reads that table, they are added to its version, and one of the next writes to the table has to copy it.

## Web pages

A page in a browser can send requests to any port of the machine it runs on, also to this one. None of them is executed:

- A request has to begin with `SQL` or `JQIR`, a space and a number. What a browser sends begins with an HTTP method and
  a path or address, or with the binary start of TLS or TURN, and a page cannot change that.
- After a wrong beginning the server answers with one `ERROR` line and closes the connection. The rest, which a page can choose
  freely, is thrown away.

Tests send such requests. It was also tried with Chromium's `fetch`, forms, beacons, web sockets and WebRTC. This
protects from pages, not from programs, and a proxy that puts HTTP in front of the server would remove the protection.

## Limits

| `Options` field | Default | |
|---|---|---|
| `max_request_bytes` | 1 MiB | |
| `max_connections` | 32 | one thread each |
| `max_running` | 8 | queries executed at once; others wait |
| `short_query` | 100 ms | for one more query beside them, see below; zero for none |
| `read_timeout` | 30 s | for a whole request, counted from the last response, so also for idling |
| `write_timeout` | 30 s | for each write, not for the whole response |
| `query_timeout` | 5 min | from the complete request to the finished result; `None` for no limit |
| `max_result_rows` | 1,000,000 | more is an error, never a cut-off result |
| `cache_bytes` | no limit; `jssdb serve`: half of the memory | columns of table files that stay in memory between queries, see below; for a query that needs more, see [reading in pieces](storage-design.md#loading-on-demand) |
| `limits`, `backend` | engine defaults | 2 GiB of memory per query, `jssdb serve --memory MIB` |

An announced size never causes an allocation by itself.

**Memory for tables.** Columns are [read from the table files](storage-design.md#loading-on-demand) when the first query needs them, so that query takes
longer. They stay for the next ones up to `cache_bytes`, which `jssdb serve --cache MIB` sets; beyond that, those not used for the longest
time are given back after each query. It is no hard limit: the columns that running queries read come on top, and so does what was changed since the last checkpoint. If
the queries regularly need more than the limit, they read files each time.

`jssdb serve --timeout MS` sets `query_timeout`, and 0 removes it. Five minutes should not get in the
way of a sensible query, while a join written by mistake does not occupy the machine for hours.

## Many clients at once

At most `max_running` queries are executed at once. Further ones wait in order of arrival, which
counts towards `query_timeout`, and leave the queue when they are stopped. A query that starts while
`n` are running, itself included, gets one n-th of the threads and keeps them to its end. A `Runner`
is told `n` and should do the same. `jssdb serve --running N` sets the limit. For the reasons see
[measurements](performance-results.md#concurrent-clients-and-memory-limits).

Long queries would make short ones wait, and nobody knows for sure beforehand which is which. So there is
one more place for trials. A query is tried there once it has waited for `short_query`, or at once if
that long no query got a turn. If it does not finish within `short_query`, it is stopped, keeps its place in
the queue and starts again from the beginning at its regular turn. So:

- Each query has at most one trial and long ones are still served in order of arrival, so none
  waits for ever. While a query is being tried, later ones may take a place that becomes free.
- The work of a failed trial is lost: at most `short_query`, plus the time to the query's next check, on
  one of `max_running` + 1 places.
- Trials take turns too. Behind many new long queries, a short one waits up to `short_query` for each.
- A `Runner` may be called twice for one query, the first time with a token that fires early.

`jssdb serve --short MS` sets `short_query`, and 0 switches trials off.

## Stopping a query

A query is stopped by its time limit, by a shutdown, and when its client leaves. For the last, one
thread peeks at the connections of running queries every 50 ms, without consuming anything. A
`Runner` given to `serve_with` gets a `Cancel` token and has to check it; one that does not
cannot be stopped.

## Shutdown

`shutdown` lets a change that is already being stored finish and answers it. It stops accepting, closes connections that are waiting for a request, stops running
queries, whose clients get `ERROR shutdown`, and returns when all are closed. Answers that are
already being sent are completed.

## Clients of PostgreSQL

`jssdb serve --postgres PORT` opens a second port for [psql and drivers](postgres.md).

## Known limits

- Nobody can ask for a [checkpoint](#checkpoints) while the server runs. Until the log is large enough for
  one, deleted rows stay on disk.
- `max_result_rows` does not hold for the rows of a change. The memory limit holds for finding them.
- A query stops at its next check, see [execution](execution-engine.md#stopping-a-query).
- While a further request waits to be read, it hides that the client has closed the connection. The
  query then runs on until it ends or reaches the time limit.
- Parsing, planning and sending the answer do not check the time limit.
- `max_result_rows` is checked after execution. The [memory limit](execution-engine.md#memory-limit)
  holds per query and not for finished results, so plan for `max_running` + 1 times the limit, and more for
  results being sent. Running out of memory ends the process for everyone.
- A query that takes longer than `short_query` waits for its regular turn, and nothing else has priority.
- A client that reads slowly but steadily can hold its connection indefinitely.
- Waiting connections check for a shutdown every 50 ms.
