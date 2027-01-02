#!/usr/bin/env bash
# Builds the package for a server with Linux: packaging/linux/build.sh OUTPUT_DIR
#
# Needs Docker, Python and Rust with the target x86_64-unknown-linux-gnu, which is used inside a container of Debian 10.
# A program runs with the version of glibc it was linked with or a newer one; that container has 2.28, as Red Hat 8 does.
# For trials with other versions, packed with the script of this one: JSSDB_SOURCE=DIR takes the program from another
# clone, and JSSDB_PROGRAM=FILE one that is there already. Never share CARGO_TARGET_DIR between two clones.
set -euo pipefail

out=$(mkdir -p "$1" && cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
source=${JSSDB_SOURCE:-$root}
target=x86_64-unknown-linux-gnu
build=${CARGO_TARGET_DIR:-$root/target}/linux-package
cd "$root"

program=${JSSDB_PROGRAM:-}
if [[ -z $program ]]; then
  (cd "$source" && cargo fetch --locked --target $target)
  mkdir -p "$build"
  # No network: all sources are fetched. Nothing but the build folder can be written.
  docker run --rm --network none --user "$(id -u):$(id -g)" \
    -v "$source:/src:ro" -v "$(rustc --print sysroot):/rust:ro" -v "${CARGO_HOME:-$HOME/.cargo}/registry:/cargo/registry:ro" -v "$build:/target" \
    -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e PATH=/rust/bin:/usr/bin:/bin -e HOME=/tmp \
    -e GIT_CONFIG_COUNT=1 -e GIT_CONFIG_KEY_0=safe.directory -e GIT_CONFIG_VALUE_0=/src \
    -w /src buildpack-deps:buster cargo build --release --locked --offline -p jssdb-cli
  program=$build/release/jssdb
fi

glibc=$(objdump -T "$program" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -n 1)
if [[ $(printf '%s\n' GLIBC_2.28 "$glibc" | sort -V | tail -n 1) != GLIBC_2.28 ]]; then
  echo "the program needs $glibc" >&2
  exit 1
fi
version=$("$program" version)
[[ $version =~ ^jssdb\ ([0-9.]+)\ \((([0-9a-f]+),\ .*)\) ]] || { echo "unexpected: $version" >&2; exit 1; }
number=${BASH_REMATCH[1]} built=${BASH_REMATCH[2]} commit=${BASH_REMATCH[3]}
if [[ $built == *changed* && -z ${ALLOW_CHANGED:-} ]]; then
  echo "there are changes that are not committed; ALLOW_CHANGED=1 builds anyway" >&2
  exit 1
fi

name=jssdb-server-$number-$commit-linux-x86_64
pack=$(mktemp -d)
trap 'rm -rf "$pack"' EXIT
mkdir -p "$pack/$name/bin"
strip -o "$pack/$name/bin/jssdb" "$program"
chmod 755 "$pack/$name/bin/jssdb"
install -m 755 "$here/jssdb-server" "$pack/$name/"
install -m 644 "$here/jssdb@.service" "$here"/jssdb-update.{path,service} LICENSE "$pack/$name/"
install -d "$pack/$name/ueberwachung"
install -m 644 "$here"/ueberwachung/*.yml "$pack/$name/ueberwachung/"
sed -e "s|@FASSUNG@|$version|g" -e "s|@COMMIT@|$commit|g" "$here/LIESMICH.txt" > "$pack/$name/LIESMICH.txt"
python3 "$root/packaging/windows/lizenzen.py" $target > "$pack/$name/Lizenzen-Dritter.txt"
chmod 644 "$pack/$name"/*.txt
tar -C "$pack" --owner=0 --group=0 --numeric-owner -czf "$out/$name.tar.gz" "$name"
python3 "$root/packaging/windows/lizenzen.py" $target --liste "$commit" > "$out/$name.cdx.json"
sha256sum "$out/$name.tar.gz"
