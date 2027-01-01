#!/usr/bin/env bash
# Acts as if a server had lost its power, for trying `stromausfall` without one. Inside a container with systemd and the
# package, as packaging/linux/test-package.sh starts one:
#
#   nachgestellter_ausfall.sh vorbereiten    puts /var/lib/jssdb on a disk of its own, which is a file with ext4
#   nachgestellter_ausfall.sh PROJECT        cuts it off and starts the project again
#
# The file system stops at once and forgets all that no program has asked it to write for good, as with a real cut. What
# a real disk keeps in its own cache and loses, this does not show.
set -euo pipefail
disk=/root/jssdb-disk.img
home=/var/lib/jssdb

if [[ $1 == vorbereiten ]]; then
  running=$(systemctl list-units --plain --no-legend 'jssdb@*.service' | awk '{print $1}')
  # shellcheck disable=SC2086
  [[ -z $running ]] || systemctl stop $running
  # Made elsewhere if the container has no mkfs: truncate -s 8G FILE; mkfs.ext4 -q FILE
  if [[ ! -e $disk ]]; then
    truncate -s 8G "$disk"
    mkfs.ext4 -q -F "$disk"
  fi
  mount -o loop "$disk" /mnt
  cp -a "$home/." /mnt/
  chown --reference="$home" /mnt && chmod --reference="$home" /mnt
  umount /mnt
  mount -o loop "$disk" "$home"
  # shellcheck disable=SC2086
  [[ -z $running ]] || systemctl start $running
  exit
fi

mountpoint -q "$home" || { echo "first: $0 vorbereiten" >&2; exit 1; }
python=$(command -v python3 || echo /usr/libexec/platform-python)
# EXT4_IOC_SHUTDOWN without writing the journal.
"$python" -c 'import fcntl, os, struct, sys; fcntl.ioctl(os.open(sys.argv[1], os.O_RDONLY), 0x8004587D, struct.pack("I", 2))' "$home"
systemctl kill -s KILL "jssdb@$1"
systemctl stop "jssdb@$1"
for _ in $(seq 50); do umount "$home" 2> /dev/null && break; sleep 0.1; done
mount -o loop "$disk" "$home"
systemctl reset-failed "jssdb@$1" 2> /dev/null || true
systemctl start "jssdb@$1"
