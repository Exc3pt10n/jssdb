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
and read all tables. The data is read-only.

## Protocol

A connection carries any number of requests, one after the other.

```
request   SQL <bytes>\n   or   JQIR <bytes>\n   then exactly that many bytes of UTF-8
success   COLUMNS name:type\tname:type\n     a nullable type ends in '?'
          ROW value\tvalue\n                 once per row
          END <rows> ordered|unordered\n
failure   ERROR <code> <message>\n
```

In names, text values and messages, backslash, tab, line feed and carriage return are written
`\\`, `\t`, `\n` and `\r`, so data cannot contain a raw separator. NULL is `\N`; the
text `\N` is `\\N`. A column name may contain `:`, so split at the last one. Floats are
written so that they parse back to the same value, including `NaN`, `inf` and `-0.0`.

A response is either complete or an error: the result is computed before the first
byte is sent. A response without `END` or `ERROR` was cut off.

| Code | Meaning | Connection |
|---|---|---|
| `sql`, `plan` | The query is invalid | stays open |
| `execution` | Overflow, division by zero or an engine limit | stays open |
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
| `limits`, `backend` | engine defaults | 2 GiB of memory per query, `jssdb serve --memory MIB` |

An announced size never causes an allocation by itself.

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

`shutdown` stops accepting, closes connections that are waiting for a request, stops running
queries, whose clients get `ERROR shutdown`, and returns when all are closed. Answers that are
already being sent are completed.

## Known limits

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
