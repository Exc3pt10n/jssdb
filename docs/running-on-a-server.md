# Running on a server

How to run a [project of the platform](platform.md) on a Linux server for several people: setting it up, shipping models to it, backups, updates, and what to do when something breaks. What was tried is at the end: [the package](#building-the-package), [losing the server](#what-was-tried-with-a-lost-server), [the rest](#what-was-tried-before-there-was-a-package).

The page is made for a company network or a VPN. Do not put it on the open internet.

How large the machine has to be: [how many people it serves](platform.md#how-many-people-it-serves).

## Setting it up

The package is one archive, `jssdb-server-VERSION-linux-x86_64.tar.gz`, for 64-bit Intel and AMD machines with systemd and glibc 2.28 or newer: Red Hat 8, Debian 10, Ubuntu 20.04, SUSE 15 SP3 and everything after them. It is not published anywhere and not signed; `packaging/linux/build.sh OUTPUT_DIR` [builds it](#building-the-package). As root:

```sh
tar xzf jssdb-server-*-linux-x86_64.tar.gz
cd jssdb-server-*/
./jssdb-server installieren
/usr/local/sbin/jssdb-server projekt verkauf
```

The last command creates the project `verkauf`, prints the password of its first user `chef`, and starts it. It starts again with the machine and after a crash. **Only the server itself can reach the page**, on `http://127.0.0.1:4080`; further projects get the next free ports.

| Where | What |
|---|---|
| `/opt/jssdb` | the program, this version and the one before; `jssdb` and `jssdb-server` in `/usr/local` point there |
| `/var/lib/jssdb/verkauf` | the project with its deliveries, `datenbank` and `zugang` |
| `/var/backups/jssdb` | a full backup of every day, the last 14; in `verkauf-laufend` [what changed every 10 minutes](platform.md#backups); in `vor-update` one from before each update |
| `/etc/jssdb/verkauf.conf` | address, port and certificate |
| account `jssdb` | runs the service and owns projects and backups. Nobody else can read them |

`jssdb-server stand` shows the version and the projects, `journalctl -u jssdb@verkauf` the messages, also about failed backups and damage. `jssdb-server app BEFEHL PROJEKT ...` runs every `jssdb app` command under the right account.

### Letting other machines in

For that you need a certificate for the name of the server with its key, both as PEM files, and an open port in the firewall of the network:

```sh
install -o jssdb -g jssdb -m 600 kette.pem schluessel.pem /etc/jssdb/
```

Then replace the line in `/etc/jssdb/verkauf.conf`, and run `systemctl restart jssdb@verkauf`:

```sh
OPTIONEN="--adresse 0.0.0.0 --port 443 --zertifikat /etc/jssdb/kette.pem --schluessel /etc/jssdb/schluessel.pem"
```

Without a certificate a developer with an account on the server can use a tunnel: `ssh -L 4080:127.0.0.1:4080 server.firma.de`, and then `http://localhost:4080` in the browser and for `ausliefern`. If 4080 is taken on the own computer, for example by a project there, use another number in front, `ssh -L 4090:127.0.0.1:4080 ...`, and `http://localhost:4090`. Open the project on the own computer as `http://127.0.0.1:4080` then, not as `localhost` too: browsers keep cookies per name and not per port, so signing in to one would sign you out of the other and send it the session of the server.

### A second backup on another machine

Backups on the same disk do not help when it fails. Mount a folder of another machine as `/var/backups/jssdb-zweit`, for example with this line in `/etc/fstab`, where `nofail` lets the server start without the other machine:

```
sicherung.firma.de:/jssdb  /var/backups/jssdb-zweit  nfs  nofail,soft,timeo=100  0 0
```

Each server needs a folder of its own. The account `jssdb` must be able to write there, and nobody else should be able to read it, because backups are not encrypted. Then add the option to the line in `/etc/jssdb/verkauf.conf`, and restart the project:

```sh
OPTIONEN="--adresse 0.0.0.0 --port 443 ... --zweite-sicherung /var/backups/jssdb-zweit"
```

The service may write only to this folder besides its own. For another one use `systemctl edit jssdb@verkauf` with `ReadWritePaths=` in `[Service]`. The folder must exist when the service starts. What happens when the other machine is away: [backups](platform.md#backups).

## Bringing a model to it

Models are developed elsewhere, with AICA, and [shipped](platform.md#shipping-to-a-server). Deliveries are not sent along, so put them into `/var/lib/jssdb/verkauf/daten` first, readable for the user `jssdb`. If one is missing, the preview names it.

```sh
jssdb app ausliefern verkauf https://server.firma.de --nutzer chef
```

A later version goes the same way while people work. Entries that arrive meanwhile wait or are kept; none is lost.

The other way round, developers can fetch [test data](platform.md#test-data-from-a-server) that the server disguises first. `zugang/testdaten.schluessel` belongs to that. It never leaves the server: whoever has it can find out which replacement stands for which value.

## Users and certificate

- **Users** can be changed at any time: `jssdb-server app nutzer verkauf anna --rollen vertrieb`. All commands for the project run under the account `jssdb`, which `jssdb-server app` does by itself. As `root`, `jssdb app` refuses a folder that belongs to another account, because links placed there could lead it to files of the system.
- **Accounts of the company** can sign in too, from [Active Directory, Entra ID or another provider](platform.md#signing-in-with-the-account-of-the-company). `anmeldung.yaml` must be readable for `jssdb`.
- **A renewed certificate** replaces the two files, and both must be readable for `jssdb`: `chown jssdb /etc/jssdb/*.pem`. No restart is needed. The log says whether the new one is in use.

## Updating the program

What an update keeps, and what the numbers mean, is promised [in the handbook](handbuch/versionen.md) (German). Changes are listed in the [change log](../CHANGELOG.md). The page tells people with the role `alles` [when a newer version is out](platform.md#when-a-newer-version-is-out); `--ohne-versionshinweis` in `OPTIONEN` of `/etc/jssdb/verkauf.conf` switches that off.

```sh
jssdb-server update
```

It fetches the newest published version from GitHub, checks it against `SHA256SUMS`, and installs it. On a server without internet, unpack the new archive and run the same command as for the first time, `./jssdb-server installieren`.

**From the browser:** `jssdb-server update-im-browser an` lets people with the role `alles` start the same under **Verwaltung**, **Zustand**; `aus` takes it back. It is off at first. The platform gets no rights for it: it leaves a note in `/var/lib/jssdb-update/anfrage`, and the service `jssdb-update`, which runs as root, does the rest and takes nothing from the note but the wish. The update is for all projects of the server, whichever asked. `journalctl -u jssdb-update` shows what it did. [What this relies on](security.md#sessions).

Each way stops the projects, makes a backup of each, switches to the new version and starts them again. If a backup fails, nothing is changed. If a project does not start with the new version, the old one comes back by itself.

- **What people notice:** the page does not answer for this time, mostly as long as the backups take, and everybody has to sign in again. Whatever was confirmed is stored. An entry whose answer did not come may or may not be; the page shows it after signing in.
- **The way back** is `jssdb-server zurueck`. It keeps all entries. If the new version has stored the data in a format that the old one cannot read, it says so and changes nothing. Then `jssdb-server zurueck --mit-daten` also brings back the backups from before the update, for all projects or for none. It first says what would be missing, and does it with `--ja`. Entries made since the update are not in the backups, but stay in the folder `verkauf.neuer-stand-DATE` beside the project. It does not work for a project whose folder is a disk of its own, because the folder has to be renamed.
- **Interrupted**, for example by a power cut: run the same command again. It starts the projects that it had stopped.
- **One step back** is possible, to the version before the last update.
- **The backups in `vor-update`** stay until you delete them, and so do folders called `neuer-stand`. [Deleting a person](platform.md#the-data-of-one-person) does not reach them.
- **The computers of the developers** need the new program too, then `jssdb app anleitung PROJECT` for the guide of AICA.

## Moving to another machine or restoring

Install the package on the new machine and mount the second backup there. Restore it before the project is set up:

```sh
jssdb-server app wiederherstellen /var/backups/jssdb-zweit/verkauf-laufend verkauf
jssdb-server projekt verkauf
```

This takes the newest state, at most about 15 minutes old. `jssdb-server app staende FOLDER` lists the others, and `--zeitpunkt "2027-01-31 10:15"` takes the last one up to that minute. The folder has to belong to the account `jssdb` of this machine, which often has another number than on the old one: `chown -R jssdb:jssdb FOLDER`. A daily backup works the same way, with a name like `verkauf-2027-01-31-020000`.

Write the options into `/etc/jssdb/verkauf.conf` again, also the one for the second backup. The new project continues the same folder if it has the same path as the old one, otherwise it begins `verkauf-laufend-2`.

Users, passwords, entries and tables are as they were at the time of the backup. Not in it are the certificate, the [passwords of databases](platform.md#databases-as-sources) that are sources, and the one for the directory of the company. Point the name of the server to the new machine, and make sure that the old one does not run any more.

## When the disk is full

Nothing that was saved is lost, and reports go on working. Entries and load runs are refused with `Die Festplatte ist voll. Schaffe Platz und versuche es noch einmal`. They work again as soon as there is room, without a restart. The log of the service gets a line `Platte fast voll` before that, and another one when there is room again.

- **Make room** outside the project first: old logs, packages, backups that are also elsewhere. Never delete anything in the folder `datenbank`.
- **Runs that failed** are in the list of load runs, also if that could not be stored, but then only until the next start. [Messages](platform.md) say it, too.
- **Keep free** at least as much as the folder `datenbank` has. A run that computes tables anew, and taking over the log into the table files, write a second copy before the old one goes. Backups on the same disk need their room in addition.

Tried with a disk of 53 MB (ext4) and one of 40 MB (tmpfs): planning until nothing fitted any more, loading, adding users, killing the platform in this state and starting it again.

## Removing it

`jssdb-server entfernen` stops the projects and removes the program and the service. Projects, backups, settings and the account `jssdb` stay, and the command says how to delete them too. After installing again, `systemctl enable --now jssdb@verkauf` brings a project back.

## When a table is damaged

The same and all other emergencies step by step, in German, for people who do not know JSSDB: [Notfallhandbuch](handbuch/notfall.md).

Every block of a table has a checksum, so damage leads to an error and not to wrong numbers. No backup is made of a damaged database, and the older ones stay.

- **A table of up to 1 MiB** is read at the start. If it is damaged, the platform does not start, and the log names it.
- **Larger ones** are read when they are needed, and checked in the background after the start. The log says `Die Datenbank ist beschädigt` with the name of the table. Reports that need it show an error, the others work.

Stop the platform, copy the project folder, and look at the state:

```sh
systemctl stop jssdb@verkauf
cp -a /var/lib/jssdb/verkauf /var/lib/jssdb/verkauf-beschaedigt
jssdb-server check --data verkauf/datenbank
```

- **Tables of the model** can be computed again if their deliveries are still there. Delete each damaged one with `jssdb-server drop TABLE --salvage --data verkauf/datenbank`, then run `jssdb-server app ausfuehren verkauf`. All entries stay. The same helps for `plattform_stand` and `plattform_fehler`, and for `plattform_laeufe`, whose list of runs is lost.
- **Tables that end in `_journal`, and `plattform_sperren`, `plattform_kommentare` and `plattform_freigaben`** hold what people entered and cannot be computed. Restore the last backup, or see what [recovering](storage-design.md#recovering-rows) can save.

Damage usually comes from the disk or the memory of the machine, so check both before you go on.

## Building the package

`packaging/linux/build.sh OUTPUT_DIR` needs Docker, Python and Rust. It links the program in a container of Debian 10, so that it runs with every glibc from 2.28 on.
`packaging/linux/test-package.sh NEW OLD IMAGE` installs the archive OLD in a container with systemd, updates to NEW, goes back with and without the data, tries an update that does not start and one without a backup, removes everything and installs again.

The check "Server package" (`.github/workflows/server-package.yml`) does all this on Ubuntu 24.04 and AlmaLinux 8, with a program of 31 December 2026 as the old one, and on Ubuntu also with the previous version from its release. As long as nothing is published, a package of the commit behind the draft of 0.2.0 (0860ae45fe) stands for that. It runs on main and for every pull request that is not only documentation. It uploads nothing. The file to hand out comes from the workflow [Release](releasing.md#a-release), which does the same steps.

**Tried** on 1 January 2027 with these steps, in containers on Ubuntu 22.04 and 24.04 and AlmaLinux 8, 9 and 10 (the same as Red Hat 8 to 10), with the example project, a program from before storage format 2 as the old version, a certificate on port 443, and the container killed at the end. On Debian 11 to 13, SUSE Leap 15.6 and 16.0 and Fedora only the program was started, not the service.
**Not tried:** a real machine, SELinux (containers have none; the package sets the labels with `restorecon`), and updates of large projects.

## Long runs and power cuts

[jssdb_probe.py](../packaging/linux/probe/jssdb_probe.py) lets 200 made-up people read and plan for days while data are loaded and backups made, and computes each figure that they see once more. From a second machine it does the same while the server loses its power, and then looks for everything that was confirmed. It needs the package and Python, nothing else. How to use it, in German: [ANLEITUNG.md](../packaging/linux/probe/ANLEITUNG.md).

**Tried** on 1 January 2027 in a container with AlmaLinux 8, on a file system of its own that was stopped without writing what was still in memory ([nachgestellter_ausfall.sh](../packaging/linux/probe/nachgestellter_ausfall.sh)): after 20 such cuts none of 9,726 confirmed entries was missing. In 20 minutes with 200 people, 20 deliveries and a backup every 2 minutes no figure was wrong and nothing failed. The program noticed a killed service, an entry that was changed behind its back, a delivery with another row, and a database from before the cut. The steps of the guide for a rented server were tried on Ubuntu 24.04, except that the machine was not started anew but its file system stopped. **Not done yet:** 72 hours and real power cuts on a real machine.

## What was tried with a lost server

On 1 January 2027, with containers on one cloud machine and a folder outside them as the second backup:

| Tried | Result |
|---|---|
| Server deleted with its disk, after 30 minutes in which 8 people confirmed 28,256 entries and all tables were computed anew every 97 seconds. The moment was the worst one, just before the next point | An empty container with nothing but the program had the project back from the second backup after 0.9 seconds. What people entered in the last 9.8 minutes was missing, everything before was there |
| The same project of 10.6 GB, deleted, with nothing of the backup in memory | [back after 27 seconds](platform.md#points-every-10-minutes) |

An agent that did not know JSSDB also replaced a killed server with the package alone, with nothing but the [German manual](handbuch/notfall.md): the page was back after 24 seconds.

Not tried: a second machine with a real network drive in between.

## What was tried before there was a package

On 31 December 2026, with containers that run systemd on one cloud machine, a network without a way out, a test authority for certificates and 1 million rows:

| Tried | Result |
|---|---|
| New program while two people entered 500 values | 0.2 seconds without an answer, no confirmed entry lost |
| Old program afterwards (from before numbers were stored in fewer bytes in memory) | reads the database of the new one |
| New version of the model while people entered values | none lost |
| Platform killed before and while the files of a model were replaced | the old model is back, no entry lost |
| Machine killed while two people entered values | back after 1.6 seconds, no confirmed entry lost |
| Backup restored on a machine that never had the project | same reports, entries and password |
| Backup with one wrong byte | refused, nothing left behind |
| Table with one wrong byte under a running platform | found right after the start, errors instead of numbers, computed again from its delivery |
| Small tables with one wrong byte | the platform does not start and names them; works again after deleting them and a run |
| Renewed certificate, first with a key that the platform may not read | the old one stays, the new one is used once the rights are right |

Not tried: cutting the power of a real machine, a real company network, Windows as the server, more than two people at once, and, at that time, an update that changes the storage format.
