# REST services as sources

`Rohdaten` of the [platform](platform.md) can come from a service that answers in JSON over HTTP, as shops, customer relations, ticket systems and most programs in the cloud have one. Each has its own way to give out long lists and what is new, so the model says how.

```
jssdb app quelle    verkauf shop rest:https://shop.firma.de/api/v1                      set up, asks for the secret
jssdb app vorschlag verkauf "orders?limit=100" --quelle shop --name bestellung          propose a model from the first page
```

As with [databases](platform.md#databases-as-sources), the model only names the source. Address and secret are in `zugang/quellen.yaml` on each computer. Nobody who changes a model can have the secret sent elsewhere: `abruf` is only a path below that address, links in answers are followed on that server only, and redirects are not followed at all.

A model can only read. Parameters and headers such as `_method` and `X-HTTP-Method-Override`, with which many services take a question for a change or a deletion, are refused.

A service does not say what it has, so look up the path in its description.

## A table

```yaml
tabelle: bestellung_roh
art: rohdaten
quelle: shop
abruf: orders?status=any&limit=100    # the path behind the address of the source
eintraege: orders                     # where the list is in the answer; without it the answer is the list
seiten: {verweis: kopfzeile}          # how to get the next page
neu_ab: {feld: geaendert, parameter: updated_since}   # optional: later runs ask only for what is new
ueberlappung: 10                      # optional, with neu_ab
felder:
  id: ganzzahl
  kunde: {typ: text, spalte: customer.name}           # the path of a value, as with streams
  betrag: {typ: "dezimal(12,2)", spalte: total}
  geaendert: {typ: zeitpunkt, spalte: updated_at}
  nummer: {typ: ganzzahl, aus_nachricht: nummer}
```

Paths to values, `zeilen_aus` for a list in each entry (such as the lines of an order), `aus_nachricht: nummer` and what happens to wrong entries are the same as with [messages](streams.md#a-table-of-messages). `aus_nachricht: zeit` is the time at which the run began to ask.

If the entries have names instead of places, as in `{"rates": {"2026-12-01": {"USD": 1.1}}}`, name that object in `eintraege` and take the name into a field with `aus_nachricht: schluessel`. An answer that is one object and has no `eintraege` is one entry.

## Pages

| `seiten` | For services that |
|---|---|
| `{verweis: kopfzeile}` | name the next page in the header `Link` with `rel="next"` |
| `{verweis: links.next}` | have its address in the answer, here under `links.next` |
| `{merker: paging.next.after, parameter: after}` | have a mark in the answer that goes into a parameter |
| `{letzte: id, parameter: starting_after, solange: has_more}` | want a value of the last entry |
| `{nummer: page, ab: 1}` | count pages; ends with the first empty one |
| `{versatz: offset}` | want the number of entries to leave out |

`solange` is a path to `true` or `false` in the answer; at `false` there are no more pages. It goes with `merker` and `letzte`.

If the answer shows that there are more pages than `seiten` found, for example because of a wrong path, the run warns, and with `neu_ab` the next one asks from the same time on again. Some services always give the number of all entries, even if asked only for the new ones. Then each later run warns and asks for more than it has to, but loses nothing. `solange` prevents that if the answer has such a value.

- **Pages that look the same** are all read, for example measurements that stay 0 for hours. If entries have no `id`, JSSDB then asks for a page far behind the end, because some services answer with their last page again and again. Only if the same comes there too, and on pages between, the reading is over. If that last page is a full one, the run warns, because entries between those pages could still be overlooked.
- **If entries are deleted while pages are read,** those behind them move up, and with `versatz` or `nummer` one can stay out between two pages. With `neu_ab` later runs may not ask for it again. `verweis`, `merker` and `letzte` do not have this problem. Where a service only counts, choose large pages, and read the table anew now and then with `ausfuehren --tabelle NAME`.
- **Without `seiten` only the first page is read.** A run warns if the answer shows that there are more. Not every service shows it, so compare the number of rows once.
- **Ask for a fixed order in `abruf`,** best ascending by number, such as `orderby=id&order=asc`. While pages are read, entries can move from one to the next, and some services order entries with the same time differently each time. Then some come twice and others not at all. WordPress did that in the trial below. If an entry with the same `id` comes on two pages, the run warns, and with `neu_ab` the next one asks from the same time on again.
- Take large pages. Many services allow only so many questions in a minute.

## Only what is new

**Without `neu_ab` the table is a copy.** Each run reads everything and replaces the table if something differs in its fields. So deletions are right here too.

**With `neu_ab`** the first run reads everything, and each further one asks from the latest value of `feld` on. What it gets again is not added twice. A changed entry comes as a new row, so build a `bestand` with `reihenfolge: nummer` from it, as `vorschlag` does. Deleted entries are not noticed; `ausfuehren --neu` reads everything anew, and so does a change of the request or the fields.

| In `neu_ab` | |
|---|---|
| `feld` | one of the `felder`: a `zeitpunkt`, a `datum` or a `ganzzahl` that only grows |
| `parameter` | the parameter that gets the value |
| `form` | `datum`, `zeitpunkt` (in UTC, with `Z`), `ortszeit` (without a zone), `sekunden` or `millisekunden` since 1970. Without it, as the service writes it itself |
| `wert` | if there is more in the parameter than the value: `"modified gt {wert}"` |
| `beginn` | from when on the first run asks, such as `2024-01-01`. Older entries never come |

`ueberlappung` goes back further in each run, in minutes, days or numbers, for services that show some changes late. A run always asks from one second (or day) before the latest value, because some services give out only what came after the time they are asked for. It also goes back by as long as the run before took, because an entry can change after its page was read.

An entry is known again by its `id`, `uuid` or `guid`. Entries without one are told apart by all of their content. If several entries share an `id`, as the lines of an order may, and pages shift, one of them can come twice. So build sums on the `bestand`, not on the `rohdaten`.

A number in `feld` must be one that only new entries have, such as `id`. If the service counts changes, a low count can become visible after a higher one, so set `ueberlappung`. If a service ignores the parameter, nothing is lost or doubled, but the run warns.

## Signing in

| Set up with | The service gets |
|---|---|
| `rest:https://NUTZER@SERVER/...` | user and password (Basic) |
| no user | the secret as `Authorization: Bearer ...` |
| `--anmeldung "kopfzeile X-Api-Key"` | the secret in this header. If something has to stand before it, it belongs to the secret: `Token abc` |
| `--anmeldung "parameter api_key"` | the secret as a parameter of the address. Servers often write those into their logs, so take another way if there is one |
| `rest:https://ID@SERVER/... --anmeldung "oauth https://SERVER/token BEREICH"` | a token that the program fetches with its ID and secret (OAuth 2, client credentials). The scope is optional |

An empty password means none. Parameters that go with every question, such as a version, can stand in the address: `rest:https://SERVER/api?api-version=7`. Headers that are no secret belong to the model: `kopfzeilen: {Accept-Language: de}`.

Not possible: OAuth where a person agrees in the browser (authorization code, refresh tokens), signed requests, certificates of clients, a second secret.

**Give the program an access that may only read.**

## Questions that are sent (POST, GraphQL)

Some services want the question in the body. Because a service might change something then, the source must allow it with `--darf-senden`.

```yaml
tabelle: auftrag_roh
art: rohdaten
quelle: shop
abruf: graphql.json
graphql: |
  query ($after: String) {
    orders(first: 100, after: $after) { nodes { id updatedAt } pageInfo { hasNextPage endCursor } }
  }
eintraege: data.orders.nodes
seiten: {merker: data.orders.pageInfo.endCursor, parameter: variables.after, solange: data.orders.pageInfo.hasNextPage}
felder:
  id: text
  geaendert: {typ: zeitpunkt, spalte: updatedAt}
  nummer: {typ: ganzzahl, aus_nachricht: nummer}
```

`sende: '{"limit": 100}'` sends any other JSON. Parameters of `seiten` and `neu_ab` are then paths into what is sent, unless the address in `abruf` has a parameter of that name.

## When something goes wrong

- **A run stores all pages or none.** After a failure the next run asks for the same again.
- **Too many questions:** if the service answers 429, 502, 503 or 504, the run waits as long as it asks for (`Retry-After`), at most 5 minutes for one page, and tries again.
- **Limits:** 5 minutes and 256 MB for one page.
- **`alle_sekunden` leaves these tables out,** because most services count questions. Use `alle_minuten` or `taeglich`.
- **Encryption:** `https`, with a certificate that this computer trusts or `--ca DATEI`. Unencrypted `http` to another computer needs `--unverschluesselt`.
- **Proxy:** taken from `HTTPS_PROXY` and `NO_PROXY`.

Also not possible: XML and CSV as answers, and one question for each row of another table, such as the lines of each order under an address of their own.

## What was tried

In the cloud, on 2 January 2027, by hand, besides the automatic tests against a stand-in:

- **Gitea 1.24:** issues with the header `Link`, a token in a header, `since`, changed and new ones.
- **WordPress 7.2:** posts with user and password, `modified_after` in local time.
- **Speed:** 300,000 entries in pages of 1,000 from the same 4-core machine were stored after 4.1 seconds, with 170 MB of memory (one run). Real services are much slower, so their answers decide.
- **Not tried:** any commercial service, such as Shopify, Shopware, HubSpot, Salesforce or Microsoft 365, and GraphQL and OAuth only against the stand-in.
