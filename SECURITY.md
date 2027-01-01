# Security

## Reporting a vulnerability

**Please do not open a public issue.** Write to [kontakt@jansesoft.de](mailto:kontakt@jansesoft.de) with "Security" in the subject, in German or English. If this repository shows the button [Report a vulnerability](https://github.com/Exc3pt10n/jssdb/security/advisories/new), you can use that instead.

Helpful, but not required: the version or commit, how you started JSSDB, the steps, and what somebody can do with it. Please send no real data.

You get an answer within 5 working days. We say whether we can confirm the vulnerability, fix it before it becomes public, as far as possible, and agree with you on when that is. Then a security advisory in this repository describes it and names you, if you want that.

There is no bug bounty.

## Testing it yourself

Test only installations of your own, with made-up data. Nobody may attack an installation of somebody else in the name of this project.

## Which versions get fixes

Only the newest state of `main`, until there are releases.

## Vulnerabilities in libraries

The check [Libraries](.github/workflows/libraries.yml) compares all libraries with the [RustSec database](https://rustsec.org) every day, and whenever a pull request changes one. If the daily run fails, it opens an issue, and comments on it when the findings change. GitHub stops daily runs in a public repository after 60 days without any activity; the page of the check then has a button to start them again.

What is used for attacks already, or is critical (CVSS 9 and more) in a part that JSSDB uses, comes before all other work. The rest follows in the order of its severity.

If there is no fixed version yet, the function is switched off or the risk described in an advisory. If JSSDB does not use the affected part, `.cargo/audit.toml` names the vulnerability with the reason and the date.

The database knows Rust libraries, and C libraries mostly as far as Rust ones bring them along. It does not know ODBC drivers and the operating system. Updating them is up to whoever runs JSSDB.
