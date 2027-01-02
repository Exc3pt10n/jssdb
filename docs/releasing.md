# Making a new version

What a version number means and what an update keeps is promised to users [in the handbook](handbuch/versionen.md). This page is about making one.

## With every change

- **[CHANGELOG.md](../CHANGELOG.md)** has one part per version, the next one on top. A pull request that changes something for users or operators adds a line there, in German. What somebody has to do for the update goes under `Vor dem Update`.
- **`version` in `Cargo.toml`** is the next version, not the last one. `jssdb version` adds the commit, so builds in between can be told apart. A test fails if the change log has no part for it.
- **A change of the storage format or of what models may contain** needs a new middle number (0.2.x to 0.3.0). The database has to be kept as it was, [as for format 2](storage-design.md#compressed-table-files), and every older format must still open.
- **GitHub tries the update** for every pull request: [Server package](running-on-a-server.md#building-the-package) and [Windows setup](windows-installer.md#trying-it-on-a-real-windows), each from the first version that was handed out and from the newest published one.

## A release

1. On GitHub: **Releases**, "Draft a new release", enter the tag `v0.3.0` with the number from `Cargo.toml`, leave the target at `main`, and "Publish release". Title and text may stay empty: the part of the change log is put there.
2. About 25 minutes later the files below are in the release. If something fails, none is added, and GitHub sends an e-mail. Mend it, or start the failed jobs again in the run.
3. Raise `version` in `Cargo.toml`, and add the next part to the change log. The first update from this release is tried with that pull request.

The workflow "Release" (`.github/workflows/release.yml`) does the rest, from the commit of the tag. It

- refuses a tag that does not match `Cargo.toml` and the change log, and a commit that is not in the history of `main`,
- runs "Checks", unless they have passed for this commit on `main`,
- builds and tries both packages with the same steps as for a pull request, so what is handed out is exactly what was tried,
- adds the files only if all of that has passed and each still has the checksum from where it was built. `SHA256SUMS` comes last, and JSSDB tells nobody about a version without it. Only the program 0.2.0 does not know that yet: it names a newer version as soon as that is published, also while its files are being built.

**A release that has its files already is left alone.** So the finished draft of 0.2.0, which was made before this workflow, keeps the files that were tried when it is published.

**To try it before**, run the workflow by hand: Actions, **Release**, Run workflow. It does the same without a release. The files are kept with the run for 7 days, where everybody who is signed in to GitHub can get them.

A workflow never publishes a release. It needs "immutable releases" to be off in the settings of the repository, because it adds the files later.

| File | Content |
|---|---|
| `jssdb-server-VERSION-linux-x86_64.tar.gz` | [package for a server](running-on-a-server.md) |
| `JSSDB-Setup-VERSION.zip` | [setup for Windows](windows-installer.md), in a ZIP because browsers often refuse an unsigned `.exe` |
| `jssdb-server-VERSION-linux-x86_64.cdx.json`, `JSSDB-Setup-VERSION.cdx.json` | libraries in each, with version, license and checksum, as CycloneDX 1.6 |
| `SHA256SUMS` | checksums of the four |

Versions before 1.0 are marked as previews.

## Signing

Nothing is signed yet, because there is no certificate. The place for it is `JSSDB_SIGN` in `packaging/windows/build.sh`: a command of Windows that signs the file `$f`. Inno Setup calls it for the program, the uninstaller and the setup. The check "Windows setup" tries this with a certificate of its own that nobody trusts.

With a certificate, set `JSSDB_SIGN` in the job `windows` of `release.yml`. Keep its secrets in an environment of the repository that only tags `v*` may use and that asks a person, never in the checks of pull requests. Use a time stamp, or the signatures end with the certificate.

The package for Linux has no place for a signature yet. `SHA256SUMS` proves that a download is complete, not who made it: whoever can replace a file in a release can replace the checksums, too.
