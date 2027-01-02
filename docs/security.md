# Security of the platform

For whoever decides about using JSSDB in a company, and for testers from outside. The answers to every requirement of OWASP ASVS 5.0.0 are in [a list of their own](security-asvs.md). To report a vulnerability, see [SECURITY.md](../SECURITY.md).

**State on 2027-01-01.** Claude, which also writes JSSDB, has tested it. No severe weakness is known to be open. Nobody from outside has tested it yet, so use it in a company network or a VPN, not on the open internet.

## What there is to attack

```
browser ── HTTPS ──┐                            ┌── sources: PostgreSQL, ODBC, InfluxDB, OData, Kafka, MQTT, S3, Azure
jssdb app ─ HTTPS ─┤ one process: pages, rights,├── Active Directory (LDAPS) or provider (HTTPS)
 (hochladen,       │ model, runs, database      └── mail server, webhooks
  ausliefern)      └── project folder: model, data, zugang/
```

| Who | What they can reach | What must hold |
|---|---|---|
| Strangers in the network | The port of the page: signing in, the page without data, and `/health` with one word about the state | Get nothing, and keep nobody out |
| People who are signed in | What their roles allow | See and change nothing else, also not by addresses and numbers that the page does not show |
| A program that watches the platform | `/metrics`, with a secret of its own | See numbers and names of tables, never values or people, and nothing else |
| People who send files | The same, and the tables in `hochladen` | Write nothing but these files, and not stop the server with one |
| Whoever delivers data to a source | Texts and numbers that others see | Run nothing, neither in the browser nor in Excel nor in the database |
| Another page in the same browser | Requests in the name of the person | Change and read nothing |
| The directory or provider | Who somebody is | Trusted for that. Cannot take over a local user |
| Accounts on the server | Everything, if they can read the project folder | **Not protected.** Whoever can read the folder has the data |
| Who writes the model | SQL over all data, roles | **Trusted** like an administrator |

## Signing in

There are three ways, and no others: a local user with a password, a person from an Active Directory, and one from a provider such as Entra ID. On the command line the account on the server decides.

**Passwords** of local users need 12 characters. Any characters count, none are required, and they never end. Refused are the 5,000 most frequent ones of this length, and those with hardly more than the name of the person, `jssdb`, `jansesoft`, `passwort`, `password` or `kennwort`. Those of a directory follow its rules.

**Wrong passwords** are counted so that guessing takes very long, and nobody can keep somebody else out:

| Counted for | Free | Then |
|---|---|---|
| a name at one address | 5 | wait 1 second, doubled every time, up to a minute |
| a name from all addresses together, only the first 5 of each | 50. One comes back every 18 seconds | the same |
| a name from all addresses that have used up their 5 | 50 | the same. Holds only for these addresses |
| a person in an Active Directory, from everywhere | 5 | the same |
| an address, whatever names (strangers only) | 100 | the same, up to 4 seconds |
| a browser that knows the person | 5 | the same, for this browser only |

After 15 minutes without a wrong one all is forgotten. A browser knows who has signed in there in the last 180 days, up to five people. A cookie says so, which only this server can make (HMAC-SHA256). It replaces no password. For IPv6 an address is the network of 48 bits.

**What remains:**

- About ten addresses that never stop, or a single one that the person uses as well, can still make somebody wait in a browser that is new. A browser that knows the person gets in.
- Who mistypes five times in a new browser while others are guessing the same name waits together with them, until 15 minutes without a try have passed.
- With an Active Directory, five wrong passwords are enough for that, and a stranger can go on for as long as they like. Otherwise they could make the directory lock the account.
- Every sign-in makes a cookie with five tries of its own, and a new password does not end it. So whoever knew the old password can guess the new one a little faster. Deleting `zugang/geraete.schluessel` and starting again ends all of them.

## Sessions

- A session has 256 random bits, lives in the memory of the server and ends after 12 hours, when the person signs out or gets a new password, when they are deleted, and when the platform stops. People from a directory are checked again every 15 minutes.
- **No end after idle time,** because open pages ask for news all the time. Let computers lock their screens.
- Everybody can have any number of sessions. There is no list of them. `jssdb app nutzer PROJECT NAME --neues-passwort` ends all of a person.

**Managing users in the browser** needs the password again for each change, so a session alone is not enough. [The rules](platform.md#the-administration-in-the-browser) keep one administrator, and keep one person from becoming two where models are released. Certificates, releasers, the company sign-in and restoring stay on the command line.

**Secrets of sources and messages** can be set there and are never shown. A stored one is not sent to a new address.

**Updates from the browser** are off until root allows them. The platform has no rights for them: it can only leave an empty note, and a service of root then fetches the newest published version from a fixed address on GitHub, never an older one. What is installed cannot be chosen in the browser. Its checksum comes from the same place as the file, and **releases are not signed**, so this is as safe as the GitHub account that publishes JSSDB. Who does not want to rely on that leaves it off.

## Browsers

Needed are TLS 1.2, cookies with `SameSite` and `__Host-`, and Content Security Policy, as all current browsers have. Without TLS 1.2 or `__Host-` cookies nobody can sign in. A browser that does not know the policy shows the page all the same; then only the page itself protects against scripts in data, by never treating data as HTML.

`Strict-Transport-Security` is sent only on port 443, for one year. It holds for all ports of a name, and with another port something else may be there. **Give JSSDB a host name of its own.**

## Limits

| What | Limit |
|---|---|
| Connections | 512, of them 256 from strangers at one address. 1,024 more may wait (384 if the program may open fewer than 4,096 files), those who have sent something first. For them strangers from there have to go after a second without a whole request, or 5 with one, such as a password that is being checked. If too many wait, a silent one goes. If that goes on for 2 seconds, it is a flood until a minute has passed without it: strangers then have 0.25 seconds, and new ones from there take the places of those without a whole request. If all places are taken, the stranger who has been there longest goes after a second |
| Time to send a request, and to take the answer | 20 seconds each |
| Head of a request, and body | 16 KB, 64 KB; signed in: a model 8 MB, parts of a file 8 MB |
| Reports computed at once | one per core, the others wait |
| Memory of one query | see [limits of the engine](known-limitations.md) |
| Files that wait for an agreement | 10 per person with 2 GB, 100 in all with 8 GB |
| Sign-ins that have begun at a provider | 10,000, of them 1,000 from one address |

**Behind a proxy or a shared address** all people count as one address, since headers like `X-Forwarded-For` are not trusted. Then strangers there share the limits with everybody who has not signed in yet. Let the browsers connect directly if you can.

## Connections

With one exception JSSDB connects only to what was set up on the command line. The exception is the question to GitHub whether [a newer version](platform.md#when-a-newer-version-is-out) is published. It can be switched off, and its makers learn nothing from it:

| To | Protected by | If it does not answer |
|---|---|---|
| PostgreSQL, InfluxDB, Kafka, MQTT, OData | TLS with a checked certificate. Without it only on the same computer or with `--unverschluesselt` | The run says so, the data stay as they are |
| S3, Azure Blob Storage | TLS with a checked certificate, as for PostgreSQL. Only listing and reading. No redirects. Keys sign each request and are not sent; a SAS token and the secret of an application in Entra ID are. Names of files from there never become paths here | The same |
| ODBC | The driver and its address decide. JSSDB gives a hint if it does not ask for encryption | The same |
| Active Directory | LDAPS only | 5 seconds, then the next server. Who is signed in stays for about an hour |
| Provider (OpenID Connect) | HTTPS only, no redirects | The same |
| Mail server, webhooks | TLS | Tried again later |
| Folder for the second backup (`--zweite-sicherung`) | The system that mounts it, such as NFS or SMB. JSSDB opens no connection itself | Tried again every minute, and reported. Nothing else waits for it |
| `api.github.com`, a minute after the start and then once a day | HTTPS only with a checked certificate, also after a redirect. 20 seconds and 4 MB at most | Nothing happens, the next try is a day later |

**What GitHub learns** is the address from which the server reaches the internet and the word `jssdb`, not the version in use and nothing about the project. `--ohne-versionshinweis` switches the question off. Of the answer only the numbers of versions are used. They are read as numbers, and the link on the page is made of them and a fixed address. Nothing is downloaded or installed.

People who use the page cannot enter an address anywhere.

## Keys, passwords and algorithms

All in `zugang/` in the project folder, on Linux readable only for the user of the service.

| What | Where | How | Change it |
|---|---|---|---|
| Passwords of local users | `nutzer.yaml` | Argon2id, 19 MiB, 2 rounds | if somebody else may know it |
| Key for known browsers | `geraete.schluessel` | 256 random bits, HMAC-SHA256. Not in backups | delete it and start again: all browsers are new |
| Passwords of sources | `quellen.yaml` | **as they are** | as your rules say, and when an administrator leaves |
| Of mail server and webhooks | `nachrichten.yaml` | **as they are** | the same |
| Of the directory or provider | `anmeldung-geheimnis.yaml` | **as they are** | the same; secrets in Entra ID end by themselves |
| Secret for `/metrics` | `ueberwachung.txt` | SHA-256 of 256 random bits | `jssdb app ueberwachung PROJECT --neu` |
| Key for test data | `testdaten.schluessel` | HMAC | see [platform.md](platform.md#test-data-from-a-server) |
| Key of the certificate | where `--schluessel` says | as your authority made it | with the certificate; used without a restart |
| Sessions, tokens of a provider | memory only | random | end by themselves |

TLS 1.2 and 1.3 with AES-GCM or ChaCha20-Poly1305, always with forward secrecy, by rustls and aws-lc. The key exchange is X25519MLKEM768 where the browser can do it, which also holds against quantum computers.

**Files are not encrypted,** neither the database nor backups, nor the second backup on its way over the network unless the mounted drive does it. Encrypt the disks of the server and of the backups.

## Data

| Level | What | Protection |
|---|---|---|
| Secret | Passwords, keys, sessions | Never in a log, an address, an answer or a read access of AICA. Backups have only the hashed passwords and the key for test data |
| Confidential | All data, plans and comments | Roles decide for each report, row and figure. Encrypted on the way. In no log; messages of runs can contain single values and need the right to load |
| Internal | Names of people, the log, the model | Names beside plans and comments for who sees these, the log only for the role `alles` |
| Public | The program and the page before signing in | |

Which of your data is personal only you know. They stay until you delete them. `jssdb app person` [finds, hands out and deletes](platform.md#the-data-of-one-person) what belongs to one person, and that section says what it does not reach.

## Logs

| Log | Contains | Who can read it | Kept |
|---|---|---|---|
| `zugang/protokoll.jsonl`, one JSON object per line, time in UTC | [Who changed what](platform.md#who-changed-what) | role `alles` on the page; the user of the service | for ever |
| `zugang/zugriffe.jsonl`, the same way | Signing in and out, wrong passwords of users that exist, exports, and what was refused | the same | 365 days, or as set |
| Output of the service (journal, or a file in Windows) | Failed backups, damage, trouble with the directory, crashes | administrators of the server | as set there |

Both are sealed line by line, and JSSDB [passes them on](platform.md#who-changed-what) to another system over TLS. Without that, whoever can write to the folder can also write a new chain. An export does not happen if it cannot be written down.

**Not in any log:** who looked at which report, and what commands on the server itself only read.

## Risky parts

- **Files of others** are read by the libraries calamine (Excel), quick-xml and csv, which are written in Rust without `unsafe` code of their own for that, and measured before by `unpack.rs`. Parquet files are not accepted from the page.
- **Compiled queries** (`jssdb-jit`), SIMD and ODBC have `unsafe` code. An ODBC driver is foreign code in the same process.
- **The HTTP server** is our own (`http.rs`, `web.rs`, `visitors.rs`), small, and strict about what it accepts.
- **Roles and hidden figures** are in `access.rs`; signing in is in `users.rs`, `tries.rs`, `company.rs`, `openid.rs` and `directory.rs`.

## Known gaps

None of these lets somebody in who has no password. Ordered by weight:

1. **No second factor for local users.** Use the sign-in of your company with one, and keep only the local administrator, with a long password.
2. **The log is only safe from the administrator of the server if it is [passed on](platform.md#who-changed-what).** That is off until you set it up.
3. **Passwords of sources are readable for the user of the service.** Give JSSDB accounts that may only read what it needs.
4. Sessions do not end when idle, and nobody sees a list of their sessions.
5. A random first password is valid until the person changes it. Ask them to.
6. People who are signed in can slow others down with many expensive reports.
7. Nobody gets a message about a new password or suspicious tries.

## Testing it yourself

```
cargo build --bin jssdb
python3 crates/jssdb-platform/security/attack.py target/debug/jssdb
```

On Linux. The program starts a platform with made-up data and a certificate of its own, attacks it for half a minute and deletes it. It tries about 100 things: rights of every role, strange values in every field, forged requests, old encryption, full connections, guessing passwords. It also runs in every pull request that changes the platform.

On its first run against the state of that morning 17 checks failed: strangers could keep a name locked, and make others wait up to 19 seconds by opening connections; exported CSV files could contain formulas; frequent passwords were accepted; unclear requests were accepted that a server in front might have read in another way; headers and prefixes of cookies were missing. All are fixed. A second reader, also Claude, then found that one address could still keep somebody out of new browsers after an hour, that many sign-ins at once got past the limit of an address, and that a long upload could break while strangers took all places. These are fixed as well.

## For testers from outside

**Scope.** The platform (`jssdb app`) with pages, signing in, rights, sending files and shipping. Not in scope: accounts on the server, and the database server `jssdb server`, which listens only on 127.0.0.1 and has no users.

**An instance to test.** Everything in it is made up. It needs Rust, or the [package for Linux](running-on-a-server.md):

```
cargo build --release --bin jssdb
cp -r crates/jssdb-platform/browser/project test
jssdb app ausfuehren test
jssdb app nutzer test adam --rollen alles        # may do everything
jssdb app nutzer test anna --rollen planer       # sees and plans everything
jssdb app nutzer test ben  --rollen planer       # the same, to look for each other's drafts
jssdb app nutzer test lea  --rollen leitung      # sees everything and approves
jssdb app nutzer test nora --rollen nord         # sees only the region Nord, and not the figure marge
jssdb app nutzer test bo   --rollen bringer      # may only send files for umsatz_roh
jssdb app starten test --adresse 0.0.0.0 --port 443 --zertifikat kette.pem --schluessel schluessel.pem
```

Each `nutzer` prints a password. For the sign-in of a company connect a test directory as [platform.md](platform.md#signing-in-with-the-account-of-the-company) says; Keycloak works well.

**Worth most of the time:** rows, figures and drafts of others through any address, filter, export or function; sums that give away hidden rows; the way back from a provider; prepared workbooks; our HTTP server; keeping others out.

**All addresses** are in `web.rs` in the functions `answer` and `answer_person`, with the right that each needs. Changes need POST and the header `X-JSSDB: 1`.

**What we need from a report:** version or commit, role, steps, what somebody gains, and a proposal for how severe it is (CVSS 4.0). Send it to the address in [SECURITY.md](../SECURITY.md), not as an issue.
