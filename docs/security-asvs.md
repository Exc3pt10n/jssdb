# JSSDB against OWASP ASVS 5.0.0

All 345 requirements of the [Application Security Verification Standard 5.0.0](https://github.com/OWASP/ASVS/tree/v5.0.0/5.0/en) with an answer for the platform: the pages, signing in, rights, files, sources and the program behind them. Answered on 2027-01-01 by Claude, which also writes JSSDB, from reading the code and from [attacks on an instance of its own](security.md#testing-it-yourself). **This is no certificate and no penetration test by outsiders.** The texts of the requirements are at OWASP; here are only their numbers.

| | yes | partly | no | operator | n/a |
|---|---|---|---|---|---|
| Level 1 | 57 | 5 | 0 | 1 | 7 |
| Level 2 | 100 | 17 | 10 | 2 | 54 |
| Level 3 | 39 | 12 | 13 | 2 | 26 |
| **All 345** | 196 | 34 | 23 | 5 | 87 |

- **yes**: done. *Tested* means that [attack.py](../crates/jssdb-platform/security/attack.py) tries it, in every pull request that changes the platform. All else comes from reading the code.
- **partly**, **no**: the text says what is missing. What matters most is in [Known gaps](security.md#known-gaps).
- **operator**: up to whoever runs JSSDB.
- **n/a**: JSSDB does not have what this is about.

## 1 Encoding and Sanitization

| | Level | | |
|---|---|---|---|
| 1.1.1 | 2 | yes | An address or a form is decoded once, in `http.rs`, before anything looks at it. What is not UTF-8 is refused. |
| 1.1.2 | 2 | yes | SQL, LDAP filters, addresses, JSON, CSV and headers are each escaped where they are put together. |
| 1.2.1 | 1 | yes | Pages are built with `textContent` and attributes, never from HTML. File names in headers keep only letters, digits and `._-`. *Tested.* |
| 1.2.2 | 1 | yes | `encode` in `http.rs`, `URLSearchParams` in the page. No address in a page comes from data. The link to a newer version is a fixed address with three numbers (`newer.rs`). |
| 1.2.3 | 1 | yes | No script is built dynamically. JSON is written by `text` in `http.rs` or serde_json. |
| 1.2.4 | 1 | yes | Names have to be those of the model. Values become literals of the right type, and quotes are doubled. *Tested.* |
| 1.2.5 | 1 | yes | The only program that is started is `git`, without a shell, and only on the command line. |
| 1.2.6 | 2 | yes | Names of people are escaped with `ldap_escape`. |
| 1.2.7 | 2 | n/a | No XPath, no LaTeX. |
| 1.2.8 | 2 | n/a | No XPath, no LaTeX. |
| 1.2.9 | 2 | n/a | No regular expressions. |
| 1.2.10 | 3 | partly | CSV: a quote goes in front of texts that begin like a formula, and of none that is a plain number. *Tested.* Excel files: such texts are stored as texts, which Excel does not compute, and get no quote. |
| 1.3.1 | 1 | n/a | No HTML from people. |
| 1.3.2 | 1 | yes | No `eval`. Formulas of a model are parsed by a small language of its own (`formula.rs`). |
| 1.3.3 | 2 | yes | See 1.2.4 and 2.2.1. |
| 1.3.4 | 2 | n/a | No SVG, Markdown or style sheets from people. |
| 1.3.5 | 2 | n/a | No SVG, Markdown or style sheets from people. |
| 1.3.6 | 2 | yes | Nobody can enter an address on the page. Sources and receivers of messages are set up on the command line. |
| 1.3.7 | 2 | n/a | No templates, JNDI or memcache. |
| 1.3.8 | 2 | n/a | No templates, JNDI or memcache. |
| 1.3.9 | 2 | n/a | No templates, JNDI or memcache. |
| 1.3.10 | 2 | yes | Format strings are fixed when the program is compiled. |
| 1.3.11 | 2 | yes | The library lettre builds the mails. Receivers and sender come from the command line. |
| 1.3.12 | 3 | n/a | No regular expressions. |
| 1.4.1 | 2 | yes | The platform has no `unsafe` code. The engine has some for SIMD, buffers and compiled queries, and the crate for ODBC drivers. |
| 1.4.2 | 2 | partly | Lengths from outside are checked, and sums in queries fail instead of overflowing. The compiler's own checks are off in releases. |
| 1.4.3 | 2 | yes | Rust, see 1.4.1. |
| 1.5.1 | 1 | yes | quick-xml and calamine do not resolve external entities. |
| 1.5.2 | 2 | yes | JSON and YAML become plain values, never objects of a type that the sender chooses. |
| 1.5.3 | 3 | yes | One parser for requests. What a server in front could read differently is refused. *Tested.* |

## 2 Validation and Business Logic

| | Level | | |
|---|---|---|---|
| 2.1.1 | 1 | yes | [platform.md](platform.md): files of a model, allowed values, sending files. |
| 2.1.2 | 2 | yes | [platform.md](platform.md): rules (`pruefungen`), validity, planning. |
| 2.1.3 | 2 | yes | [Limits](security.md#limits). |
| 2.2.1 | 1 | yes | *Tested.* |
| 2.2.2 | 1 | yes | The server checks everything again. The page only helps. |
| 2.2.3 | 2 | yes | All parts of a cell must exist and fit together, see "Planning" in platform.md. |
| 2.3.1 | 1 | yes | Steps of an approval and of an upload are checked against the state on the server. |
| 2.3.2 | 2 | yes | [Limits](security.md#limits) |
| 2.3.3 | 2 | yes | An entry, a function, a run and an approval are one transaction each. |
| 2.3.4 | 2 | yes | An entry names the value that it replaces. If somebody else was faster, it is refused. |
| 2.3.5 | 3 | yes | Approval by somebody else than who submitted, if the planning says so. Shipping needs a second person if the server is [set up](platform.md#by-way-of-a-test-server) for that. Loading needs none. |
| 2.4.1 | 2 | partly | Signing in, connections and files are limited. *Tested.* People who are signed in can ask as often as they like; expensive questions wait for a free core. |
| 2.4.2 | 3 | no | Not planned: functions and saved Excel files write many values at once on purpose. |

## 3 Web Frontend Security

| | Level | | |
|---|---|---|---|
| 3.1.1 | 3 | yes | [Browsers](security.md#browsers) |
| 3.2.1 | 1 | yes | Answers say what they are, with `nosniff`, a policy that allows nothing, and as a file to save where they are one. *Tested.* |
| 3.2.2 | 1 | yes | `textContent` only. A browser test enters HTML in a comment. |
| 3.2.3 | 3 | yes | Strict scripts, no variables on `document`, elements are created and not found by names from data. |
| 3.3.1 | 1 | yes | `__Host-`, `Secure`, `HttpOnly`, `SameSite=Strict`. *Tested.* The cookie that is needed on the way to a provider is `Lax`, or it would not come back. Without TLS, which only 127.0.0.1 allows, there is neither prefix nor `Secure`. |
| 3.3.2 | 2 | yes | `__Host-`, `Secure`, `HttpOnly`, `SameSite=Strict`. *Tested.* The cookie that is needed on the way to a provider is `Lax`, or it would not come back. Without TLS, which only 127.0.0.1 allows, there is neither prefix nor `Secure`. |
| 3.3.3 | 2 | yes | `__Host-`, `Secure`, `HttpOnly`, `SameSite=Strict`. *Tested.* The cookie that is needed on the way to a provider is `Lax`, or it would not come back. Without TLS, which only 127.0.0.1 allows, there is neither prefix nor `Secure`. |
| 3.3.4 | 2 | yes | `__Host-`, `Secure`, `HttpOnly`, `SameSite=Strict`. *Tested.* The cookie that is needed on the way to a provider is `Lax`, or it would not come back. Without TLS, which only 127.0.0.1 allows, there is neither prefix nor `Secure`. |
| 3.3.5 | 3 | yes | The longest has less than 1,000 bytes, because a browser remembers at most five people. |
| 3.4.1 | 1 | partly | One year, but only on port 443, since the header holds for all ports of a name. Without subdomains, which JSSDB knows nothing about. |
| 3.4.2 | 1 | yes | The header is never sent. *Tested.* |
| 3.4.3 | 2 | partly | `default-src 'none'`, and scripts only from the server itself. *Tested.* No nonces per answer, as level 3 wants: there are no scripts in the page. |
| 3.4.4 | 2 | yes | *Tested.* |
| 3.4.5 | 2 | yes | *Tested.* |
| 3.4.6 | 2 | yes | *Tested.* |
| 3.4.7 | 3 | no | No place to report to. Small gap. |
| 3.4.8 | 3 | yes | *Tested.* |
| 3.5.1 | 1 | yes | Every change needs the header `X-JSSDB` and, if the browser sends one, the right `Origin`. *Tested.* |
| 3.5.2 | 1 | yes | Every change needs the header `X-JSSDB` and, if the browser sends one, the right `Origin`. *Tested.* |
| 3.5.3 | 1 | yes | Changes only with POST. Starting a sign-in at a provider is a GET and changes nothing else. |
| 3.5.4 | 2 | operator | Give JSSDB a host name of its own. |
| 3.5.5 | 2 | n/a | No `postMessage`. |
| 3.5.6 | 3 | yes | No JSONP. |
| 3.5.7 | 3 | yes | Scripts are the same for everybody. |
| 3.5.8 | 3 | yes | `Cross-Origin-Resource-Policy: same-origin` everywhere. *Tested.* |
| 3.6.1 | 3 | yes | Nothing is loaded from elsewhere. |
| 3.7.1 | 2 | yes | Only HTML, CSS and JavaScript. |
| 3.7.2 | 2 | yes | Only to the provider in `zugang/anmeldung.yaml`. |
| 3.7.3 | 3 | no | People click the button of their company to get there. That is announcement enough. |
| 3.7.4 | 3 | n/a | JSSDB is no site of its own on the internet. |
| 3.7.5 | 3 | yes | [Browsers](security.md#browsers) |

## 4 API and Web Service

| | Level | | |
|---|---|---|---|
| 4.1.1 | 1 | yes | *Tested.* |
| 4.1.2 | 2 | yes | No unencrypted port, so nothing to redirect. *Tested.* |
| 4.1.3 | 2 | yes | `X-Forwarded-For` and the like are ignored. Behind a proxy all people have its address, see [Limits](security.md#limits). |
| 4.1.4 | 3 | yes | GET and POST. *Tested.* |
| 4.1.5 | 3 | no | Shipping a model is protected by TLS and a code of what was previewed, not by a signature. |
| 4.2.1 | 2 | yes | HTTP/1.1 only. One answer per connection, and no `Transfer-Encoding`. *Tested.* |
| 4.2.2 | 3 | yes | The length is always that of the bytes sent. |
| 4.2.3 | 3 | n/a | No HTTP/2 or HTTP/3. |
| 4.2.4 | 3 | n/a | No HTTP/2 or HTTP/3. |
| 4.2.5 | 3 | partly | Tokens of a provider go into the body. Filters of an OData source are not checked for their length; the service then refuses them. |
| 4.3.1 | 2 | n/a | No GraphQL. |
| 4.3.2 | 2 | n/a | No GraphQL. |
| 4.4.1 | 1 | n/a | No WebSockets. |
| 4.4.2 | 2 | n/a | No WebSockets. |
| 4.4.3 | 2 | n/a | No WebSockets. |
| 4.4.4 | 2 | n/a | No WebSockets. |

## 5 File Handling

| | Level | | |
|---|---|---|---|
| 5.1.1 | 2 | yes | [Sending files to a server](platform.md#sending-files-to-a-server). There is no search for malicious content, see 5.4.3. |
| 5.2.1 | 1 | yes | 2 GB, workbooks 50 MB, and each only with the right to send files. |
| 5.2.2 | 1 | yes | The ending has to fit the table, and the whole content is read and checked before anything uses it. *Tested.* |
| 5.2.3 | 2 | yes | Workbooks are measured before they are unpacked (`unpack.rs`). |
| 5.2.4 | 3 | yes | Ten files with 2 GB per person may wait. What was agreed to stays. |
| 5.2.5 | 3 | yes | Archives are never unpacked to the disk. |
| 5.2.6 | 3 | n/a | No images. |
| 5.3.1 | 1 | yes | The server sends no file of the project, only what is compiled into it. |
| 5.3.2 | 1 | yes | Only names that the model allows, in the folder that it gives. *Tested.* |
| 5.3.3 | 3 | yes | See 5.2.5. |
| 5.4.1 | 2 | yes | *Tested.* |
| 5.4.2 | 2 | yes | *Tested.* |
| 5.4.3 | 2 | no | Sent files are never given to others again, except rows that were set aside. Whoever wants it can have the folders scanned. |

## 6 Authentication

| | Level | | |
|---|---|---|---|
| 6.1.1 | 1 | yes | [Signing in](security.md#signing-in) |
| 6.1.2 | 2 | yes | [Signing in](security.md#signing-in) |
| 6.1.3 | 2 | yes | [Signing in](security.md#signing-in) |
| 6.2.1 | 1 | yes | 12 characters. *Tested.* |
| 6.2.2 | 1 | yes | *Tested.* |
| 6.2.3 | 1 | yes | *Tested.* |
| 6.2.4 | 1 | yes | The 5,000 most frequent with 12 characters or more. *Tested.* |
| 6.2.5 | 1 | yes | Nothing but length and the list counts. |
| 6.2.6 | 1 | yes | Ordinary password fields with `autocomplete`. |
| 6.2.7 | 1 | yes | Ordinary password fields with `autocomplete`. |
| 6.2.8 | 1 | yes | *Tested.* |
| 6.2.9 | 2 | yes | *Tested.* |
| 6.2.10 | 2 | yes | They never end. |
| 6.2.11 | 2 | yes | Name of the person, `jssdb`, `passwort` and the like. Add the name of the company in your own rules. *Tested.* |
| 6.2.12 | 2 | partly | The list in 6.2.4, not a service with hundreds of millions, because a server should not have to reach the internet. |
| 6.3.1 | 1 | yes | *Tested.* |
| 6.3.2 | 1 | yes | There are none. |
| 6.3.3 | 2 | no | **Gap.** Local users have only a password. With Entra ID or another provider the second factor is asked there. Use that, and keep the local administrator for emergencies. |
| 6.3.4 | 2 | yes | All ways are in [Signing in](security.md#signing-in) and share the same limits. The command line needs an account on the server. |
| 6.3.5 | 3 | no | Gap. Nobody is told about suspicious tries. |
| 6.3.6 | 3 | yes | Not used. |
| 6.3.7 | 3 | no | Gap. The log has new passwords set by an administrator, but the person gets no message. |
| 6.3.8 | 3 | yes | Same text and status, and about the same time. *Tested.* After many wrong tries a name has to wait whether it exists or not. |
| 6.4.1 | 1 | partly | 100 random bits, shown once. It does not have to be changed and does not expire. An administrator who should not know it asks the person to change it. |
| 6.4.2 | 1 | yes | There are none. |
| 6.4.3 | 2 | yes | An administrator can, in the browser or with `--neues-passwort`. The new one is random, and nobody is asked questions. |
| 6.4.4 | 2 | n/a | No second factor. |
| 6.4.5 | 3 | n/a | Nothing expires. |
| 6.4.6 | 3 | partly | The new one is random, but the administrator sees it. See 6.4.1. |
| 6.5.1 | 2 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.2 | 2 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.3 | 2 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.4 | 2 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.5 | 2 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.6 | 3 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.7 | 3 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.5.8 | 3 | n/a | No such codes or devices here. With a provider that is its part. |
| 6.6.1 | 2 | n/a | See 6.5. |
| 6.6.2 | 2 | n/a | See 6.5. |
| 6.6.3 | 2 | n/a | See 6.5. |
| 6.6.4 | 3 | n/a | See 6.5. |
| 6.7.1 | 3 | n/a | See 6.5. |
| 6.7.2 | 3 | n/a | See 6.5. |
| 6.8.1 | 2 | yes | One directory or provider at a time. People are known by its permanent identifier, and a name belongs to the first who has it. |
| 6.8.2 | 2 | yes | Signatures of ID tokens are always checked, with asymmetric algorithms only. |
| 6.8.3 | 2 | n/a | No SAML. |
| 6.8.4 | 2 | no | Set the strength at the provider (in Entra ID: conditional access). JSSDB assumes a password only. |

## 7 Session Management

| | Level | | |
|---|---|---|---|
| 7.1.1 | 2 | yes | [Sessions](security.md#sessions) |
| 7.1.2 | 2 | yes | [Sessions](security.md#sessions): any number. |
| 7.1.3 | 2 | yes | [Signing in with the account of the company](platform.md#signing-in-with-the-account-of-the-company) |
| 7.2.1 | 1 | yes | Only the server looks them up, in its memory. |
| 7.2.2 | 1 | yes | Made anew for every sign-in. There are no fixed keys for an interface. |
| 7.2.3 | 1 | yes | 256 random bits. *Tested.* |
| 7.2.4 | 1 | partly | Every sign-in gets a new session and ends the one that the browser had. *Tested.* After a sign-in at a provider the old one stays valid until it ends, because the browser does not send it along on the way back. |
| 7.3.1 | 2 | no | Gap, accepted. Open pages ask for news all the time and would never count as idle. The lock of the screen has to do it. |
| 7.3.2 | 2 | yes | 12 hours. |
| 7.4.1 | 1 | yes | *Tested.* |
| 7.4.2 | 1 | yes | Local users at once *Tested.*, those of a company after `pruefung_minuten`. |
| 7.4.3 | 2 | yes | All others always end. *Tested.* |
| 7.4.4 | 2 | yes | At the top of every page. |
| 7.4.5 | 2 | partly | `--neues-passwort` or `--loeschen` for one, a restart for all. There is no list of sessions. |
| 7.5.1 | 2 | yes | *Tested.* |
| 7.5.2 | 2 | no | Gap. People can end their other sessions only with a new password. |
| 7.5.3 | 3 | partly | Changing users and deleting a person ask for the password every time, and so does shipping, which has no session. Approving and loading do not. *Tested.* |
| 7.6.1 | 2 | yes | The provider is asked every `pruefung_minuten`. |
| 7.6.2 | 2 | yes | Only after a click. |

## 8 Authorization

| | Level | | |
|---|---|---|---|
| 8.1.1 | 1 | yes | [Users and roles](platform.md#users-and-roles) |
| 8.1.2 | 2 | yes | [Users and roles](platform.md#users-and-roles) |
| 8.1.3 | 3 | yes | [Signing in](security.md#signing-in): only address and known browser, only for wrong passwords. |
| 8.1.4 | 3 | yes | [Signing in](security.md#signing-in): only address and known browser, only for wrong passwords. |
| 8.2.1 | 1 | yes | *Tested.* |
| 8.2.2 | 1 | yes | *Tested.* |
| 8.2.3 | 2 | yes | `verborgen` and `ansehen`. *Tested.* |
| 8.2.4 | 3 | no | Rights do not depend on place, time or device. A provider can do that. |
| 8.3.1 | 1 | yes | *Tested.* |
| 8.3.2 | 3 | partly | Local users at once *Tested.*, those of a company after `pruefung_minuten`. A changed file of a role counts from the next run on. |
| 8.3.3 | 3 | yes | Rows and figures are limited by the rights of the person who asks. Sources are read with their own account, by runs and not for a person. |
| 8.4.1 | 2 | n/a | One project, one company. |
| 8.4.2 | 3 | operator | In the browser an administrator can change users, sources and messages, and ask for an update if root allows it, with the password again each time. Everything else is on the command line of the server. Protect its SSH, and let only your network reach the page. |

## 9 Self-contained Tokens

| | Level | | |
|---|---|---|---|
| 9.1.1 | 1 | yes | Before anything in an ID token is used. Others are not taken. |
| 9.1.2 | 1 | yes | A fixed list without `none` and HMAC. |
| 9.1.3 | 1 | yes | Keys only from the configured provider, over HTTPS. Those in a token are ignored. |
| 9.2.1 | 1 | yes | `exp` and `nbf`, with a minute for clocks that differ. |
| 9.2.2 | 2 | yes | Only an ID token that the provider sent directly, with the nonce of this sign-in. |
| 9.2.3 | 2 | yes | `aud`, and `azp` if there are several. |
| 9.2.4 | 2 | n/a | JSSDB issues no tokens. |

## 10 OAuth and OIDC

| | Level | | |
|---|---|---|---|
| 10.1.1 | 2 | yes | Tokens stay in the memory of the server. |
| 10.1.2 | 2 | yes | State, nonce and PKCE, bound to the browser. |
| 10.2.1 | 2 | yes | Both. |
| 10.2.2 | 2 | n/a | One provider. |
| 10.2.3 | 3 | yes | `openid`, `profile`, what is configured, and with Entra ID `offline_access` for asking again. |
| 10.3.1 | 2 | n/a | JSSDB takes no access tokens. |
| 10.3.2 | 2 | n/a | JSSDB takes no access tokens. |
| 10.3.3 | 2 | n/a | JSSDB takes no access tokens. |
| 10.3.4 | 2 | n/a | JSSDB takes no access tokens. |
| 10.3.5 | 3 | n/a | JSSDB takes no access tokens. |
| 10.4.1 | 1 | n/a | JSSDB is no authorization server. |
| 10.4.2 | 1 | n/a | JSSDB is no authorization server. |
| 10.4.3 | 1 | n/a | JSSDB is no authorization server. |
| 10.4.4 | 1 | n/a | JSSDB is no authorization server. |
| 10.4.5 | 1 | n/a | JSSDB is no authorization server. |
| 10.4.6 | 2 | n/a | JSSDB is no authorization server. |
| 10.4.7 | 2 | n/a | JSSDB is no authorization server. |
| 10.4.8 | 2 | n/a | JSSDB is no authorization server. |
| 10.4.9 | 2 | n/a | JSSDB is no authorization server. |
| 10.4.10 | 2 | n/a | JSSDB is no authorization server. |
| 10.4.11 | 2 | n/a | JSSDB is no authorization server. |
| 10.4.12 | 3 | n/a | JSSDB is no authorization server. |
| 10.4.13 | 3 | n/a | JSSDB is no authorization server. |
| 10.4.14 | 3 | n/a | JSSDB is no authorization server. |
| 10.4.15 | 3 | n/a | JSSDB is no authorization server. |
| 10.4.16 | 3 | n/a | JSSDB is no authorization server. |
| 10.5.1 | 2 | yes | Nonce. |
| 10.5.2 | 2 | yes | `sub`, with Entra ID `oid`. |
| 10.5.3 | 2 | yes | The issuer must be exactly the configured one. |
| 10.5.4 | 2 | yes | `aud` must contain our client id, and `azp` must be it if there are several. |
| 10.5.5 | 2 | n/a | No back-channel logout. |
| 10.6.1 | 2 | n/a | JSSDB is no provider. |
| 10.6.2 | 2 | n/a | JSSDB is no provider. |
| 10.7.1 | 2 | n/a | See 10.4. |
| 10.7.2 | 2 | n/a | See 10.4. |
| 10.7.3 | 2 | n/a | See 10.4. |

## 11 Cryptography

| | Level | | |
|---|---|---|---|
| 11.1.1 | 2 | yes | [Keys, passwords and algorithms](security.md#keys-passwords-and-algorithms) |
| 11.1.2 | 2 | yes | [Keys, passwords and algorithms](security.md#keys-passwords-and-algorithms) |
| 11.1.3 | 3 | no | The list is made by hand, not by a tool. |
| 11.1.4 | 3 | partly | The list exists. Key exchange is hybrid with ML-KEM already; signatures follow the certificates of the company. |
| 11.2.1 | 2 | yes | aws-lc, and argon2 of RustCrypto. Nothing of our own. |
| 11.2.2 | 2 | partly | Hashes of passwords name their algorithm and parameters. The rest changes with a new version. |
| 11.2.3 | 2 | yes | SHA-256, HMAC with 256 bits, AES from 128 bits, curves from 256 bits. Keys of certificates are up to whoever makes them. |
| 11.2.4 | 3 | partly | MACs and password hashes are compared in constant time. Sessions are found in a hash map with a random key, by 256 random bits. |
| 11.2.5 | 3 | yes | A failed check refuses, with the same message for every reason. Trouble with TLS ends the connection. |
| 11.3.1 | 1 | yes | Only AES-GCM and ChaCha20-Poly1305, in TLS. *Tested.* |
| 11.3.2 | 1 | yes | Only AES-GCM and ChaCha20-Poly1305, in TLS. *Tested.* |
| 11.3.3 | 2 | yes | TLS. JSSDB encrypts no files, see 14.1.2. |
| 11.3.4 | 3 | yes | Done by TLS. |
| 11.3.5 | 3 | n/a | Only combined modes. |
| 11.4.1 | 1 | yes | SHA-256. |
| 11.4.2 | 2 | yes | Argon2id with 19 MiB and 2 rounds, as OWASP recommends. *Tested.* |
| 11.4.3 | 2 | yes | SHA-256 or longer for HMAC, and for signatures of a provider. |
| 11.4.4 | 2 | n/a | No keys from passwords. |
| 11.5.1 | 2 | yes | From the operating system. |
| 11.5.2 | 3 | yes | The one of the operating system is made for that. |
| 11.6.1 | 2 | yes | Keys of certificates come from whoever runs JSSDB. |
| 11.6.2 | 3 | yes | X25519MLKEM768, X25519 and the NIST curves. |
| 11.7.1 | 3 | operator | Depends on the processor and the hoster. |
| 11.7.2 | 3 | partly | Columns are read when a query needs them and given back later. They are not encrypted in memory. |

## 12 Secure Communication

| | Level | | |
|---|---|---|---|
| 12.1.1 | 1 | yes | *Tested.* |
| 12.1.2 | 2 | yes | All have forward secrecy. *Tested.* |
| 12.1.3 | 2 | n/a | No certificates of clients. |
| 12.1.4 | 3 | no | No OCSP stapling. Small gap, since many authorities give it up for short certificates. |
| 12.1.5 | 3 | no | No ECH. The name of a server inside a company is no secret there. |
| 12.2.1 | 1 | yes | *Tested.* |
| 12.2.2 | 1 | operator | By whoever runs JSSDB: from the company's authority, or a public one. |
| 12.3.1 | 2 | partly | Encrypted unless somebody writes `--unverschluesselt`. With ODBC the driver decides, and JSSDB says so if the address does not ask for encryption. |
| 12.3.2 | 2 | yes | Always, against the system's authorities or the one given. |
| 12.3.3 | 2 | n/a | One program. |
| 12.3.4 | 2 | n/a | One program. |
| 12.3.5 | 3 | n/a | One program. |

## 13 Configuration

| | Level | | |
|---|---|---|---|
| 13.1.1 | 2 | yes | [Connections](security.md#connections) |
| 13.1.2 | 3 | yes | [Connections](security.md#connections), [Limits](security.md#limits) |
| 13.1.3 | 3 | yes | [Connections](security.md#connections), [Limits](security.md#limits) |
| 13.1.4 | 3 | partly | [Keys, passwords and algorithms](security.md#keys-passwords-and-algorithms) says what to change and when. The dates are up to the company. |
| 13.2.1 | 2 | no | Sources are read with a password, as most databases expect. |
| 13.2.2 | 2 | operator | JSSDB runs as its own user without rights. Sources need only accounts that may read. |
| 13.2.3 | 2 | yes | There are none in JSSDB. |
| 13.2.4 | 2 | partly | Only what was set up is contacted, and `api.github.com` for newer versions unless that is switched off. Use a firewall for a hard limit. |
| 13.2.5 | 2 | partly | Only what was set up is contacted, and `api.github.com` for newer versions unless that is switched off. Use a firewall for a hard limit. |
| 13.2.6 | 3 | yes | See 13.1.2. |
| 13.3.1 | 2 | no | Gap. Passwords of sources are in files that only the user of the service can read, not in a vault. |
| 13.3.2 | 2 | yes | *Tested.* |
| 13.3.3 | 3 | no | See 13.3.1. |
| 13.3.4 | 3 | no | By hand. |
| 13.4.1 | 1 | yes | `.git` of a project cannot be reached. *Tested.* |
| 13.4.2 | 2 | yes | There are none. |
| 13.4.3 | 2 | yes | *Tested.* |
| 13.4.4 | 2 | yes | *Tested.* |
| 13.4.5 | 2 | yes | Without signing in `/health` says one word. `/metrics` needs its secret or the right to load. *Tested.* |
| 13.4.6 | 3 | yes | *Tested.* |
| 13.4.7 | 3 | yes | Only the files that are compiled in. *Tested.* |

## 14 Data Protection

| | Level | | |
|---|---|---|---|
| 14.1.1 | 2 | yes | [Data](security.md#data) |
| 14.1.2 | 2 | yes | [Data](security.md#data) |
| 14.2.1 | 1 | partly | Passwords and sessions never. Filters of a report are in its address, so that it can be sent to colleagues, and can contain values such as a customer. JSSDB logs no addresses. |
| 14.2.2 | 2 | yes | Answers are kept in the memory of the server, separately for each set of rights, and nowhere else. |
| 14.2.3 | 2 | yes | No data are sent to anybody. The question for newer versions names only the word `jssdb`. |
| 14.2.4 | 2 | partly | As [Data](security.md#data) says. Exports are logged. |
| 14.2.5 | 3 | yes | `no-store`, and 404 for what does not exist. *Tested.* |
| 14.2.6 | 3 | yes | Figures can be hidden by role. |
| 14.2.7 | 3 | no | Gap. Nothing is deleted by itself but old backups, the log of access and files that wait. `jssdb app person` deletes what belongs to one person. |
| 14.2.8 | 3 | n/a | Only the cells of a file are kept in the database. The file itself stays as it came. |
| 14.3.1 | 1 | yes | Signing out empties the page and sends `Clear-Site-Data`. |
| 14.3.2 | 2 | yes | *Tested.* |
| 14.3.3 | 2 | yes | Only the address of a page while somebody is at a provider, in `sessionStorage`. |

## 15 Secure Coding and Architecture

| | Level | | |
|---|---|---|---|
| 15.1.1 | 1 | partly | [SECURITY.md](../SECURITY.md) has the order, without times for a fix. |
| 15.1.2 | 2 | partly | `Cargo.lock` names all libraries with checksums, all from crates.io, and each package has a list with their licenses. There is no file in a format for SBOMs. |
| 15.1.3 | 2 | yes | [How many people it serves](platform.md#how-many-people-it-serves), [Limits](security.md#limits) |
| 15.1.4 | 3 | yes | [Risky parts](security.md#risky-parts) |
| 15.1.5 | 3 | yes | [Risky parts](security.md#risky-parts) |
| 15.2.1 | 1 | yes | Checked every day. |
| 15.2.2 | 2 | yes | *Tested.* |
| 15.2.3 | 2 | partly | The program also has commands for tests and measurements. The server does not offer them. |
| 15.2.4 | 3 | yes | Only crates.io, with checksums, and builds with `--locked`. |
| 15.2.5 | 3 | partly | The Linux service runs without rights and cannot write outside its folders. Within the process nothing is separated. |
| 15.3.1 | 1 | yes | *Tested.* |
| 15.3.2 | 2 | yes | Redirects are refused. |
| 15.3.3 | 2 | yes | Every command reads only the fields that it knows. |
| 15.3.4 | 2 | yes | See 4.1.3. |
| 15.3.5 | 2 | yes | Rust. The page compares with `===`. |
| 15.3.6 | 2 | partly | Values that come from data are keys of `Map`, or go through `JSON.parse`. Not searched systematically. |
| 15.3.7 | 2 | yes | The first value counts, and addresses come before the body. Nothing else reads the request. |
| 15.4.1 | 3 | yes | The compiler refuses data races. |
| 15.4.2 | 3 | yes | Rights and the old value are checked under the same lock that guards the change. Files are created with `create_new`. |
| 15.4.3 | 3 | partly | Locks are always taken in the same order by convention, not by a proof. |
| 15.4.4 | 3 | partly | Connections and expensive questions are limited. One person can still fill the queue. |

## 16 Security Logging and Error Handling

| | Level | | |
|---|---|---|---|
| 16.1.1 | 2 | yes | [Logs](security.md#logs) |
| 16.2.1 | 2 | partly | When, who and what. From where only for signing in. |
| 16.2.2 | 2 | yes | Microseconds in UTC. The clock is that of the server. |
| 16.2.3 | 2 | yes | Only those in [Logs](security.md#logs), and the system that they are passed on to. |
| 16.2.4 | 2 | yes | One JSON object per line. |
| 16.2.5 | 2 | yes | *Tested.* |
| 16.3.1 | 2 | yes | Every sign-in and every refused one, with the address. A name that does not exist is left out, because people type passwords there. *Tested.* |
| 16.3.2 | 2 | yes | What was refused to somebody who is signed in. *Tested.* |
| 16.3.3 | 2 | partly | Changes of users, roles, sources and the model, and what was refused. |
| 16.3.4 | 2 | partly | To the log of the service, without the address of who asked. |
| 16.4.1 | 2 | yes | JSON, and no control characters from a provider. *Tested.* |
| 16.4.2 | 2 | partly | Only the user of the service can read and change it, and nobody on the page. Changes show when it is compared with the copy of another system. |
| 16.4.3 | 2 | yes | If it is set up: syslog over TLS. The output of the service has to be collected by the system. *Tested.* |
| 16.5.1 | 2 | yes | *Tested.* |
| 16.5.2 | 2 | yes | The rest goes on if a source, the directory or the mail server is away. |
| 16.5.3 | 2 | yes | What cannot be checked is refused. *Tested.* |
| 16.5.4 | 3 | yes | Every request and run is caught. *Tested.* |

## 17 WebRTC

| | Level | | |
|---|---|---|---|
| 17.1.1 | 2 | n/a | No WebRTC. |
| 17.1.2 | 3 | n/a | No WebRTC. |
| 17.2.1 | 2 | n/a | No WebRTC. |
| 17.2.2 | 2 | n/a | No WebRTC. |
| 17.2.3 | 2 | n/a | No WebRTC. |
| 17.2.4 | 2 | n/a | No WebRTC. |
| 17.2.5 | 3 | n/a | No WebRTC. |
| 17.2.6 | 3 | n/a | No WebRTC. |
| 17.2.7 | 3 | n/a | No WebRTC. |
| 17.2.8 | 3 | n/a | No WebRTC. |
| 17.3.1 | 2 | n/a | No WebRTC. |
| 17.3.2 | 2 | n/a | No WebRTC. |
