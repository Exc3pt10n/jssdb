# Clients of PostgreSQL

`jssdb serve ... --postgres PORT` also answers clients that speak the protocol of PostgreSQL, version 3, so that existing drivers and
tools can be used. It is a second door to the same [server](server.md): same tables, same transactions, same limits.

```
jssdb serve --data DIR --postgres 5433
psql "host=127.0.0.1 port=5433 user=me dbname=any"
```

In a program, `ServerHandle::serve_postgres(listener)` opens it. It is written with the standard library alone.

**There is no password and no encryption**, so the port is only opened on a loopback address, and there is no option to change
that. Any user name and database name are accepted, and a password is never asked for. Every program and user on the machine can
connect. Changes need `--write`, as before.

**The SQL is JSSDB's**, [described here](sql.md), and not PostgreSQL's. Only the forms below were added. Names are not folded to lower
case, NULLs come last also with `DESC`, and `SUM` of integers fails where it leaves the i64 range. `INTEGER` and `SMALLINT` are accepted
in casts of single values and parameters, with a check of their range. Columns need `BIGINT`.

## What was tried

By hand on Linux, with reading and writing all types, parameters, transactions and errors:

| Client | Version | |
|---|---|---|
| psql | 16 | works, also `\d`, `\d t`, `\dt+`, `\l`, `\dn` |
| psycopg 3, psycopg2, asyncpg, pg8000 for Python | 3.3.11, 2.9.13, 0.32, 1.31 | work, also pipelines, cursors and cancelling |
| pgJDBC for Java | 42.7.15 | works, also batches, `setFetchSize` and `DatabaseMetaData`. With `preferQueryMode=simple` integer parameters do not |
| pgx, lib/pq for Go | 5.14, 1.12 | work, also batches |
| pg, postgres for Node.js | 8.23, 4.4.0 | work |
| Npgsql for .NET | 8 | works, also `GetSchema` |
| psqlODBC | 16 | works, also listing tables and columns |
| SQLAlchemy | 2.1 | works with psycopg 3, psycopg2 and pg8000, also inspecting and reflecting tables |
| Apache Superset | 6.1.0 | works: finding tables, datasets, charts with groups, filters, time grains and top series, SQL Lab |
| pgAdmin | 9.20 | works: the tree down to columns, table data, properties and SQL of a table, dashboard (without figures on transactions and rows read). Its query tool and statistics tab were not tried |

The charts in Superset returned the same as with PostgreSQL 16 for the same table of 20,000 rows. Power BI, Tableau, DBeaver and Metabase
were not tried, only the drivers that they use.

## Types

| JSSDB | PostgreSQL | |
|---|---|---|
| i64 | `int8` | parameters may also be `int2`, `int4` and `oid` |
| f64 | `float8` | also `float4` |
| bool, utf8, date | `bool`, `text`, `date` | also `varchar`, `bpchar`, `name` |
| timestamp | `timestamp` | |
| timestamptz | `timestamptz` | always shown in UTC, whatever `TimeZone` the client sets |
| decimal | `numeric` | up to 38 digits. A parameter with more is an error. One may have an exponent, such as `6E-8` |

Text and binary form are both supported, for parameters and results.

## Parameters

`$1`, `$2` and so on stand for values and can be used wherever a literal can, also behind `LIKE` and `LIMIT`. The type comes from the client
or else from the first use in the statement; if nothing says anything, it is text. A statement is compiled again with the values each
time it is executed, so preparing saves no time, and the plan fits the values.

Whether a result is a decimal or an f64 can depend on the digits of a parameter. It is then sent as what was announced when the
statement was prepared. If the table has been given other columns since, the statement fails.

## System tables

`pg_catalog` and `information_schema` tell drivers and tools what there is. All tables of `pg_catalog` in PostgreSQL 16 exist with
all their columns, and those of its views that describe tables, roles and settings. All
documented views of `information_schema` are there except `sql_...`.

- Filled are those about tables, views, columns, types, schemas, the database, the one user and settings. What JSSDB does not have, such as
  indexes and comments, is empty, and so is everything about [constraints and defaults](sql.md#defaults-and-constraints), although they hold. So are the statistics of `pg_stat_...`, except for the number of rows and
  the client's own connection in `pg_stat_activity`.
- They show the tables as the transaction sees them. The number (`oid`) of a table follows from its name, so a table that is
  dropped and created again keeps it.
- `reltuples` is the number of rows, and `pg_table_size` the bytes in memory.
- Everybody is the owner of everything. `has_table_privilege` tells whether the server allows changes.

Queries of system tables are read by [their own small interpreter](../crates/jssdb-server/src/postgres/catalog/mod.rs) and not by JSSDB's SQL
frontend. It follows PostgreSQL, also in folding names to lower case, and knows much that `sql.md` lacks: arrays, `regclass`, regular
expressions, subqueries that depend on the outer query, `LATERAL`, `WITH RECURSIVE`, `string_agg` and some 80 functions. It takes any query
that names a system table, and those without a table that call a function such as `current_setting`. **System tables and other tables cannot be
in the same query.** Missing are `RIGHT`, `FULL` and `NATURAL JOIN`, `USING`, `INTERSECT`, `EXCEPT` and window functions
other than `row_number`. Unlike PostgreSQL, it does not complain about a column that is neither grouped nor aggregated.

About 190 queries, among them those of psql, pgJDBC, Npgsql, SQLAlchemy and pgAdmin, are compared in a test with what PostgreSQL 16 answers. With 600
tables of 25 columns, listing all 16,000 columns takes a quarter of a second in the cloud.

## Statements

- Several statements in one text, and all up to a `Sync`, are stored together or not at all if they contain changes and no
  transaction is open, as in PostgreSQL.
- [Transactions](server.md#transactions) are those of the server. Their isolation is what PostgreSQL calls `REPEATABLE READ`, which is
  therefore also what a client gets that asks for less. `SERIALIZABLE` is refused. `SAVEPOINT`, `ROLLBACK TO` and `RELEASE` work, up to
  1000 in a transaction. Changing a table after a savepoint copies it, because its old version is kept.
- `SET`, `RESET` and `SHOW` know the settings that drivers use. `statement_timeout` works, up to the limit of the server.
  `default_transaction_read_only` works, too. Others, such as `search_path`, `TimeZone` and `work_mem`, are kept and have no effect. Unknown ones
  are an error.
- `SELECT` without `FROM`, `x::type`, `public.t` for the table `t`, `version()`, `current_schema()`, `current_database()`, `current_user`,
  `pg_backend_pid()`.
- Columns without an alias are named as in PostgreSQL: `count`, `max`, `?column?`. A repeated name gets a number, `id` and `id_1`, where
  PostgreSQL repeats it.
- [`CREATE TABLE`, `DROP TABLE`](sql.md#create-table-and-drop-table), [`ALTER TABLE`](sql.md#alter-table), [`CREATE VIEW` and `DROP VIEW`](sql.md#views), also in a transaction.
- [`COPY`](sql.md#copy) reads files in the [directory of the server](server.md#loading-files) and expects a header.
  Without `COPY ... FROM STDIN`, `\copy` of psql does not work.
- Not there: `LISTEN`, SQL cursors, `EXPLAIN`, so Superset cannot estimate the cost of a query.
- Errors have an SQLSTATE and mostly a position. `42P01` is an unknown table, `42703` an unknown column, `0A000` something that JSSDB cannot do,
  `23505` a key that is there twice, `23503` a violated foreign key, `23514` a violated `CHECK`, `23502` a missing value, `40001` a transaction to be repeated, `57014` a statement that was stopped.

## Limits

Those of the [server](server.md#limits) hold, with these differences. A connection may be idle as long as it likes, because pools
keep theirs open; a message that has begun must arrive within `read_timeout`. So a client that begins a transaction and then does
nothing holds the old versions of the tables in memory until it leaves. The connections of both protocols count together towards
`max_connections`. The result of a query is computed completely before its first row is sent, also if the client asks for portions.

## Web pages

What [holds](server.md#web-pages) for the first port holds here: nothing that a page in a browser can send is executed. A connection has to
begin with the length of its first message, at most 10,000. Read as a number, the beginning of HTTP, TLS or TURN is larger. The server then
closes without a word. Tests send such beginnings. It was also tried with Chromium's `fetch`, forms, beacons, web sockets and WebRTC.
