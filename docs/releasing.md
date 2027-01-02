# Making a new version

What a version number means and what an update keeps is promised to users [in the handbook](handbuch/versionen.md). This page is about making one.

## With every change

- **[CHANGELOG.md](../CHANGELOG.md)** has one part per version, the next one on top. A pull request that changes something for users or operators adds a line there, in German. What somebody has to do for the update goes under `Vor dem Update`.
- **`version` in `Cargo.toml`** is the next version, not the last one. `jssdb version` adds the commit, so builds in between can be told apart. A test fails if the change log has no part for it.
- **A change of the storage format or of what models may contain** needs a new middle number (0.2.x to 0.3.0). The database has to be kept as it was, [as for format 2](storage-design.md#compressed-table-files), and every older format must still open.
- **GitHub tries the update** for every pull request: [Server package](running-on-a-server.md#building-the-package) and [Windows setup](windows-installer.md#trying-it-on-a-real-windows), each from the first version that was handed out and from the newest published one.

## The button

1. Wait until the workflow "Checks" is green for the commit on `main` that shall be the version. The newest green one is taken, and the run names it.
2. On GitHub: Actions, **New version**, Run workflow, with the number. Or `gh workflow run release.yml -f version=0.2.0`.
3. After about 20 minutes there is a draft under Releases. Only people who may write to the repository see it. Download both packages from there and try them.
4. **Publish** it there. Only now everybody can see it, and GitHub sets the tag `v0.2.0` on the commit it was built from. This step is never done by a workflow.
5. Raise `version` in `Cargo.toml`, and add the next part to the change log. This may come before step 4, when the draft is final but other work has to go on: as soon as "Checks" is green for that commit on `main`, the workflow refuses the old number, so nothing replaces the draft, and publishing it later still sets the tag on its own commit. Until then, do not run the workflow. The checks update from the newest published version; while there is none, from the commit named in both files under `.github/actions`.

**A draft whose number `main` has left** can still get missing notices: bring a commit with them, made on the commit of the draft, into the history of `main` with a merge that keeps the files of `main`, and run the workflow with the number and that commit (`-f commit=...`, in full). It refuses if anything but license texts, `lizenzen.py` and the pages in the top folder has changed since a commit whose "Checks" passed on `main`. It replaces the draft like any other run.

To give up a draft, delete it. Running the workflow again replaces a draft of the same number, never a published version.

The workflow (`.github/workflows/release.yml`) refuses to start from another branch, if `Cargo.toml` or the change log does not fit, or if the version is out already. It builds and tries both packages with the same steps as for a pull request, so what is handed out is exactly what was tried. Every file gets its checksum where it is built, and the last job compares them with what has arrived in the draft. The work is done by `packaging/release.sh`.

| File | Content |
|---|---|
| `jssdb-server-VERSION-linux-x86_64.tar.gz` | [package for a server](running-on-a-server.md) |
| `JSSDB-Setup-VERSION.zip` | [setup for Windows](windows-installer.md), in a ZIP because browsers often refuse an unsigned `.exe` |
| `jssdb-server-VERSION-linux-x86_64.cdx.json`, `JSSDB-Setup-VERSION.cdx.json` | libraries in each, with version, license and checksum, as CycloneDX 1.6 |
| `SHA256SUMS` | checksums of the four |

Versions before 1.0 are marked as previews.

## Signing

Nothing is signed yet, because there is no certificate. The place for it is `JSSDB_SIGN` in `packaging/windows/build.sh`: a command of Windows that signs the file `$f`. Inno Setup calls it for the program, the uninstaller and the setup. The check "Windows setup" tries this with a certificate of its own that nobody trusts.

With a certificate, set `JSSDB_SIGN` in the job `windows` of `release.yml`. Keep its secrets in an environment of the repository that only `main` may use and that asks a person, never in the checks of pull requests. Use a time stamp, or the signatures end with the certificate.

The package for Linux has no place for a signature yet. `SHA256SUMS` proves that a download is complete, not who made it: whoever can replace a file in a release can replace the checksums, too.
