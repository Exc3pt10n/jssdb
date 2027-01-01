# Running on a server

How to run a [project of the platform](platform.md) on a Linux server for several people: setting it up, shipping models to it, backups, updates, and what to do when something breaks. All steps were [tried](#what-was-tried) on Ubuntu 24.04 with systemd.

The page is made for a company network or a VPN. Do not put it on the open internet.

How large the machine has to be: [how many people it serves](platform.md#how-many-people-it-serves).

## Setting it up

You need the program `jssdb`, a certificate for the name of the server with its key, both as PEM files, and an open port in the firewall of the network. There is no package yet: [build](../README.md#build-and-run) the program on the same or an older version of Linux. As administrator:

```sh
install -m 755 jssdb /usr/local/bin/
useradd -r -m -d /var/lib/jssdb jssdb
mkdir -p /etc/jssdb /var/backups/jssdb /var/lib/jssdb/verkauf
cp kette.pem schluessel.pem /etc/jssdb/
chown -R jssdb:jssdb /etc/jssdb /var/backups/jssdb /var/lib/jssdb
chmod 700 /etc/jssdb /var/backups/jssdb /var/lib/jssdb
su -s /bin/sh jssdb -c 'jssdb app nutzer /var/lib/jssdb/verkauf chef --rollen alles'
```

The last command prints the password of the first user. The file `/etc/systemd/system/jssdb@.service` starts the platform with the machine and again after a crash:

```ini
[Unit]
Description=JSSDB, project %i
Wants=network-online.target
After=network-online.target

[Service]
User=jssdb
ExecStart=/usr/local/bin/jssdb app starten /var/lib/jssdb/%i --adresse 0.0.0.0 --port 443 \
  --zertifikat /etc/jssdb/kette.pem --schluessel /etc/jssdb/schluessel.pem --sicherungen /var/backups/jssdb
Restart=on-failure
RestartSec=5
# For ports below 1024. Nothing else needs a right of the administrator.
AmbientCapabilities=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ReadWritePaths=/var/lib/jssdb /var/backups/jssdb

[Install]
WantedBy=multi-user.target
```

```sh
systemctl daemon-reload
systemctl enable --now jssdb@verkauf
journalctl -u jssdb@verkauf          # messages, also about failed backups and damage
```

`verkauf` is the name of the project folder. A second project needs its own port, so give it its own unit file.

Backups on the same disk do not help when it fails. Copy `/var/backups/jssdb` to another machine every day, or mount a disk of another machine there. Folders that end in `.unfertig` are not complete.

## Bringing a model to it

Models are developed elsewhere, with AICA, and [shipped](platform.md#shipping-to-a-server). Deliveries are not sent along, so put them into `/var/lib/jssdb/verkauf/daten` first, readable for the user `jssdb`. If one is missing, the preview names it.

```sh
jssdb app ausliefern verkauf https://server.firma.de --nutzer chef
```

A later version goes the same way while people work. Entries that arrive meanwhile wait or are kept; none is lost.

The other way round, developers can fetch [test data](platform.md#test-data-from-a-server) that the server disguises first. `zugang/testdaten.schluessel` belongs to that. It never leaves the server: whoever has it can find out which replacement stands for which value.

## Users and certificate

- **Users** can be changed at any time: `su -s /bin/sh jssdb -c 'jssdb app nutzer /var/lib/jssdb/verkauf anna --rollen vertrieb'`. All commands for the project run under the account `jssdb`. As `root` they refuse a folder that belongs to another account, because links placed there could lead them to files of the system.
- **Accounts of the company** can sign in too, from [Active Directory, Entra ID or another provider](platform.md#signing-in-with-the-account-of-the-company). `anmeldung.yaml` must be readable for `jssdb`.
- **A renewed certificate** replaces the two files, and both must be readable for `jssdb`: `chown jssdb /etc/jssdb/*.pem`. No restart is needed. The log says whether the new one is in use.

## Updating the program

```sh
systemctl stop jssdb@verkauf
su -s /bin/sh jssdb -c 'jssdb app sichern /var/lib/jssdb/verkauf /var/backups/jssdb'
cp /usr/local/bin/jssdb /usr/local/bin/jssdb.alt
install -m 755 jssdb-neu /usr/local/bin/jssdb
systemctl start jssdb@verkauf
```

- **What people notice:** the page does not answer for this time, and everybody has to sign in again. Whatever was confirmed is stored. An entry whose answer did not come may or may not be; the page shows it after signing in.
- **The way back** is the old program. If it can open the database, nothing else is needed. If it says `unsupported storage format version`, or something else is wrong with the data, restore the backup from before the update. Entries made since then are missing in it.
- **The computers of the developers** need the new program too, then `jssdb app anleitung PROJECT` for the guide of AICA.

## Moving to another machine or restoring

Set up the new machine as above, but without the project folder and the user. Bring the backup to it, then:

```sh
su -s /bin/sh jssdb -c 'jssdb app wiederherstellen /var/backups/jssdb/verkauf-2027-01-31-020000 /var/lib/jssdb/verkauf'
systemctl enable --now jssdb@verkauf
```

Users, passwords, entries and tables are as they were at the time of the backup. Not in it are the certificate, the [passwords of databases](platform.md#databases-as-sources) that are sources, and the one for the directory of the company. Point the name of the server to the new machine, and make sure that the old one does not run any more.

## When the disk is full

Nothing that was saved is lost, and reports go on working. Entries and load runs are refused with `Die Festplatte ist voll. Schaffe Platz und versuche es noch einmal`. They work again as soon as there is room, without a restart.

- **Make room** outside the project first: old logs, packages, backups that are also elsewhere. Never delete anything in the folder `datenbank`.
- **Runs that failed** are in the list of load runs, also if that could not be stored, but then only until the next start. [Messages](platform.md) say it, too.
- **Keep free** at least as much as the folder `datenbank` has. A run that computes tables anew, and taking over the log into the table files, write a second copy before the old one goes. Backups on the same disk need their room in addition.

Tried with a disk of 53 MB (ext4) and one of 40 MB (tmpfs): planning until nothing fitted any more, loading, adding users, killing the platform in this state and starting it again.

## When a table is damaged

Every block of a table has a checksum, so damage leads to an error and not to wrong numbers. No backup is made of a damaged database, and the older ones stay.

- **A table of up to 1 MiB** is read at the start. If it is damaged, the platform does not start, and the log names it.
- **Larger ones** are read when they are needed, and checked in the background after the start. The log says `Die Datenbank ist beschädigt` with the name of the table. Reports that need it show an error, the others work.

Stop the platform, copy the project folder, and look at the state:

```sh
systemctl stop jssdb@verkauf
cp -a /var/lib/jssdb/verkauf /var/lib/jssdb/verkauf-beschaedigt
su -s /bin/sh jssdb -c 'jssdb check --data /var/lib/jssdb/verkauf/datenbank'
```

- **Tables of the model** can be computed again if their deliveries are still there. Delete each damaged one with `jssdb drop TABLE --salvage --data /var/lib/jssdb/verkauf/datenbank`, then run `jssdb app ausfuehren /var/lib/jssdb/verkauf`, both as the user `jssdb`. All entries stay. The same helps for `plattform_stand` and `plattform_fehler`, and for `plattform_laeufe`, whose list of runs is lost.
- **Tables that end in `_journal`, and `plattform_sperren`, `plattform_kommentare` and `plattform_freigaben`** hold what people entered and cannot be computed. Restore the last backup, or see what [recovering](storage-design.md#recovering-rows) can save.

Damage usually comes from the disk or the memory of the machine, so check both before you go on.

## What was tried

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

Not tried: cutting the power of a real machine, a real company network, Windows as the server, more than two people at once, and an update that changes the storage format, because there has been none.
