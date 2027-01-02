# JQIR specification, version 1

A plan is a list of table dependencies (name and schema fingerprint) plus one tree of
nodes. Any other version number is rejected.

## Relations

A relation is an unordered bag of rows with uniquely named, typed columns. Only
`sort`, optionally under `limit`, yields an ordered result.

A plan can also compute tables by itself: `(recursive "r" distinct FIRST STEP)`, or `all` in place of `distinct`, stands between
the tables and the plan, any number of times. FIRST runs once. STEP runs until it yields nothing, and a scan of `"r"` in it has
the rows that the round before added. Later parts of the plan scan `"r"` like any table and find the rows of all rounds.
`distinct` drops rows that are there already. Both parts have the same column types, and every column can be NULL.

| Node | Text form |
|---|---|
| Scan | `(scan "t" 0 2)` |
| Filter | `(filter EXPR NODE)` keeps rows where EXPR is true, not NULL |
| Project | `(project (("name" EXPR) ...) NODE)` |
| Aggregate | `(aggregate (keys ("k" EXPR) ...) (aggs ("s" sum EXPR) ("n" count)) NODE)` |
| Join | `(join ((LEFT RIGHT) ...) NODE NODE)`: inner equi-join, left columns first |
| Other joins | `(left-join ((LEFT RIGHT) ...) CONDITION NODE NODE)`, and the same with `semi-join` and `anti-join` |
| Union | `(union NODE NODE ...)`: all rows of two or more inputs with equal column types; names come from the first |
| Window | `(window (PARTITION ...) ((0 desc nulls-last) ...) (("n" row-number) ("s" sum 2) ("l" lag 2 1)) NODE)`: the input columns, then one per function |
| Sort | `(sort ((0 desc nulls-last) ...) NODE)` |
| Limit | `(limit 10 (sort ...))`, or `(limit 10 5 (sort ...))` to skip 5 rows first: only directly above a sort |

A left join adds the left rows without a match, with NULL in the right columns. A semi join yields the
left rows with a match, once each, and an anti join those without; both have only the left columns. The
condition may be left out. It refers to the left and then the right columns and is evaluated for all pairs
with equal keys, so an error in it counts even if another pair matches.

The aggregates are `count`, `sum`, `min`, `max`, `squares`, quantiles, `arg-min`, `arg-max` and `long-sum`. All pass over NULL, and all but `count` are NULL if nothing is left. `("q" squares EXPR)` of an i64 or f64 adds up
the squared distances of the values from their mean and gives an f64: the exact result, rounded once, and NaN if a value is NaN or infinite. `("m" quantile EXPR PART WHOLE)` gives the first of the
sorted values up to which at least the share `PART / WHOLE` of them lies, and `quantile-between`, only for an f64, goes that part of the way from the first to the last value and interpolates between
the two values there. NaN is the largest value. `("x" arg-max EXPR BY)` gives the first value of a row with the greatest
second one, `arg-min` that with the least; of several such rows the least value counts, and rows with a NULL in either do not. `long-sum` adds up [decimals with more than 18 digits](#expressions), and only the whole sum
can overflow. Window functions are only the first four.

A window splits its input into partitions of rows that agree in the given columns, NULLs being equal, and sorts each by
the keys, with ties broken as below. Rows with equal keys are peers. The functions are `row-number`, `rank`,
`dense-rank`, `(lag COLUMN ROWS)`, `(lead COLUMN ROWS)`, and the aggregates over a column or, for `count`, over nothing.
`("c" collect 3)` gives all texts of the partition in its order as one text, without NULLs, in the first row, and NULL in the others.
An aggregate covers the partition up to the last peer of the row, or with `running-` before its name up to the row
itself. Without keys all rows of a partition are peers.

With a frame behind it, as in `("s" sum 2 (rows -2 0))`, a function covers only the rows from one edge to the other, both included. An edge is `first`, `last` or a
distance, negative before the row and positive behind it. `rows` counts rows, `groups` counts groups of peers, and `range` takes the difference in the only key, an i64, in the
direction of the order; there 0 stands for the peers of the row, and a NULL is at any distance from other NULLs and only from them. Besides the aggregates, `first`, `last`, `first-not-null`,
`last-not-null` and `(nth COLUMN N)`, counted from 1, can have a frame and must have one. Over no rows all but `count` are NULL. An i64 sum is an error if the value of any row overflows.

Sort ties are broken by all columns in ascending order, NULL last. `limit` therefore
returns the same rows whatever the physical order.

## Expressions

`$0` is a column. Literals: `(i64 5)`, `(f64 1.5)`, `(bool true)`, `(utf8 "x")`,
`(null i64)`. Operators: `add sub mul div`, `eq ne lt le gt ge`, `and or not`,
`is-null`, `to-f64`, `(concat A B)` of two texts, `(to-text EXPR)` of bool, i64 or f64, `(date-to-text EXPR)`, `(timestamp-to-text EXPR)`, `(timestamptz-to-text EXPR)` and `(decimal-to-text EXPR SCALE)` of an i64, `year month day` of an i64 that counts days since 1970-01-01, `week-start month-start quarter-start year-start`, the first day of the period that such a day is in, `(if CONDITION THEN ELSE)`. `(text-to-i64 EXPR)`, also `f64`, `bool`, `date`, `timestamp` and `timestamptz`, and `(text-to-decimal EXPR SCALE)` read a text; it is an error if that is no such value, with `try-` in front NULL. `(from-utc EXPR "Europe/Berlin")` of microseconds tells what clocks there show, and `to-utc` is the way back. `(round EXPR PLACES)` of an f64, an f64 again, `(round-to-decimal EXPR SCALE)` and `(round-to-i64 EXPR)` to an i64, an error if it does not fit. `(sqrt EXPR)` of an f64, NaN below 0. `floor`, `ceil`, `trunc`, `exp`, `ln`, `log10`, `(power A B)` and `(mod A B)` of f64. `(add-months EXPR N)` of an i64 that counts days, an error outside the years 1 to 9999. On text: `length` in characters, `(position EXPR PART)`, `(part EXPR FROM TAKE)`, `(left EXPR N)`, `right`, `(trim EXPR CHARS)`, `trim-left`, `trim-right`, `(replace EXPR PART OTHER)`, `(split EXPR SEPARATOR N)`, whose operands can all be computed, `byte-length`, `lower`, `upper`,
`(like EXPR "pattern")`, `(substring EXPR SKIP TAKE)`, `(pad-left EXPR LENGTH "fill")`, `(pad-right EXPR LENGTH "fill")` and `(regexp-replace EXPR "pattern" "replacement")`. There are no implicit conversions.

Dates, timestamps and decimals are i64 in a plan, see [SQL](sql.md#rules).

[Decimals with more than 18 digits](storage-design.md#decimals-with-more-than-18-digits) are texts, and these functions compute with them: `(long I64)`, `(long-to-i64 L)`, `(long-to-f64 L SCALE)`,
`(long-from-f64 F64 SCALE)`, `(long-up L N)` and `(long-down L N)` with `N` digits more or fewer, `(long-add L L)`, `long-sub`, `long-mul`, `(long-part L N)` with `N` from 0 to 3 and `(long-join A B C D)` for sums over windows,
`(long-to-text L SCALE)`, `(text-to-long EXPR SCALE)` and `(try-text-to-long EXPR SCALE)`. `(long-up-to-limit L N)` is for comparisons: where `long-up` would overflow, it gives a value beyond all others.
Any other overflow is an error, and so is a text that stands for no such number.

## Semantics

- **NULL**: arithmetic and comparison with NULL give NULL. `and`, `or` and `not` use
  three-valued logic. Grouping treats NULLs as equal; join keys never match on NULL.
- **i64**: overflow and division by zero are errors. Division truncates. These, an f64 rounded to an i64 that does not fit and texts that cannot be read are the only errors that depend on data.
- **Errors**: an expression's error counts if it is evaluated on a non-NULL input in a
  row that reaches its node. `and` and `or` evaluate both sides and do not guard; put
  the guard in a filter below. If several rows fail, which error is reported is
  unspecified.
- **if** gives THEN where the condition is true and ELSE where it is false or NULL. An error
  in the one not chosen does not count.
- **f64**: IEEE 754 arithmetic. For comparison, grouping and joins NaN equals NaN and is
  above every number, and -0 equals +0. Aggregates and group keys return +0 and one
  canonical NaN.
- **utf8**: compared by bytes, which is code point order. There is no collation.
- **like**: `%` matches any text, `_` any one character, everything else itself. No escape.
- **regexp-replace** replaces the first match, or nothing. In the replacement `\0` to `\9` are groups and
  `\\` is a backslash. A bad pattern is an error when the plan is read. A plan holds at most 64.
- **substring**: `(substring TEXT SKIP TAKE)` is at most TAKE characters after the first SKIP. Characters are code points.
- **to-f64**: rounds to nearest, ties to even.
- **sum**: over i64, an error only if the final total overflows. Over f64, the exact real
  sum rounded once.
- **Aggregates** skip NULL inputs. `sum`, `min` and `max` of nothing are NULL and `count`
  is 0. With no keys there is always exactly one row.

## Binary form

`JQIR`, then the version, tables and nodes in pre-order, with LEB128 integers. Overlong
integers are rejected.

Limits: 1 MiB of input, 64 levels, 10,000 nodes.
