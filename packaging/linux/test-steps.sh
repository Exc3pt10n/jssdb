#!/usr/bin/env bash
# What test-package.sh does inside the container.
set -euo pipefail
server=/usr/local/sbin/jssdb-server
project=/var/lib/jssdb/verkauf
url=http://127.0.0.1:4080

ok() { # TEXT COMMAND...
  local text=$1
  shift
  # Not at once into the file of the last output, which the command may read.
  "$@" > /tmp/this 2>&1 || {
    echo "FAILED: $text: $*"
    cat /tmp/this /tmp/last
    journalctl -u 'jssdb@*' -n 20 --no-pager || true
    exit 1
  }
  mv /tmp/this /tmp/last
  echo "ok: $text"
}
no() { ! "$@"; }
has() { grep -qF -- "$1" <<< "$2"; }
unpack() { # NAME
  rm -rf "/tmp/$1" && mkdir "/tmp/$1" && tar -C "/tmp/$1" --strip-components=1 -xzf "/$1.tar.gz"
}
login() { curl -s -f -c /tmp/cookies -H 'X-JSSDB: 1' --data-urlencode name=chef --data-urlencode "passwort=$(cat /root/password)" $url/api/anmelden; }
get() { curl -s -f -b /tmp/cookies "$url$1"; }
enter() { # MONTH VALUE
  curl -s -f -b /tmp/cookies -H 'X-JSSDB: 1' -d "name=umsatzplanung&version=plan&merkmal=Nord&merkmal=Tee&merkmal=$1&gesehen=&neu=$2" $url/api/planung
}
plan() { get '/api/planung?name=umsatzplanung&version=plan'; }
report() { get '/api/bericht?name=umsatz_warengruppe'; }
planned() { has "$1" "$(plan)"; }
right() { has '28.604,80' "$(report)"; }
active() { systemctl is-active -q "jssdb@$1"; }
version() { readlink /opt/jssdb/aktuell; }
format() { od -An -tu1 -j8 -N1 $project/datenbank/MANIFEST | tr -d ' '; }

if [[ ${1:-} == after-restart ]]; then
  for _ in $(seq 20); do active verkauf && curl -s -o /dev/null $url && break; sleep 1; done
  login > /dev/null
  ok 'after the machine was cut off the page is back with everything' planned 222,00
  exit
fi

unpack old
unpack new
printf 'mine' > /usr/local/bin/jssdb
ok 'a program installed by hand is not replaced' bash -c "! /tmp/old/jssdb-server installieren && grep -q mine /usr/local/bin/jssdb && ! ls /opt/jssdb"
rm /usr/local/bin/jssdb
ok 'the old version installs' /tmp/old/jssdb-server installieren
old=$(version)
ok 'nothing runs without a project' test -z "$(systemctl list-units --plain --no-legend 'jssdb@*')"
ok 'a project starts' $server projekt verkauf
cp /tmp/last /root/projekt.txt
sed -nE 's/.*[Pp]asswort[^:]*: *([^ ]+).*/\1/p' /root/projekt.txt | head -n 1 > /root/password
ok 'it says the password once' test -s /root/password
ok 'a second one gets another port' bash -c "$server projekt zwei | grep -F 127.0.0.1:4081"
# State 0A is listening, and 0100007F is 127.0.0.1.
ok 'nothing can be reached from other machines' bash -c "! awk '\$4 == \"0A\" {print \$2}' /proc/net/tcp /proc/net/tcp6 | grep -v '^0100007F' | grep -iE ':(0FF0|0FF1)\$'"
ok 'the program runs under its own account' bash -c "[[ \$(ps -o user= -C jssdb | sort -u) == jssdb ]] || [[ \$(stat -c %U /proc/\$(systemctl show -p MainPID --value jssdb@verkauf)) == jssdb ]]"
ok 'others cannot read the projects' bash -c "! runuser -u nobody -- ls /var/lib/jssdb && ! runuser -u nobody -- ls /var/backups/jssdb && ! runuser -u nobody -- cat /etc/jssdb/verkauf.conf"
ok 'the service may write nothing else' bash -c "systemctl show -p ProtectSystem jssdb@verkauf | grep strict"

systemctl stop jssdb@verkauf
cp -r /example/. $project/ && chown -R jssdb:jssdb $project
ok 'the example loads' $server app ausfuehren verkauf
systemctl start jssdb@verkauf
sleep 2
login > /dev/null
ok 'the report is right' right
ok 'a plan value is entered' enter 202701 111
before=$(format)

# With a certificate other machines reach the page too. Port 443 needs a right that only the service has.
install -o jssdb -g jssdb -m 600 /keys/kette.pem /keys/schluessel.pem /etc/jssdb/
sed -i -e '/^OPTIONEN/d' -e 's/^# OPTIONEN/OPTIONEN/' /etc/jssdb/zwei.conf
ok 'the second project starts with a certificate' systemctl restart jssdb@zwei
sleep 2
ok 'other machines reach it, encrypted' curl -s -f -o /dev/null --cacert /keys/kette.pem --resolve "server.firma.test:443:127.0.0.1" https://server.firma.test/

# It changes the data to its own format and then fails.
cp -r /tmp/new /tmp/changing && mv /tmp/changing/bin/jssdb /tmp/changing/bin/real
cat > /tmp/changing/bin/jssdb << 'END'
#!/bin/sh
[ "$1" = version ] && echo 'jssdb 9.9.8 (bad1bad1ba, 2027-01-01) x86_64' && exit
[ "$2" = starten ] && /opt/jssdb/aktuell/bin/real checkpoint --data "$3/datenbank"
echo 'broken on purpose' >&2
exit 1
END
ok 'an update that fails after changing the data is taken back' bash -c "! /tmp/changing/jssdb-server installieren"
ok 'the old version is back' test "$(version)" == "$old"
ok 'with data that it can read' test "$(format)" == "$before"
login > /dev/null
ok 'the report is right' right
ok 'the plan value is there' planned 111,00

ok 'the update works' /tmp/new/jssdb-server installieren
new=$(version)
ok 'there is another version' test "$old" != "$new"
ok 'both projects run again' bash -c 'systemctl is-active jssdb@verkauf jssdb@zwei'
login > /dev/null
ok 'the report is right' right
ok 'the plan value is there' planned 111,00
ok 'there are backups from before' bash -c "ls -d /var/backups/jssdb/vor-update/verkauf-*"
ok 'the same again changes nothing' bash -c "/tmp/new/jssdb-server installieren | grep 'schon installiert'"
ok 'another entry' enter 202702 222

if [[ $(format) == "$before" ]]; then
  ok 'the way back keeps the data' $server zurueck
  ok 'the old version is back' test "$(version)" == "$old"
  login > /dev/null
  ok 'the entry made after the update is there' planned 222,00
  ok 'there is no second way back' no $server zurueck
  ok 'the update works again' /tmp/new/jssdb-server installieren
fi

systemctl stop jssdb@verkauf
$server app ausfuehren verkauf --tabelle auftraege_roh > /dev/null
systemctl start jssdb@verkauf
sleep 2
if [[ $(format) != "$before" ]]; then
  ok 'the way back says that the old version cannot read the data' bash -c "$server zurueck 2>&1 | grep -F -- '--mit-daten'"
  ok 'nothing has changed' test "$(version)" == "$new"
  sleep 3
  ok 'everything runs on' active verkauf
  login > /dev/null
  ok 'with all entries' planned 222,00
  enter 202703 5000 > /dev/null
  ok 'the way back with the data first says what it does' bash -c "$server zurueck --mit-daten | grep -F -- '--mit-daten --ja' && readlink /opt/jssdb/aktuell | grep -qx '$new'"

  # A folder that cannot be renamed: nothing may be lost, in no project.
  files() { (cd $project && find . -type f ! -name 'log*' | sort); }
  kept=$(files)
  systemctl stop jssdb@verkauf
  mount --bind $project $project
  systemctl start jssdb@verkauf
  ok 'no way back with the data for a project on its own disk' bash -c "! $server zurueck --mit-daten --ja"
  ok 'it says that all projects are as they were' grep -q 'wie sie waren' /tmp/last
  ok 'no file is lost' test "$(files)" == "$kept"
  ok 'the version is still there' test "$(version)" == "$new"
  sleep 3
  systemctl stop jssdb@verkauf
  umount $project
  ok 'the other project is as it was too' bash -c '! ls -d /var/lib/jssdb/zwei.neuer-stand-*'

  # A project that came after the update, in the new format.
  cp -a $project /var/lib/jssdb/spaeter
  echo 'OPTIONEN="--port 4090"' > /etc/jssdb/spaeter.conf
  ok 'no way back that leaves a project unreadable' bash -c "! $server zurueck --mit-daten --ja"
  ok 'it names the project' grep -q 'Von spaeter' /tmp/last
  ok 'the version is still there' test "$(version)" == "$new"
  rm /etc/jssdb/spaeter.conf

  # Killed in the middle of the swap, with everything stopped.
  sleep 3
  systemctl stop jssdb@verkauf jssdb@zwei
  mv $project $project.neuer-stand-x
  printf 'verkauf\tverkauf.neuer-stand-x\n' > /opt/jssdb/aktuell/weggelegt
  printf 'verkauf\nzwei\n' > /opt/jssdb/angehalten
  ln -s "$old" /opt/jssdb/aktuell.neu
  ok 'the same again puts an interrupted project back' bash -c "/tmp/new/jssdb-server installieren | grep unterbrochen"
  sleep 4
  ok 'both projects run again' bash -c 'systemctl is-active jssdb@verkauf jssdb@zwei'
  login > /dev/null
  ok 'with all entries' planned 5.000,00

  # Only root can read this, and the account wants it.
  mkdir /root/secret && echo top > /root/secret/only-root && chmod -R go= /root/secret
  echo 'passwort: geheim' > /var/lib/jssdb/zwei/zugang/quellen.yaml && chown jssdb /var/lib/jssdb/zwei/zugang/quellen.yaml
  mv $project/zugang $project/zugang.mine && ln -s /root/secret $project/zugang
  ln -s "$new" /opt/jssdb/aktuell.neu
  ok 'the way back with the data' $server zurueck --mit-daten --ja
  ok 'nothing of root got into the project' bash -c "! find /var/lib/jssdb -name only-root | grep ."
  ok 'passwords of sources are still there' bash -c "ls -d /var/lib/jssdb/zwei.neuer-stand-* && grep -q geheim /var/lib/jssdb/zwei/zugang/quellen.yaml"
  ok 'the old version is back' test "$(version)" == "$old"
  login > /dev/null
  ok 'the report is right' right
  ok 'the entries from before the update are there' planned 222,00
  ok 'later ones are not' no planned 5.000,00
  ok 'the newer state is kept' bash -c "ls -d $project.neuer-stand-*/datenbank"
  ok 'the update works again' /tmp/new/jssdb-server installieren
fi

# The account owns the folder of the backups, but nothing else through it.
mv /var/backups/jssdb/vor-update /var/backups/jssdb/away
mkdir /root/system && chmod 755 /root/system && ln -s /root/system /var/backups/jssdb/vor-update
/tmp/new/jssdb-server installieren > /dev/null 2>&1 || true
ok 'a link among the backups gives nothing to the account' test "$(stat -c '%U %a' /root/system)" == 'root 755'
rm /var/backups/jssdb/vor-update && mv /var/backups/jssdb/away /var/backups/jssdb/vor-update

# Killed between the two links: both name the same version, and it has to stay.
before=$(readlink /opt/jssdb/vorher)
ln -sfn "$new" /opt/jssdb/vorher
ok 'no way back to the same version' bash -c "! $server zurueck"
ok 'the version is still there' test -x /opt/jssdb/aktuell/bin/jssdb
ok 'nothing else is broken' $server stand
ln -sfn "$before" /opt/jssdb/vorher
ok 'the project still runs' active verkauf

# A version that says what it is, but does not start.
cp -r /tmp/new /tmp/broken
cat > /tmp/broken/bin/jssdb << 'END'
#!/bin/sh
[ "$1" = version ] && echo 'jssdb 9.9.9 (bad0bad0ba, 2027-01-01) x86_64' && exit
echo 'broken on purpose' >&2
exit 1
END
ok 'an update that does not start is taken back' bash -c "! /tmp/broken/jssdb-server installieren && readlink /opt/jssdb/aktuell | grep -qx '$new'"
ok 'everything runs on' active verkauf
login > /dev/null
ok 'with all entries' planned 222,00
ok 'nothing of it is left' bash -c "! ls /opt/jssdb | grep -F 9.9.9"

# An update that somebody asks for in the browser. The container has no network, so the files come from a folder.
ask() { curl -s -b /tmp/cookies -H 'X-JSSDB: 1' --data-urlencode "passwort=${1-$(cat /root/password)}" $url/api/verwaltung/update; }
settled() { # WORD TEXT: how it ends
  for _ in $(seq 60); do
    if [[ ! -e /var/lib/jssdb-update/anfrage/neu && $(head -n 1 /var/lib/jssdb-update/stand) == "$1" ]]; then grep -F -- "$2" /var/lib/jssdb-update/stand && return; fi
    sleep 1
  done
  cat /var/lib/jssdb-update/stand
  journalctl -u jssdb-update -n 20 --no-pager
  return 1
}
later=jssdb-server-9.9.7-0123456789-linux-x86_64
mkdir -p /srv/neu "/tmp/later/$later"
cp -r /tmp/new/. "/tmp/later/$later/" && mv "/tmp/later/$later/bin/jssdb" "/tmp/later/$later/bin/real"
cat > "/tmp/later/$later/bin/jssdb" << 'END'
#!/bin/sh
[ "$1" = version ] && [ -e /srv/neu/langsam ] && touch /srv/neu/dabei && sleep 61
[ "$1" = version ] && echo 'jssdb 9.9.7 (0123456789, 2027-01-01) x86_64' && exit
exec "$(dirname "$(readlink -f "$0")")/real" "$@"
END
chmod 755 "/tmp/later/$later/bin/jssdb"
tar -C /tmp/later -czf /srv/neu/jssdb-server-9.9.7-linux-x86_64.tar.gz "$later"
echo "$(printf '0%.0s' $(seq 64))  jssdb-server-9.9.7-linux-x86_64.tar.gz" > /srv/neu/SHA256SUMS
mkdir -p /etc/systemd/system/jssdb-update.service.d
printf '[Service]\nExecStart=\nExecStart=/bin/bash /opt/jssdb/aktuell/jssdb-server update --auf-anfrage /srv/neu\n' > /etc/systemd/system/jssdb-update.service.d/test.conf
systemctl daemon-reload
ok 'nobody updates from the browser before root allows it' bash -c "grep -F update-im-browser <<< '$(ask)' && ! ls /var/lib/jssdb-update/anfrage/neu"
ok 'the account cannot allow it' bash -c '! runuser -u jssdb -- touch /var/lib/jssdb-update/erlaubt'
ok 'root allows it' $server update-im-browser an
ok 'the account cannot write how it went' bash -c '! runuser -u jssdb -- touch /var/lib/jssdb-update/stand'
ok 'it needs the password' bash -c "grep -F 'Passwort stimmt nicht' <<< '$(ask wrong-password)' && ! ls /var/lib/jssdb-update/anfrage/neu"
ok 'it is asked for' has 'ist angefordert' "$(ask)"
ok 'a file that does not fit its checksum is not used' settled fehler 'passt nicht zu seiner Prüfsumme'
ok 'nothing has changed' test "$(version)" == "$new"
ok 'the page says so' has 'passt nicht zu seiner Prüfsumme' "$(get /api/verwaltung/zustand)"
# The service can leave anything there, and root must not follow it.
mkdir -p /root/kept && echo mine > /root/kept/file && rm /var/lib/jssdb-update/stand
runuser -u jssdb -- bash -c 'cd /var/lib/jssdb-update/anfrage && mkdir neu && ln -s /root/kept neu/away && ln -s / neu/root'
ok 'a folder with links instead of a note' settled fehler 'passt nicht zu seiner Prüfsumme'
ok 'nothing behind the links is gone' grep -q mine /root/kept/file
(cd /srv/neu && sha256sum ./*.tar.gz | sed 's|\./||' > SHA256SUMS)
touch /srv/neu/langsam
ok 'it is asked for while the new version is slow' has 'ist angefordert' "$(ask)"
for _ in $(seq 60); do [[ ! -e /srv/neu/dabei ]] || break; sleep 0.5; done
ok 'the update is at work' test -e /srv/neu/dabei
systemctl stop jssdb-update.service
rm /srv/neu/langsam /srv/neu/dabei
ok 'an update that is stopped does not say it is done' settled fehler 'wurde unterbrochen'
ok 'and has changed nothing' test "$(version)" == "$new"
ok 'both projects still run' bash -c 'systemctl is-active jssdb@verkauf jssdb@zwei'
ok 'it is asked for again' has 'ist angefordert' "$(ask)"
ok 'the update works' settled fertig 'Aktualisiert: jssdb 9.9.7'
ok 'the new version is there' test "$(version)" == 9.9.7-0123456789
ok 'both projects run again' bash -c 'systemctl is-active jssdb@verkauf jssdb@zwei'
login > /dev/null
ok 'with all entries' planned 222,00
ok 'the log tells who asked' has 'Update des Programms angefordert' "$(get /api/protokoll?art=daten)"
ok 'the files of the update are gone' bash -c '! ls -d /opt/jssdb/.update.*'
ok 'it is asked for once more' has 'ist angefordert' "$(ask)"
ok 'the same version is not newer' settled fehler 'nicht neuer'
ok 'both projects have run on' bash -c 'systemctl is-active jssdb@verkauf jssdb@zwei'
ok 'the way back' $server zurueck
ok 'the version from before is back' test "$(version)" == "$new"
ok 'root takes it back' $server update-im-browser aus
login > /dev/null
ok 'then nobody can ask' has update-im-browser "$(ask)"
ok 'the same as a command' $server update /srv/neu
ok 'the new version is there' test "$(version)" == 9.9.7-0123456789
ok 'and back' $server zurueck
login > /dev/null

# An update needs a backup, and there is none of a damaged database.
systemctl stop jssdb@zwei
mkdir -p /tmp/keep && cp -a $project/datenbank /tmp/keep/
systemctl stop jssdb@verkauf
largest=$(ls -S $project/datenbank/table-*.dat | head -n 1)
printf 'x' | dd of="$largest" bs=1 seek=200 conv=notrunc 2> /dev/null
ok 'no update without a backup' bash -c "! /tmp/broken/jssdb-server installieren && readlink /opt/jssdb/aktuell | grep -qx '$new'"
rm -rf $project/datenbank && cp -a /tmp/keep/datenbank $project/
systemctl start jssdb@verkauf jssdb@zwei

backup=$(ls -d /var/backups/jssdb/vor-update/verkauf-* | tail -n 1)
ok 'a backup becomes another project' $server app wiederherstellen "$backup" drei
ok 'it names the command to go on with' grep -qF 'Weiter mit: jssdb-server projekt drei' /tmp/last
ok 'it starts' $server projekt drei
ok 'it has the same users' no grep -qi passwort /tmp/last
ok 'the project goes away again' bash -c "systemctl disable --now jssdb@drei && rm /etc/jssdb/drei.conf"

# A way back that was killed between its two renames, and then the removal.
systemctl stop jssdb@verkauf
mv $project $project.neuer-stand-y
printf 'verkauf\tverkauf.neuer-stand-y\n' > /opt/jssdb/aktuell/weggelegt
# And one that was killed after them.
cp -a /var/lib/jssdb/zwei /var/lib/jssdb/zwei.neuer-stand-y
printf 'zwei\tzwei.neuer-stand-y\n' >> /opt/jssdb/aktuell/weggelegt
ok 'the same version again names the newer state' bash -c "/tmp/new/jssdb-server installieren | grep zwei.neuer-stand-y"
ok 'and puts the other project back' test -d $project/datenbank
mv $project $project.neuer-stand-y
ok 'removing' $server entfernen
ok 'it has put the project back' test -d $project/datenbank
ok 'the program is gone' bash -c "! ls /opt/jssdb /usr/local/bin/jssdb $server /etc/systemd/system/jssdb@.service 2> /dev/null | grep . && ! systemctl is-active jssdb@verkauf"
ok 'nothing for updates is left' bash -c "! ls /etc/systemd/system/jssdb-update.path /etc/systemd/system/jssdb-update.service /var/lib/jssdb-update 2> /dev/null | grep ."
ok 'nothing of it runs' bash -c "! readlink /proc/[0-9]*/exe | grep /opt/jssdb"
ok 'projects, backups and settings are there' ls -d $project/datenbank /var/backups/jssdb/vor-update /etc/jssdb/verkauf.conf
ok 'installing again' bash -c "/tmp/new/jssdb-server installieren | grep 'enable --now jssdb@verkauf'"
ok 'the project starts again' systemctl enable --now jssdb@verkauf
sleep 3
login > /dev/null
ok 'the report is right' right
ok 'the plan values are there' planned 222,00
