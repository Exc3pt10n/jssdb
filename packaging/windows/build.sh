#!/usr/bin/env bash
# Builds the installer for Windows on Linux: packaging/windows/build.sh OUTPUT_DIR
# In the Linux of a Windows computer (WSL) it runs the programs on that Windows, without Wine. OUTPUT_DIR has to be on
# a drive of Windows then.
#
# Needs Rust with the target below, mingw-w64 (gcc-mingw-w64-x86-64, mingw-w64-x86-64-dev), clang, lld, llvm, Python and Inno Setup 6
# installed in Wine (64 and 32 bit). See docs/windows-installer.md.
#
# JSSDB_SIGN signs the program, the setup and the uninstaller: a command of Windows, with $f for the file and $q for a
# quotation mark. Without it nothing is signed.
set -euo pipefail

out=$(mkdir -p "$1" && cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
target=x86_64-pc-windows-gnu
if [[ -n ${WSL_DISTRO_NAME:-} ]]; then
  wine=env winepath=wslpath drive_c=/mnt/c
  export TMPDIR=$out
else
  wine=wine winepath=winepath drive_c=${WINEPREFIX:-$HOME/.wine}/drive_c
fi
iscc=${ISCC:-"$drive_c/Program Files (x86)/Inno Setup 6/ISCC.exe"}
# Not GNU ld: version 2.41 of Ubuntu writes wrong relocations, and the program crashes on every real Windows.
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=clang
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C link-arg=--target=x86_64-w64-mingw32 -C link-arg=-fuse-ld=lld"
export LC_ALL=C.UTF-8 # for umlauts in names of files
export WINEDEBUG=${WINEDEBUG:--all}
cd "$root"

cargo build --release --locked --target $target -p jssdb-cli
exe=${CARGO_TARGET_DIR:-target}/$target/release/jssdb.exe

# Anything but a part of Windows itself would be missing on another computer.
if x86_64-w64-mingw32-objdump -p "$exe" | grep -i 'DLL Name' | grep -i -E 'libgcc|winpthread|libstdc|vcruntime|msvcp'; then
  echo "jssdb.exe needs libraries that Windows does not bring along" >&2
  exit 1
fi

pack=$(mktemp -d)
trap 'rm -rf "$pack"' EXIT
llvm-strip-18 -o "$pack/jssdb.exe" "$exe" 2> /dev/null || llvm-strip -o "$pack/jssdb.exe" "$exe"

version=$($wine "$pack/jssdb.exe" version | tr -d '\r') || { echo "jssdb.exe does not start (code $?)" >&2; exit 1; }
[[ $version =~ ^jssdb\ ([0-9.]+)\ \((([0-9a-f]+),\ [0-9-]+.*)\) ]] || { echo "unexpected: $version" >&2; exit 1; }
number=${BASH_REMATCH[1]} build=${BASH_REMATCH[2]} commit=${BASH_REMATCH[3]}
if [[ $build == *changed* && -z ${ALLOW_CHANGED:-} ]]; then
  echo "there are changes that are not committed; ALLOW_CHANGED=1 builds anyway" >&2
  exit 1
fi

python3 "$here/verschieben.py" "$pack/jssdb.exe" "$pack/verschoben.exe"
python3 "$here/lizenzen.py" $target > "$pack/Lizenzen-Dritter.txt"
sed 's/$/\r/' LICENSE > "$pack/LICENSE.txt"
sed -e "s|@FASSUNG@|$version|g" -e "s|@COMMIT@|$commit|g" "$here/Anleitung.html" > "$pack/Anleitung.html"
cp -r "$here/beispiel" "$pack/beispiel"
# From another address, as on a real Windows, with data and threads.
[[ $(timeout 60 $wine "$pack/verschoben.exe" version | tr -d '\r') == "$version" ]]
cp -r "$here/beispiel" "$pack/probe"
timeout 60 $wine "$pack/verschoben.exe" app ausfuehren "$($winepath -w "$pack/probe")"
timeout 60 $wine "$pack/verschoben.exe" app bericht "$($winepath -w "$pack/probe")" umsatz_warengruppe | grep -F '164.084,70'
rm -r "$pack/probe" "$pack/verschoben.exe"
printf '/daten/\n/datenbank/\n' > "$pack/beispiel/.gitignore"
# The guide for assistants has to match this version.
$wine "$pack/jssdb.exe" app anleitung "$($winepath -w "$pack/beispiel")"
$wine "$pack/jssdb.exe" app pruefen "$($winepath -w "$pack/beispiel")"

# Without this Wine hides .gitignore from Inno Setup.
[[ -n ${WSL_DISTRO_NAME:-} ]] || wine reg add 'HKCU\Software\Wine' /v ShowDotFiles /d Y /f > /dev/null
sign=()
if [[ -n ${JSSDB_SIGN:-} ]]; then sign=(/DSignieren "/Ssignieren=$JSSDB_SIGN"); fi
$wine "$iscc" /Qp "${sign[@]}" "/DAppVersion=$number" "/DAppStand=$build" "/DAppCommit=$commit" \
  "/DPaket=$($winepath -w "$pack")" "/DAusgabe=$($winepath -w "$out")" "$($winepath -w "$here/setup.iss")"
cp "$pack/jssdb.exe" "$out/jssdb-$number-$commit.exe"
python3 "$here/lizenzen.py" $target --liste "$commit" > "$out/JSSDB-Setup-$number-$commit.cdx.json"
ls -l "$out"
sha256sum "$out"/*"$number-$commit".exe
