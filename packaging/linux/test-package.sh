#!/usr/bin/env bash
# Tries the package in a container: packaging/linux/test-package.sh NEW OLD IMAGE
#
# NEW and OLD are archives of build.sh. IMAGE runs systemd and has curl, for example almalinux/9-init. The container has
# no network. Its project is the example as it was at the commit that OLD names, because an older program refuses what the
# model has learned since; so the checkout needs that commit. If OLD writes an older storage format than NEW, the way
# back with the data is tried too.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
box=jssdb-package-$$
commit=$(basename "$2" | sed -nE 's/^jssdb-server-[0-9.]+-([0-9a-f]+)-.*/\1/p')
[[ -n $commit ]] || { echo "the name of $2 has no commit" >&2; exit 1; }
keys=$(mktemp -d)
example=$(mktemp -d)
trap 'rm -rf "$keys" "$example"; docker rm -f "$box" > /dev/null 2>&1 || true' EXIT
git -C "$here/../.." archive "$commit:packaging/windows/beispiel" | tar -x -C "$example"
chmod 755 "$example"
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=server.firma.test -addext 'subjectAltName=DNS:server.firma.test' \
  -addext basicConstraints=critical,CA:FALSE -keyout "$keys/schluessel.pem" -out "$keys/kette.pem" 2> /dev/null
chmod 755 "$keys" && chmod 644 "$keys"/*
docker run -d --name "$box" --privileged --cgroupns=host --network none --tmpfs /run --tmpfs /tmp:exec -v /sys/fs/cgroup:/sys/fs/cgroup:rw \
  -v "$(realpath "$1"):/new.tar.gz:ro" -v "$(realpath "$2"):/old.tar.gz:ro" -v "$example:/example:ro" \
  -v "$keys:/keys:ro" -v "$here/test-steps.sh:/steps.sh:ro" "$3" > /dev/null
up() {
  for _ in $(seq 30); do
    # For `degraded` systemctl fails, and a plain `return` would pass that on and end the script without a word.
    case $(docker exec "$box" systemctl is-system-running 2> /dev/null) in running | degraded) return 0 ;; esac
    sleep 1
  done
}
up
docker exec "$box" bash /steps.sh
# As if the machine lost its power.
docker kill "$box" > /dev/null
docker start "$box" > /dev/null
up
docker exec "$box" bash /steps.sh after-restart
echo "passed on $3"
