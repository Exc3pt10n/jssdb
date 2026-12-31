#!/usr/bin/env bash
# Builds the installer for Windows on Linux: packaging/windows/build.sh OUTPUT_DIR
#
# Needs Rust with the target below, mingw-w64 (gcc-mingw-w64-x86-64, mingw-w64-x86-64-dev), Python and Inno Setup 6
# installed in Wine (64 and 32 bit). See docs/windows-installer.md.
set -euo pipefail

out=$(mkdir -p "$1" && cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
target=x86_64-pc-windows-gnu
iscc=${ISCC:-"${WINEPREFIX:-$HOME/.wine}/drive_c/Program Files (x86)/Inno Setup 6/ISCC.exe"}
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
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

version=$(wine "$exe" version | tr -d '\r')
[[ $version =~ ^jssdb\ ([0-9.]+)\ \((([0-9a-f]+),\ [0-9-]+.*)\) ]] || { echo "unexpected: $version" >&2; exit 1; }
number=${BASH_REMATCH[1]} build=${BASH_REMATCH[2]} commit=${BASH_REMATCH[3]}
if [[ $build == *changed* && -z ${ALLOW_CHANGED:-} ]]; then
  echo "there are changes that are not committed; ALLOW_CHANGED=1 builds anyway" >&2
  exit 1
fi

pack=$(mktemp -d)
trap 'rm -rf "$pack"' EXIT
x86_64-w64-mingw32-strip -o "$pack/jssdb.exe" "$exe"
python3 "$here/lizenzen.py" $target > "$pack/Lizenzen-Dritter.txt"
sed 's/$/\r/' LICENSE > "$pack/LICENSE.txt"
sed -e "s|@FASSUNG@|$version|g" -e "s|@COMMIT@|$commit|g" "$here/Anleitung.html" > "$pack/Anleitung.html"
cp -r "$here/beispiel" "$pack/beispiel"
printf '/daten/\n/datenbank/\n' > "$pack/beispiel/.gitignore"
# The guide for assistants has to match this version.
wine "$pack/jssdb.exe" app anleitung "$(winepath -w "$pack/beispiel")"
wine "$pack/jssdb.exe" app pruefen "$(winepath -w "$pack/beispiel")"

# Without this Wine hides .gitignore from Inno Setup.
wine reg add 'HKCU\Software\Wine' /v ShowDotFiles /d Y /f > /dev/null
wine "$iscc" /Qp "/DAppVersion=$number" "/DAppStand=$build" "/DAppCommit=$commit" \
  "/DPaket=$(winepath -w "$pack")" "/DAusgabe=$(winepath -w "$out")" "$(winepath -w "$here/setup.iss")"
ls -l "$out"
sha256sum "$out"/JSSDB-Setup-"$number-$commit".exe
