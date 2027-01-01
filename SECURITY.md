# Security

## Reporting a vulnerability

**Please do not open a public issue.** Write to [kontakt@jansesoft.de](mailto:kontakt@jansesoft.de) with "Security" in the subject, in German or English. If this repository shows the button [Report a vulnerability](https://github.com/Exc3pt10n/jssdb/security/advisories/new), you can use that instead.

Helpful, but not required: the version or commit, how you started JSSDB, the steps, and what somebody can do with it. Please send no real data.

What you can expect:

| When | What |
|---|---|
| Within 3 working days | an answer from a person |
| Within 10 working days | whether we can confirm it, and how severe we think it is |
| Before it is public | a fix, as far as possible, and the time of publication agreed with you. We aim for 90 days at most |
| On publication | a security advisory in this repository that names you, if you want that |

There is no bug bounty.

## Testing it yourself

Test only installations of your own, with made-up data. Nobody may attack an installation of somebody else in the name of this project.

## Which versions get fixes

Only the newest state of `main`, until there are releases.

## Vulnerabilities in libraries

The check [Libraries](.github/workflows/libraries.yml) compares all libraries with the [RustSec database](https://rustsec.org) every day, and whenever a pull request changes one. If it finds something, it opens an issue.

| Severity | Fixed or ruled out within |
|---|---|
| Already used for attacks, or critical (CVSS 9 and more), and JSSDB uses the affected part | 7 days |
| High (CVSS 7 and more) | 14 days |
| Everything else, also withdrawn libraries | 30 days |

If there is no fixed version yet, the function is switched off or the risk described in an advisory. If JSSDB does not use the affected part, `.cargo/audit.toml` names the vulnerability with the reason and the date.

Without a vulnerability, libraries are updated at least every three months.

The database knows Rust libraries, and C libraries mostly as far as Rust ones bring them along. It does not know ODBC drivers and the operating system. Updating them is up to whoever runs JSSDB.
