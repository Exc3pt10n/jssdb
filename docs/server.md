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
| `request` | Bad header, or text that is not UTF-8 | closed after a bad header |
| `too-large` | Announced size above the limit | closed |
| `busy` | Too many connections | closed |

After `busy` the server closes at once, so a client that has already sent data may see a
reset instead of the message.

## Limits

| `Options` field | Default | |
|---|---|---|
| `max_request_bytes` | 1 MiB | |
| `max_connections` | 32 | one thread each |
| `read_timeout` | 30 s | for a whole request, counted from the last response, so also for idling |
| `write_timeout` | 30 s | for each write, not for the whole response |
| `max_result_rows` | 1,000,000 | more is an error, never a cut-off result |
| `limits`, `backend` | engine defaults | |

An announced size never causes an allocation by itself.

## Shutdown

`shutdown` stops accepting, closes connections that are waiting for a request, lets
running queries finish and answer, and returns when all are closed.

## Known limits

- A running query cannot be cancelled, not even by its client disconnecting, and shutdown
  waits for it.
- The row limit is checked after execution, and there is no byte limit. Running out
  of memory ends the process for everyone.
- Every query uses the engine's own worker threads. There is no scheduling between them.
- A client that reads slowly but steadily can hold its connection indefinitely.
- Waiting connections check for a shutdown every 50 ms.
