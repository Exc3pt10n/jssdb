# SQL frontend

`jssdb-sql` translates one `SELECT` statement into a JQIR plan. [`INSERT`](#insert), [`DELETE` and `UPDATE`](#delete-and-update), [`MERGE`](#merge), and
[`CREATE TABLE`](#create-table-and-drop-table) use plans, too. The plan goes through the
same validator and backends as any other; no executor knows about SQL. The lexer and
the recursive-descent parser are written by hand and have no dependencies.

```rust
let query = jssdb_sql::compile(sql, &db)?;               // Err(SqlError)
let plan = validate(query.plan.clone(), &db)?;
let mut r = execute(&plan, &db, backend, limits)?;
query.strip_hidden(&mut r.schema, &mut r.rows);
let text = r.schema.fields[0].show(&r.rows[0][0]);
```

**Do not skip `strip_hidden`.** `ORDER BY` on something that is not selected adds a
trailing output column. JQIR orders only the outermost sort, so the plan cannot drop the
column again and the caller has to. It also marks the columns that hold dates or timestamps, whose
values are integers; `Field::show` turns them into text.

`SqlError` has a kind (`Syntax`, `Unsupported`, `Semantic`, `TooLarge`), a message, a byte
offset, and a line and column. `Unsupported` means the query may be valid SQL.

## Supported

```
[WITH [RECURSIVE] name [(column, ...)] AS (SELECT ...), ...]
SELECT [DISTINCT | DISTINCT ON (key, ...)] expr [[AS] name], *, table.*
[FROM table [[AS] name [(column, ...)]] | (SELECT ...) [[AS] name [(column, ...)]]
, ... | CROSS JOIN ... | [INNER | LEFT | RIGHT | FULL [OUTER]] JOIN ... ON condition | USING (column, ...)]
  a table or subquery can be followed by PIVOT (...) or UNPIVOT (...)
WHERE, GROUP BY key | ROLLUP (key, ...) | CUBE (key, ...) | GROUPING SETS ((key, ...), ...), HAVING
UNION | INTERSECT | EXCEPT [ALL] SELECT ...
ORDER BY key [ASC | DESC] [NULLS FIRST | NULLS LAST], ...
LIMIT n [OFFSET m]
```

- Operators, loosest first: `OR`; `AND`; `NOT`; `IS [NOT] NULL`, `IS [NOT] TRUE`, `IS [NOT] FALSE`; `= <> != < <= > >=`;
  `[NOT] BETWEEN`, `[NOT] IN (literals)`, `[NOT] IN (SELECT ...)`, `[NOT] EXISTS (SELECT ...)`, `[NOT] LIKE 'pattern'`, `[NOT] ILIKE 'pattern'`; `+ -`; `* / %`; unary `-`.
- `COUNT(*)`, `COUNT`, `SUM`, `MIN`, `MAX`, `AVG`, each also with `DISTINCT`, and `COUNT_IF(c)`, `BOOL_AND(c)`, `BOOL_OR(c)`.
- `MODE(x)`, the most frequent value; `ARG_MAX(x, y)` and `ARG_MIN(x, y)`, also `MAX_BY` and `MIN_BY`, the x where y is largest or smallest; `ANY_VALUE(x)`.
- `MEDIAN(x)`, `QUANTILE_CONT(x, 0.9)`, `QUANTILE_DISC(x, 0.9)` and `PERCENTILE_CONT(0.9) WITHIN GROUP (ORDER BY x)`, `PERCENTILE_DISC` likewise.
- `STDDEV(x)` or `STDDEV_SAMP`, `STDDEV_POP`, `VARIANCE(x)` or `VAR_SAMP`, `VAR_POP`.
- `STRING_AGG([DISTINCT] x, ', ' [ORDER BY y, ...])`, also `GROUP_CONCAT` and `LISTAGG`, and with `WITHIN GROUP (ORDER BY y)`: all values as one text.
- `aggregate(...) FILTER (WHERE condition)` for all of them.
- `GROUPING(key, ...)`, which tells [subtotals](#rules) from groups.
- Dates and timestamps: `DATE '2013-07-14'`, `TIMESTAMP '2013-07-14 20:38:47'`,
  `EXTRACT(SECOND | MINUTE | HOUR | DAY | MONTH | YEAR FROM t)`, `DATE_TRUNC('second' | 'minute' | 'hour' | 'day' | 'week' | 'month' | 'quarter' | 'year', t)`,
  `DATE_DIFF('unit', a, b)`, also `DATEDIFF`, with the same units: how many of them begin after `a` and up to `b`, so it is 1 hour from 9:59 to 10:01, and only for `week` how often seven days have passed,
  `EXTRACT(EPOCH FROM b - a)`, the seconds between two points in time as f64, and `EXTRACT(EPOCH FROM t)` or `EPOCH(t)`, those since 1970,
  `TO_DATE('text', 'format')` and `TO_TIMESTAMP('text', 'format')` of constants, a date plus or
  minus days, the days between two dates, and `t + INTERVAL '3' DAY`, also in `WEEK`, `MONTH`, `QUARTER`, `YEAR`, `HOUR`, `MINUTE` and `SECOND`.
  A day that the new month lacks becomes its last one: a month after January 31 it is February 28.
- `CURRENT_DATE` or `TODAY()`, `NOW()` or `CURRENT_TIMESTAMP`, a point in time, and `LOCALTIMESTAMP`, the same as a `TIMESTAMP`. See [the current time](#rules).
- `YEAR(t)`, `MONTH(t)`, `DAY(t)`, `HOUR(t)`, `MINUTE(t)` and `SECOND(t)`, `DATE_PART('unit', t)` and `EXTRACT` also with `QUARTER`, `WEEK` and `ISOYEAR` of ISO 8601, `ISODOW`, 1 on Mondays and 7 on Sundays,
  `DOW`, 0 on Sundays, and `DOY`, the day of the year; `LAST_DAY(t)`, `ADD_MONTHS(t, n)`, `DATE_ADD(t, INTERVAL 3 MONTH)` and `DATE_SUB`.
- `CAST(x AS DOUBLE)`, `BIGINT` and `DECIMAL(digits, places)` between all numbers, and `CAST` between dates and timestamps and of text literals to them.
  `x::type` means the same. `INTEGER` is read as `BIGINT`. `BOOLEAN` is accepted only for texts, for a value that already has the type and for `NULL`.
- **Rounding.** A half is rounded away from zero, so 2.5 becomes 3 and -2.5 becomes -3, with one exception: `CAST` of an f64 to `BIGINT` takes the even one, 2.
  `ROUND(x, places)` of an f64 stays an f64 and looks at its exact value: 2.675 as an f64 is a little less, so it becomes 2.67. `CAST` to
  `DECIMAL(18, 2)` multiplies first and gives 2.68. All of this is the same in DuckDB. A result that does not fit is an integer overflow.
- `CAST(x AS VARCHAR)` or `TEXT` of every type: `2027-01-31`, `2027-01-31 10:00:00.25`, `1.50` for a decimal with two places, `true`, `1.0` and `1e+20` for f64.
- `CAST(text AS type)` to `BIGINT`, `DOUBLE`, `DECIMAL`, `DATE`, `TIMESTAMP`, `TIMESTAMPTZ` and `BOOLEAN`, spaces around it aside. Too many decimal
  places are rounded. A text that is no such value stops the query and is named in the message; `TRY_CAST` gives NULL instead.
  Stricter than DuckDB: `1.5` is no `BIGINT`, a date has the form `2027-01-31`, a boolean is `true`, `t`, `1`, `false`, `f` or `0`.
- `CASE WHEN c THEN x ... [ELSE y] END` and `CASE v WHEN w THEN x ... [ELSE y] END`.
- `COALESCE(x, ...)`, `IFNULL(x, y)` or `NVL`, `NULLIF(x, y)`, and `IF(c, x, y)` or `IIF`.
- `GREATEST(x, ...)` and `LEAST(x, ...)`, which leave out what is NULL.
- `(SELECT ...)` as a value.
- Window functions in `SELECT`, `QUALIFY` and `ORDER BY`, with `OVER ([PARTITION BY ...] [ORDER BY ...] [frame])`:
  `ROW_NUMBER()`, `RANK()`, `DENSE_RANK()`, `PERCENT_RANK()`, `CUME_DIST()`, `NTILE(parts)`, `LAG(x [, rows [, default]])` and `LEAD` likewise,
  `FIRST_VALUE(x)` and `LAST_VALUE(x)`, both also with `IGNORE NULLS`, `NTH_VALUE(x, n)`, `COUNT`, `SUM`, `MIN`, `MAX`, `AVG` and those made of them, such as `BOOL_AND`.
- Frames: `ROWS`, `RANGE` or `GROUPS`, then `BETWEEN a AND b` or only `a`, each being `UNBOUNDED PRECEDING`, `2 PRECEDING`, `CURRENT ROW`, `2 FOLLOWING`
  or `UNBOUNDED FOLLOWING`; for `RANGE` over dates and timestamps `INTERVAL '7' DAY PRECEDING`, also in `HOUR`, `MINUTE` and `SECOND`.
- `WINDOW w AS (...)` after `HAVING` for `OVER w` and `OVER (w ROWS ...)`, and behind it `QUALIFY condition`, which filters by window functions.
- `ROUND(x, places)`; for i64 and decimals it is the same as `CAST(x AS DECIMAL(18, places))`, and with more than 18 digits as `DECIMAL(38, places)`.
  A division of decimals directly inside of either, such as `ROUND(amount * part / total, 2)`, is computed on integers and exact.
- `SQRT(x)`, NaN for a negative number.
- `ABS(x)`, `SIGN(x)`, `MOD(x, y)` or `x % y`, which has the sign of `x`; `FLOOR(x)`, `CEIL(x)` and `TRUNC(x)`, without decimal places but of the same type for an f64;
  `POWER(x, y)`, `EXP(x)`, `LN(x)` and `LOG10(x)` or `LOG(x)`, all f64.
- `a || b` joins texts and converts other types as `CAST(x AS VARCHAR)` does. It is NULL if one part is, and binds weaker than `+`, stronger than comparisons.
  `CONCAT(a, b, ...)` leaves out what is NULL.
- `LOWER(s)`, `UPPER(s)`.
- `SUBSTRING(s FROM a FOR b)` or `SUBSTRING(s, a, b)`, the length being optional, counted from 1. `LEFT(s, n)` and `RIGHT(s, n)`, where a negative `n` leaves so many characters out at the other end.
- `LENGTH(s)`, the number of characters; `POSITION(part IN s)`, `STRPOS(s, part)` or `CHARINDEX(part, s)`, from 1, and 0 if it is not there; `CONTAINS(s, part)`, `STARTS_WITH` and `ENDS_WITH`.
- `TRIM(s)`, `LTRIM` and `RTRIM` for spaces, `TRIM(BOTH | LEADING | TRAILING 'x' FROM s)` or `TRIM(s, 'x')` for other characters.
- `REPLACE(s, part, other)`, `SPLIT_PART(s, ';', n)`, counted from the end if `n` is negative, and `CONCAT_WS(', ', a, b, ...)`, which leaves out what is NULL.
- `LPAD(s, length, fill)` and `RPAD`, which also cut longer texts, for a constant length up to 1,000 and a constant fill. Other types become texts first.
- `STRLEN(s)`, the length in bytes, and `REGEXP_REPLACE(s, 'pattern', 'replacement')`.
- `WITH RECURSIVE r AS (SELECT ... UNION [ALL] SELECT ... FROM r JOIN ...)`: the last part runs again and again on the rows that
  the round before added, until there are none. It reads `r` once, in `FROM`, and has no grouping, window function, outer join, `ORDER BY` or `LIMIT`.
  The first part decides the types. `UNION` drops rows that came before, so it also ends with relations that go in a circle;
  with `UNION ALL` such a query fails after 10,000 rounds.
- Comments `-- ...` and `/* ... */`, and one trailing `;`.

Everything else is an error. Notably missing: `EXCLUDE` in frames, `DISTINCT` and ordered aggregates as window functions, other scalar
functions, aggregates that give lists such as `ARRAY_AGG`, and subqueries in `GROUP BY`, `ON` and aggregates. A message about a missing function often says what does the same.
Tables can be written as `public.name`, but there are no other schemas.

## INSERT

```
INSERT INTO table [(column, ...)] VALUES (expr | DEFAULT, ...), ...
INSERT INTO table [(column, ...)] SELECT ...
```

`jssdb sql "INSERT INTO t ..." --data DIR` adds rows to a stored table, all or none, also if the machine crashes: they
are one [append](storage-design.md) to the log. A server accepts it [if told to](server.md#writing). Tables from `--table` can only be read.

- Columns that are not named get their [default](#defaults-and-constraints), or NULL. If one cannot be NULL, that is an error.
- A value is converted as by `CAST` to the type of its column. A decimal with more places than the column has is rounded;
  what would lose decimal places, such as f64 to i64, is an error without a written `CAST` or `ROUND`, and so is a text for a number, where DuckDB rounds. In `VALUES`, a literal such as `0.5` or
  `'2020-02-29'` fits a decimal or a date. In a `SELECT` it is an f64 or a text, so write `DATE '2020-02-29'`.
- The query is any that is described above, also with `WITH` and `UNION`. It may read the table itself and sees its old rows.
- Rows are stored in the order of `ORDER BY`, if there is one. Sorting by a column that is often filtered makes that
  filter [faster](storage-design.md).
- If anything fails, such as a division by zero, nothing is added.
- Not possible: `DEFAULT VALUES`, `RETURNING`, `ON CONFLICT`, and subqueries in `VALUES`.

Programs call `compile_statement`, let `Insert::prepare` compute the rows and pass them to `Store::append`. The memory
limit holds for the query, but the rows are not counted once it has returned them.

## DELETE and UPDATE

```
DELETE FROM table [[AS] name] [USING source, ...] [WHERE condition]
UPDATE table [[AS] name] SET column = expr, ... [FROM source, ...] [WHERE condition]
```

A source is what can stand in `FROM`: tables, views, subqueries and joins. Subqueries can also be used in `SET` and `WHERE`, under the same rules as in `SELECT`.

`jssdb sql "DELETE FROM t WHERE ..." --data DIR` changes a stored table. A statement takes effect completely or not at all,
also if the machine crashes. **Without `WHERE` it applies to every row**, and nothing can be undone. A server accepts
it [if told to](server.md#writing). Tables from `--table` can only be read.

- A row is changed if the condition is true for it, not if it is NULL.
- Expressions see the old values, so `SET a = b, b = a` swaps two columns. A new value is converted as by
  `CAST` to the type of the column. What would lose decimal places, such as f64 to i64, is an error. `SET a = DEFAULT` gives the [default](#defaults-and-constraints) of the column.
- If anything fails, such as a division by zero or a NULL in a column that allows none, nothing is changed.
- Updated rows move to the end of the table. No result depends on that, only [speed](storage-design.md#removing-rows).
- All that is read, also from the table itself, is as it was before the statement.
- If a row fits several rows of the sources, they must give it the same new values. **Otherwise the statement fails.** PostgreSQL and DuckDB
  would take any of them, and nobody would notice. `DELETE` needs only one that fits.
- Not possible: `RETURNING`, `ORDER BY`, `LIMIT` and `WITH` before the statement.

`UPDATE prices SET amount = new.amount FROM new WHERE prices.item = new.item` takes over new prices.

Programs call `compile_statement`, let `Change::prepare` find the rows with a backend of their choice, and pass the
result to `Store::replace_rows`. Rows are searched in pieces of 2^20, so the memory limit holds per piece. With other tables the pieces have
2^22 rows, and each piece reads these tables again. The positions of the rows and what a piece
finds are not counted; new rows go to a temporary file when they are many. [What it costs](storage-design.md#deleting-and-changing-rows).

## MERGE

```
MERGE INTO table [[AS] name] USING source ON condition
  WHEN MATCHED [AND condition] THEN UPDATE SET column = expr, ... | DELETE | DO NOTHING
  WHEN NOT MATCHED [BY TARGET] [AND condition] THEN INSERT [(column, ...)] VALUES (expr, ...) | DO NOTHING
  WHEN NOT MATCHED BY SOURCE [AND condition] THEN UPDATE SET ... | DELETE | DO NOTHING
```

Changes, deletes and inserts rows in one statement, for example to load a delivery that has new and changed items. Each `WHEN` can be used several times, up to 16 in all: for every row
the first one counts whose condition is true.

`MERGE INTO stock USING (SELECT 7 AS item, 20 AS pieces) new ON stock.item = new.item WHEN MATCHED THEN UPDATE SET pieces = new.pieces
WHEN NOT MATCHED THEN INSERT (item, pieces) VALUES (new.item, new.pieces)` writes one row, whether it was there or not.

- `NOT MATCHED` are rows of the source that fit no row of the table, `NOT MATCHED BY SOURCE` rows of the table that fit none of the source.
- All of it sees the table as it was before. If several rows of the source fit one row of the table, they must do the same to it, or the statement fails.
  Several new rows with the same key are all inserted, unless the table has a [constraint](#defaults-and-constraints) against it. So are those of two
  transactions that are open at the same time and both insert the same key.
- The rules for values are those of [`INSERT`](#insert) and [`UPDATE`](#delete-and-update). A column
  that an `INSERT` leaves out, or for which it says `DEFAULT`, gets its default. The number of rows it reports counts all three kinds.
- A source of 1M rows that changes 500,000 and adds 500,000 took 0.4 s with a table of 5M rows, on 4 cores.
- Not possible: subqueries in `ON`, `UPDATE SET *`, `INSERT *`, `INSERT DEFAULT VALUES` and `RETURNING`.

## Transactions

`BEGIN`, `COMMIT` and `ROLLBACK` make several statements one. Only the server has connections that can hold a transaction;
[its documentation](server.md#transactions) says what is guaranteed. With `jssdb sql` every call stands for itself.

## CREATE TABLE and DROP TABLE

```
CREATE [OR REPLACE] TABLE [IF NOT EXISTS] table (column type [NOT NULL | NULL] [DEFAULT expr] [constraint ...], ... [, constraint, ...])
CREATE [OR REPLACE] TABLE [IF NOT EXISTS] table AS SELECT ...
DROP TABLE [IF EXISTS] table [CASCADE | RESTRICT]
```

`jssdb sql "CREATE TABLE ..." --data DIR` makes, replaces or drops a stored table, completely or not at all, also if the machine
crashes. DIR must exist, but may be empty. A server accepts these statements [if told to](server.md#creating-and-replacing-tables).

- Types are `BIGINT`, `DOUBLE`, `VARCHAR` or `TEXT`, `BOOLEAN`, `DATE`, `TIMESTAMP`, [`TIMESTAMPTZ`](#rules) and `DECIMAL(digits, places)`. `INTEGER`, `FLOAT` and
  `VARCHAR(20)` are refused here, because the limits they promise would not be kept.
- `AS SELECT` takes any query. Its output names become the column names. **Every column can then be NULL**, as in DuckDB and
  PostgreSQL, even if the query yields none. To have `NOT NULL`, create the table with columns and fill it with `INSERT ... SELECT`.
- `OR REPLACE` exchanges the table with all its rows and columns in one step. The query may read the table itself and sees its old rows.
- Rows are stored in the order of `ORDER BY`, as for [`INSERT`](#insert), and text that repeats is [encoded](storage-design.md#dictionary-encoded-text).
- `IF NOT EXISTS` does not run the query if there is such a table, whatever its columns.
- A table that a [view](#views) needs is only dropped with `CASCADE`, and the view with it. It is not replaced by one without the
  columns that the view reads.
- What stands behind a column or after all columns is described under [defaults and constraints](#defaults-and-constraints).
- Not possible: temporary tables, and columns together with `AS`.

Programs call `compile_statement`, let `Define::prepare` compute the table and pass it to `Store::switch_tables`. The memory
limit holds for the query, but the rows are not counted once it has returned them.

## Defaults and constraints

```
column type [DEFAULT expr] [[CONSTRAINT name] PRIMARY KEY | UNIQUE | CHECK (condition) | REFERENCES table [(column)]] ...

[CONSTRAINT name] PRIMARY KEY (column, ...)
                  UNIQUE (column, ...)
                  CHECK (condition)
                  FOREIGN KEY (column, ...) REFERENCES table [(column, ...)]
```

```sql
CREATE TABLE orders (
  id BIGINT PRIMARY KEY,
  customer BIGINT NOT NULL REFERENCES customers,
  state TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'sent', 'paid')),
  ordered DATE, sent DATE, CHECK (sent >= ordered)
)
```

**A statement that would leave a row that breaks a rule changes nothing** and names the constraint. What counts is the state after the whole statement,
so `SET id = id + 1` works for a primary key. In a transaction every statement is checked, and the whole again [at `COMMIT`](server.md#transactions) if others
have stored something meanwhile.

- **`DEFAULT`** is what a column gets that `INSERT` or the file of a [`COPY`](#copy) does not name. It is **one value, computed when the table is created**. So there is no number that
  counts up, and the current time is refused, as in `CHECK`. An `INSERT` can name it: `VALUES (7, CURRENT_DATE)`.
- **`CHECK`** is violated by rows for which the condition is false, not by NULL. It may use all columns of the row, but no subqueries, aggregates and window functions.
- **`UNIQUE`** allows any number of rows with NULL in one of its columns. `PRIMARY KEY` allows none, and there is one for each table at most.
- **`FOREIGN KEY`**: each row with no NULL in the columns needs a row with these values in the other table, in columns that are its primary key or `UNIQUE`. Without names,
  the primary key is meant. As long as rows refer to another one, that cannot be deleted or get another key. `ON DELETE` and `ON UPDATE` can only say `NO ACTION` or `RESTRICT`, which mean the same.
- A constraint without a name gets that of PostgreSQL: `orders_pkey`, `orders_customer_fkey`, `orders_state_check`, and `t_a_b_key` for `UNIQUE (a, b)`.
- A table that another one refers to is only dropped with `CASCADE`, which drops the foreign key and leaves the other table. The same goes for its key.
- `CREATE TABLE ... AS SELECT` has no constraints. Add them with [`ALTER TABLE`](#alter-table).
- **What it costs:** there is no index. Each statement looks for the changed keys in the whole column and skips the parts whose smallest and largest value rule them out. One
  row inserted into a table of 5,000,000 rows with a primary key, a foreign key and a `CHECK` took 1 ms instead of 0.3 in the cloud. So insert many rows with one statement.
- `jssdb append` and `jssdb drop` obey constraints, too, and `jssdb import` does not replace a table that has any. The tables of the [platform](platform.md) have rules of their own instead.
- Not possible: `DEFERRABLE`, `NOT VALID`, `MATCH FULL`, `EXCLUDE`, generated columns and sequences, and `DOUBLE` in a key.

## ALTER TABLE

```
ALTER TABLE [IF EXISTS] table step, ...

step: ADD [COLUMN] [IF NOT EXISTS] column type [NOT NULL] [DEFAULT expr] [constraint ...]
      DROP [COLUMN] [IF EXISTS] column [CASCADE | RESTRICT]
      RENAME [COLUMN] column TO name
      ALTER [COLUMN] column [SET DATA] TYPE type [USING expr]
      ALTER [COLUMN] column SET NOT NULL | DROP NOT NULL
      ALTER [COLUMN] column SET DEFAULT expr | DROP DEFAULT
      ADD constraint
      DROP CONSTRAINT [IF EXISTS] name [CASCADE | RESTRICT]
      RENAME TO name
```

All steps take effect together or not at all, each on what the one before it has made. `IF EXISTS` and `IF NOT EXISTS` skip what does not fit.

- A new column has its default in every row, or NULL. So without a default it can only be `NOT NULL` if the table is empty.
- A new [constraint](#defaults-and-constraints) is checked with all rows. Another default applies to later rows only.
- A column that a constraint uses is only dropped with `CASCADE`, and the constraint with it. A new name for a column or table is put into all constraints, also those of other tables.
- **Another type** converts the values as [`INSERT`](#insert) does: what would lose decimal places, or make a number of a text, needs `USING` with a
  written `CAST` or `ROUND`, such as `ALTER p TYPE BIGINT USING CAST(ROUND(p) AS BIGINT)`. The expression sees the table as it was before the
  statement. If one value does not fit, nothing is changed.
- **If columns are added, dropped or get another type, the whole table is written anew**, as by `CREATE OR REPLACE TABLE`, and mostly also for `SET NOT NULL`. Others read the
  old one meanwhile, and writes wait. Names, defaults and constraints are changed without writing rows. After a new type the rows may be stored in another order.
- A [view](#views) that needs what is dropped or renamed makes the statement fail. `DROP ... CASCADE` drops it, too. Views are not rewritten for a new name.
  One case is not noticed: if a subquery in the view names the column without its table, and a table around it has one of the same name, the view means that one afterwards. So write `t.column` there.
- If a column gets two types in one statement, both convert the value from before the statement.
- Not possible: `SET SCHEMA`, `SET STATISTICS` and other settings of PostgreSQL, and `ALTER VIEW`.

## Views

```
CREATE [OR REPLACE] VIEW [IF NOT EXISTS] view [(column, ...)] AS SELECT ...
DROP VIEW [IF EXISTS] view [CASCADE | RESTRICT]
```

A view is a stored query under a name. Queries read it like a table, and it always shows what is in the tables now. It stores no rows, so it
costs nothing when tables change and takes the time of its query whenever it is read. To store the result, use `CREATE TABLE ... AS`.

- Tables and views share their names. A `WITH` of the same name in a query hides the view.
- **What is stored is the text.** So `SELECT *` has the columns that the table has now, where PostgreSQL keeps those of the day the view was made.
- The query is any that is described above, also with `WITH RECURSIVE`, and may read other views. `ORDER BY` in it only matters with `LIMIT`, because
  the query around it has an order of its own.
- Names for the first columns can be given in parentheses. The others keep those of the query.
- **No statement breaks a view that works**: dropping or replacing what it needs is an error. `CASCADE` drops it, too, and the views on it.
  Programs that exchange tables in another way, such as `jssdb import`, do not look at views. Then the view is an error until the table fits again.
- A view can only be read: `INSERT`, `UPDATE`, `DELETE` and `COPY` need the table.
- A filter on a view reaches its tables, as far as it does for a subquery in `FROM`.
- Not possible: `MATERIALIZED`, `TEMPORARY`, `WITH CHECK OPTION`, parameters, and `ALTER VIEW`.

A database with views, defaults or constraints has [format version 3](storage-design.md#views-constraints-and-format-version-3), which programs up to 0.2 refuse.

## COPY

```
COPY table FROM 'file' [[WITH] (option, ...)]
CREATE [OR REPLACE] TABLE [IF NOT EXISTS] table AS FROM 'file' [[WITH] (option, ...)]

option: FORMAT CSV | FORMAT PARQUET | HEADER [TRUE | FALSE] | DELIMITER 'character'
```

`COPY` adds the rows of a CSV or Parquet file to a table, all or none. `CREATE TABLE ... AS FROM` makes a table with the columns
of the file. `jssdb sql "COPY ..." --data DIR` reads any file that its user can read, a server only those in a
[directory for them](server.md#loading-files).

- Without `FORMAT`, a file is Parquet if its name ends in `.parquet` or its content begins like that, and CSV otherwise.
- **The first line of a CSV file names the columns**, unless there is `HEADER FALSE`. In PostgreSQL it is the other way round.
- `COPY` finds columns by name, in any order. Those that the file lacks get their [default](#defaults-and-constraints), or NULL, and a name that the table does not have is an error.
  Without a header, the file must have all columns of the table in their order.
- **Types come from the table**, so a CSV header needs only names. If it has [types](storage-design.md#loading-csv) as in `id:i64`, or the file is
  Parquet, they must be those of the table. Nothing is converted.
- For a new table, the header of a CSV file must have types. They are not guessed.
- An empty CSV field is NULL, and `""` is empty text. Numbers have a decimal point, dates look like `2027-01-31`.
  Text is UTF-8, with or without a byte order mark.
- Not possible: `COPY ... TO`, a list of columns, and leaving out or converting Parquet columns, which
  [`jssdb import`](storage-design.md#loading-parquet) can.

Programs call `compile_statement`, read the file with `jssdb_server::read_file`, and ask `Load::place` what to do with the rows.

## Rules

**Names** match exactly, including case, quoted or not. DuckDB and PostgreSQL ignore or
fold case. Keywords ignore case, and the reserved ones need double quotes to be used as
names. An output without an alias is named after its column or, for an expression, its
source text. A repeated name `x` becomes `x_1`, `x_2` and so on, as in DuckDB.

**Numbers.** A literal with a point or an exponent is f64, unless it meets a decimal; DuckDB makes `0.1` a decimal.
One with more digits than an f64 keeps, or an integer outside the i64 range, is a [decimal with up to 38 digits](#rules). Where i64 meets f64, in arithmetic,
a comparison, `BETWEEN`, `IN` or a join key, the i64 side is converted with `to-f64`,
which rounds beyond 2^53. Literals are converted at compile time. `IN` converts for each
list element separately. No other types mix.

**Decimals** are i64 columns too, with a note in the schema that says how many decimal places the last digits of the
integer are, from 0 to 18. `DECIMAL(15,2)` and `DECIMAL(9,2)` are the same type: the digits before the
point are limited only by the i64 range. `+`, `-` and comparisons use the larger number of places, a product has
the places of both operands together. What leaves the i64 range is an
integer overflow, in a sum too; DuckDB has 38 digits. A quotient and `AVG` are f64. An i64 that meets a
decimal becomes one. An f64 turns the decimal into an f64, except for constants: `0.05`, and also
`0.06 - 0.01`, are taken as exactly the decimal that is written there.

**Decimals with more than 18 digits.** `DECIMAL(19, x)` to `DECIMAL(38, x)` are one type for each number of places, which shows as `decimal(38,x)`. It holds 38 digits, 0 to 38 of them behind the point.
They are exact as well, but kept as [texts](storage-design.md#decimals-with-more-than-18-digits) and therefore slower to compute with, so they are for the few columns that need them.

- A smaller decimal, an i64 or a constant that meets one becomes one. An f64 makes both an f64. A product with more than 18 places is one, too, and one with more than 38 an error.
- So `SUM(CAST(amount AS DECIMAL(38, 2)))` gives a sum that leaves the i64 range. More than 38 digits are an overflow.
- **They are slower**: on 4 cores in the cloud the sum of a column of 3M rows takes 16 ms, that of `2 * x` 51 ms, and as a window function 0.7 s, see [results](performance-results.md#sums-of-long-decimals). Take them only where 18 digits are not enough.
- A quotient, `AVG` and `MEDIAN` are f64, and `ROUND` of a quotient rounds that f64.
- `SUM` and `AVG` with `DISTINCT` are refused. Use `SELECT DISTINCT` in a subquery.
- A database with such a column has [format version 3](storage-design.md#views-constraints-and-format-version-3).

**Dates and timestamps** are i64 columns with a note in the table's schema saying what the numbers stand
for: days, or microseconds, since 1970-01-01, without a time zone. Only this frontend and whatever reads or shows
values knows the note; in a plan they are integers, so every backend, zone maps included, handles them
at full speed. They do not mix with integers in a comparison. A text literal that meets one is converted when the
query is compiled, and a date that meets a timestamp becomes its midnight. Forms other than `YYYY-MM-DD` and
`YYYY-MM-DD HH:MM[:SS[.ffffff]]` are errors. Adding months to a day that the new month
lacks gives its last day. A date plus an interval stays a date, where DuckDB makes it a timestamp. Sums that leave the i64 range
are integer overflows.

**Points in time.** A `TIMESTAMP` is what a clock showed, and nothing says where. A `TIMESTAMPTZ`, also written `TIMESTAMP WITH TIME ZONE`, is a point in time, kept as microseconds in UTC. Its text
can end with what the clocks there were ahead: `'2027-07-01 12:00+02'`, also `+02:00`, `+0200` and `Z`. It is always shown in UTC, as `2027-07-01 10:00:00+00`.

- `x AT TIME ZONE 'Europe/Berlin'` tells what clocks showed there at a `TIMESTAMPTZ`, which gives a `TIMESTAMP`. Of a `TIMESTAMP` it tells when clocks there showed it, which gives a `TIMESTAMPTZ`.
  A time that they skipped counts as if they had not been changed, and of one that they showed twice the second is meant, as in PostgreSQL.
- **Everything else is in UTC**: `CAST` to `DATE` or `TIMESTAMP`, `EXTRACT`, `DATE_TRUNC`, a text without `+02`, and a comparison with a `DATE` or `TIMESTAMP`. So for the day in Berlin write
  `CAST(x AT TIME ZONE 'Europe/Berlin' AS DATE)`. There is no time zone of the session, hence the same query gives the same result for everybody.
- Names are those of the IANA database, which comes with the program. Abbreviations such as `CEST` and offsets such as `+02` are no names.
- A database with such a column has [format version 3](storage-design.md#views-constraints-and-format-version-3).

**Division.** `/` on two integers truncates, and dividing by zero is an error, as in
PostgreSQL. In DuckDB `7 / 2` is 3.5 and `1 / 0` is infinity. Write
`CAST(a AS DOUBLE) / b` for a query that means the same in both.

**CASE** evaluates only the result it chooses, so `CASE WHEN b <> 0 THEN a / b END` is safe. The
conditions are evaluated in order until one is true. The results get one type, i64 next to f64 being converted.

**LIKE** is case-sensitive, `_` stands for one character, not one byte, and there is no `ESCAPE`.
**ILIKE** ignores case: it compares `LOWER` of both sides.

**Zeros as text**: equal values give equal texts, so -0.0 becomes `0.0`, where DuckDB writes `-0.0`. A query that joins texts
to more than 256 MiB in one batch of rows fails.

**LOWER** and **UPPER** change one character at a time. A character whose other case is several characters stays as it
is, so `UPPER('Straße')` is `STRAßE`.

**REGEXP_REPLACE** replaces the first match, as in DuckDB and PostgreSQL. `\1` to `\9` are groups, `\0` is the
whole match and `\\` a backslash. The syntax is that of the Rust crate `regex`, which is close to DuckDB's RE2, but
`\d`, `\w` and `\s` also match characters beyond ASCII. Options such as `'g'` are unsupported. Matching takes
time linear in the text, so no pattern can hang a query.

**NULL** literals take the type of the other operand. Where there is none, as in
`SELECT NULL`, use `CAST(NULL AS BIGINT)` or similar.

**WHERE and errors.** The parts of a top-level `AND` in `WHERE` and `HAVING` apply from
left to right, and a part sees only rows that passed all earlier ones. So
`WHERE b <> 0 AND a / b > 2` is safe and the reverse order is not. Everywhere else, `AND`
and `OR` evaluate both sides and do not guard. An error in a selected expression counts
for every row that passes the filters, even if `LIMIT` then drops it.

**Joins.** An equality between a table and those joined before it becomes a join key, whether it stands in
`ON` or in `WHERE`, as does one between columns that every branch of an `OR` contains. Its sides may be
expressions, which are evaluated for every row of their side. An equality in `WHERE` that could fail, such as `z.id = t.id + 1`, therefore
only becomes a key if there is no other between these tables and each earlier part concerns one of the two sides alone,
with all tables that the earlier parts need joined before. Those parts are
applied before, so the order above holds. Only an error can come up although the other side has no rows. Tables are joined in the order written, except that one without a key waits for
the others. If none is ever found, every row meets every other. All other conditions apply after the
joins, those of `ON` first; the optimizer moves them down if they cannot fail.

The condition of a `LEFT JOIN` decides only what matches. Its parts do not guard each other: apart from the
keys, all are evaluated for every pair of rows with equal keys. The same holds for `RIGHT` and `FULL JOIN`.

A `RIGHT JOIN` is a `LEFT JOIN` with its sides exchanged. A `FULL JOIN` is a `LEFT JOIN` followed by the rows of
the right side without a match, so both of its sides are evaluated twice. The tables before either one are joined
first, by their own `ON` alone. An equality in `WHERE` is therefore no key for them: write
`a JOIN b ON a.x = b.x RIGHT JOIN c ...`. Behind a comma (`a, b RIGHT JOIN c`) they are refused.

**`JOIN ... USING (id)`** is short for `ON` with `a.id = b.id`. The name `id` alone then means the one column of both, and `SELECT *` shows it once. After a `RIGHT JOIN` it is that of
the right side, after a `FULL JOIN` the one that is there. `a.id` and `b.id` are still the single columns.

**`DISTINCT ON (customer)`** keeps one row for each customer: the first in the order of `ORDER BY`, so `SELECT DISTINCT ON (customer) customer, day, amount FROM sales ORDER BY day DESC` gives
the newest sale of each. Unlike in PostgreSQL, `ORDER BY` need not begin with the same keys. Of rows that the order leaves equal it takes the smallest.

**Subtotals.** `GROUP BY ROLLUP (year, month)` gives the groups by year and month, those by year, and the total, all in one result. `CUBE (a, b)` groups by every choice of its keys, and
`GROUPING SETS ((a, b), (a), ())` by those that are written there; `()` stands for all rows together. Several of them, or keys beside them, are combined: `a, ROLLUP (b)` is `(a, b)` and `(a)`.
`GROUP BY a, b WITH ROLLUP` means the same as `ROLLUP (a, b)`.

- A key that a row is not grouped by is NULL there. `GROUPING(a)` is 1 for it and 0 otherwise, so a NULL of the data can be told from a subtotal:
  `CASE WHEN GROUPING(region) = 1 THEN 'Total' ELSE region END`. `GROUPING(a, b)` has a bit for each, 2 and 1.
- A set that occurs twice gives its rows twice, as in PostgreSQL. There can be 256 sets at most.
- `ROLLUP` with three keys over 4M rows took 0.09 s in the cloud, where the plain `GROUP BY` takes 0.07, and `CUBE` with its eight groupings and an average 0.27.

**`PIVOT`** makes columns of values: `SELECT * FROM sales PIVOT (SUM(amount) FOR year IN (2026, 2027) GROUP BY region)` has the columns `region`, `2026` and `2027`.

- Without `GROUP BY` the rows are grouped by **all** columns that are not named in `PIVOT`. So either write it or take a subquery with only the columns that matter.
- The values must be written there, because the columns of a result are settled before any data is read. `2026 AS last_year` gives a column another name.
- With several aggregates, `SUM(amount) AS s, COUNT(*) AS c`, the columns are `2026_s`, `2026_c` and so on, with several lists, `FOR year IN (2026, 2027) region IN ('North', 'South')`, `2026_North`.
  They need double quotes in `SELECT`, as all names that begin with a digit.
- Without a row for a value, `COUNT` is 0 and everything else NULL.

**`UNPIVOT`** is the way back: `FROM plan UNPIVOT (amount FOR month IN (jan, feb AS 'February'))` makes of every row one for each of the columns, with its name in `month` and its value in
`amount`. Values that are NULL are left out, unless it says `UNPIVOT INCLUDE NULLS (...)`. The columns must have types that fit together.

**The current time** is the same everywhere in a statement, also in its views. `CURRENT_DATE` is the day in UTC, because the database knows no time zone of its own. In the first hours of a day in
Germany that is still yesterday; `CAST(NOW() AT TIME ZONE 'Europe/Berlin' AS DATE)` is the day there.

**Window functions** see the rows after `WHERE`, `GROUP BY` and `HAVING`, and before `DISTINCT` and `LIMIT`. To filter by one, write
`QUALIFY`, for example `QUALIFY ROW_NUMBER() OVER (PARTITION BY customer ORDER BY day DESC) = 1` for the newest row of each customer. It can use the names that
`SELECT` gives; a column of the same name comes first. An aggregate with `ORDER BY` covers the rows up to the current one and all that are equal to it in
the order, and so do `FIRST_VALUE`, `LAST_VALUE` and `NTH_VALUE`; with `ROWS UNBOUNDED PRECEDING` it ends at the current row. For the last value of
all write `LAST_VALUE(x) OVER (... ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)`. Rows that the order leaves equal are ordered by the
other columns the query reads, so that results do not change from run to run, but better name a column that settles it.

`ROWS` counts rows, `GROUPS` counts groups of equal rows, and `RANGE` compares values: `RANGE INTERVAL '6' DAY PRECEDING` covers seven days, however many rows
they have. `RANGE` with a distance needs exactly one integer, decimal, date or timestamp in `ORDER BY`; rows where that is NULL only see each other. Over an empty frame
`COUNT` is 0 and everything else NULL. The ranking functions, `LAG` and `LEAD` pay no attention to a frame.

**Subqueries** become joins, so none runs once per row.

- `EXISTS` and `IN (SELECT ...)`, also with `NOT`, must be a whole part of `WHERE`, joined to the others by `AND`.
- A subquery used as a value can stand anywhere in `SELECT`, `WHERE`, `HAVING` and `ORDER BY`. It must be known to have at most one row: it
  aggregates without `GROUP BY`, or has `LIMIT 1`. Without a row the value is NULL.
- The `WHERE` of a subquery may refer to the query around it, one level up. Then it can have no `GROUP BY`,
  `HAVING`, `ORDER BY` or `LIMIT`. Used as a value, it must aggregate, and only equalities may refer outwards. The parts
  that do are checked after the others. In a query with groups, only those in `WHERE` can refer outwards.
- A name in a subquery means its own column if it has one of that name.
- `x NOT IN (SELECT ...)` is never true if x or a selected value is NULL, unless nothing is selected. If a column can be
  NULL and the subquery refers outwards, all rows that agree in the other keys are compared one by one.
- An error in a subquery is reported even if no row needs its result.

**WITH** gives a subquery a name. It is compiled anew wherever it is used, but the same work is [done once](optimizer-design.md#rewrites) if that pays. A
definition may use those before it, and hides a table of the same name. One that is never used is not checked.

**Aggregates.** `AVG(x)` is the exact sum of x converted to f64, rounded once, divided by
the count as f64. It is NULL without input and cannot overflow. `SUM` of i64 fails if the
total overflows, where DuckDB widens to 128 bits.

**COUNT(DISTINCT x)** becomes two groupings, first by the keys and x, then by the keys. If there are other
aggregates or a second such count, each gets a grouping of its own and joins put them together, so the
input is read once for each.

**MODE, ARG_MAX and ARG_MIN** pass over rows in which one of their arguments is NULL. If several values fit, they give the smallest of them, so that
results do not change from run to run; DuckDB gives the one it finds first. `ANY_VALUE` is always the smallest.

**MEDIAN and QUANTILE_CONT** take numbers, interpolate between the two nearest values and give an f64, for decimals too. `QUANTILE_DISC` takes one
of the values, of any type: the first one up to which the given share of all lies. The share is a literal from 0 to 1 with at most 6 decimal
places. These keep all values of each group, up to 20 bytes each while they work, and such a grouping counts against the [memory limit](execution-engine.md#memory-limit).

**STDDEV and VARIANCE** are those of a sample, divided by one less than the number of values, and NULL for a single one; those with `_POP` divide by the
number. They give an f64. The sum of the squared distances from the mean is computed exactly and rounded once, so large numbers close to each other lose nothing and results do not depend on the order of the rows
or the number of threads. Decimals with more than 18 digits become f64 before.

**STRING_AGG** passes over NULL and converts values as `CAST(x AS VARCHAR)` does. The separator is a constant text, a comma if it is missing. Without `ORDER BY`, and
where that leaves a choice, the values are sorted as texts, so that results do not change from run to run; DuckDB takes them as they come. With `DISTINCT` they can only be
sorted by themselves.

**FILTER** computes nothing for the rows that it leaves out, so `SUM(a / b) FILTER (WHERE b <> 0)` is safe. `COUNT_IF` is 0 without rows, in DuckDB it is NULL.
Each `DISTINCT`, mode, `QUANTILE_DISC` of a text, a bool or a decimal with more than 18 digits, or `STRING_AGG` is a grouping of its own, as for `COUNT(DISTINCT x)`. None of them can be a window function, nor can `ARG_MAX`, `ARG_MIN`, quantiles and deviations.

**SELECT DISTINCT** groups by all output columns, so NULLs count as equal. It applies after `GROUP BY` and `HAVING` and before
`LIMIT`. `ORDER BY` can then use only what is selected.

**UNION** takes the columns by position and their names from the first part. A column gets one type for all parts, as
the results of a `CASE` do; a plain `NULL` adopts that of the others. Parts are joined from left to right, so `UNION`
drops repeated rows of everything before it, and a later `UNION ALL` adds its rows whatever they are. `ORDER BY` and `LIMIT` at the end
apply to the whole and know only its output columns. A part in parentheses can have its own.

**INTERSECT** keeps the rows that are in every part, **EXCEPT** those of the first part that are in no other one. NULLs count
as equal, so this is also the short way to compare two tables. Each row comes once. With `ALL`, a row that is a times on the left and b times
on the right comes min(a, b) times from `INTERSECT ALL` and a - b times from `EXCEPT ALL`. Types and names are found as for
`UNION`. `INTERSECT` binds tighter than the other two, which go from left to right. All parts are grouped
together, and `ALL` sorts each one before, which took four times as long with 3M rows in each of two parts.

**GROUP BY** takes an expression, a position, or an output alias. A bare name that is both
a column and the alias of a different expression is rejected as ambiguous.

**ORDER BY** takes a position, an output name, or an expression. A bare name prefers the
output; inside an expression, names are always input columns. NULLs come last by default
for `ASC` and `DESC`, as in DuckDB; PostgreSQL puts them first for `DESC`. Ties are broken by
all output columns, then by hidden ones.

**LIMIT or OFFSET without ORDER BY** sorts by all output columns, so the answer does not depend on the
physical row order. That costs a top-N pass over the input.

## Limits

64 regular expressions per query, 1 MiB of text, 64 levels of nesting, and a fixed amount of compilation work. The JQIR
limits of 64 levels and 10,000 nodes apply to the plan. Long `AND`, `OR` and `IN` chains
become balanced trees, so they are bounded by node count: an `IN` list on a column holds
about 2,500 values. A chain of `+` or `*` is limited to 64 levels.

## Tests

Hand-computed results run on the reference and the vectorized backend. The parser is
fuzzed by mutation, and every accepted query must validate, apart from size limits.
Random and fixed queries are compared with DuckDB, where the semantics match, if
`JSSDB_DUCKDB` names its command line program; otherwise those tests print that they were
skipped (visible with `--nocapture`). `JSSDB_CLICKBENCH` adds the 43 queries of ClickBench on made-up rows. It names
a directory with `create.sql` and `queries.sql` from the `duckdb` directory of its repository. They are not included
here, because their license excludes commercial use. `JSSDB_SEED` and `JSSDB_CASES` steer them. DuckDB
2.0.1 was used.

The queries of TPC-H are tested in `crates/jssdb-engine/tests/tpch.rs` on data that DuckDB's extension `tpch`
generates, with every backend. `JSSDB_TPCH` names the extension.
