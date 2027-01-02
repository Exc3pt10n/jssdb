#!/usr/bin/env bash
# A new version, from the check before to the files in its release. Used by .github/workflows; see docs/releasing.md.
#
#   release.sh prepare [RELEASE TAG]     check whether the commit that is checked out can become this release, a number of
#                                        GitHub, or any without one. Prints for the workflow:
#                                        version=...; build=yes, or no if the release has its files; checked=yes, if
#                                        the checks have passed for this commit on main
#   release.sh compare FOLDER VERSION    compare the files there with the checksums from the input, write SHA256SUMS
#   release.sh attach FOLDER VERSION RELEASE   add the files of FOLDER to the release
#   release.sh previous ENDING FOLDER    fetch the file with this ending from the newest release that has its files and
#                                        check it; prints its path, or nothing if there is none
#
# It never publishes anything: that is what a person has done before.
# Needs gh with GH_TOKEN, and GITHUB_REPOSITORY.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

stop() { echo "release.sh: $*" >&2; exit 1; }
api() { gh api "repos/$GITHUB_REPOSITORY/$1" "${@:2}"; }

files() { # VERSION: what belongs to a version, besides SHA256SUMS
  printf '%s\n' "JSSDB-Setup-$1.cdx.json" "JSSDB-Setup-$1.zip" \
    "jssdb-server-$1-linux-x86_64.cdx.json" "jssdb-server-$1-linux-x86_64.tar.gz"
}

notes() { # VERSION: its part of CHANGELOG.md, without the remark that it is not finished
  local text
  text=$(tr -d '\r' < "$root/CHANGELOG.md" | awk -v head="## $1" '/^## /{on = $0 == head; next} on && $0 != "Noch in Arbeit."' | sed '/./,$!d')
  [[ -n $text ]] || stop "CHANGELOG.md says nothing about $1"
  printf '%s\n' "$text"
}

# An upload that was cut off stays in the list, but is not "uploaded".
finished() { # RELEASE: prints something if it has all its files, because SHA256SUMS comes last
  api "releases/$1/assets?per_page=100" --jq '.[] | select(.name == "SHA256SUMS" and .state == "uploaded") | .id'
}

prepare() { # [RELEASE TAG]
  local release=${1:-} tag=${2:-} version commit there runs
  if [[ -n $release ]]; then
    # They were tried, and somebody may have them already.
    there=$(finished "$release")
    if [[ -n $there ]]; then
      echo "The release $tag has its files, nothing is built." >&2
      echo build=no
      return
    fi
  fi
  version=$(sed -nE 's/^version = "(.*)"/\1/p' "$root/Cargo.toml")
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || stop "the version in Cargo.toml is $version, and not like 0.3.0"
  notes "$version" > /dev/null
  commit=$(git -C "$root" rev-parse HEAD)
  if [[ -n $release ]]; then
    [[ $tag == "v$version" ]] || stop "the tag of this release is $tag, but its commit is version $version: the tag has to be v$version"
    git -C "$root" merge-base --is-ancestor "$commit" origin/main || stop "$commit is not in the history of main"
  fi
  runs=$(api "actions/workflows/checks.yml/runs?head_sha=$commit&branch=main&event=push&status=success" --jq .total_count)
  printf 'version=%s\nbuild=yes\nchecked=%s\n' "$version" "$([[ $runs =~ ^[1-9][0-9]*$ ]] && echo yes || echo no)"
  echo "Version $version from commit $commit" >&2
}

compare() { # FOLDER VERSION < checksums
  local sums
  sums=$(grep . | sort -k 2)
  cd "$1"
  [[ $(awk '{print $2}' <<< "$sums") == "$(files "$2" | sort)" ]] || stop "these checksums are there: $sums"
  [[ $(find . -type f -printf '%P\n' | sort) == "$(files "$2" | sort)" ]] || stop "these files are there: $(ls)"
  sha256sum --quiet --strict -c <<< "$sums" >&2 || stop "a file is not the one that was built"
  tee SHA256SUMS <<< "$sums"
}

upload() { # FILE RELEASE
  gh api -X POST "https://uploads.github.com/repos/$GITHUB_REPOSITORY/releases/$2/assets?name=$(basename "$1")" \
    -H 'Content-Type: application/octet-stream' --input "$1" > /dev/null
}

attach() { # FOLDER VERSION RELEASE
  local folder=$1 version=$2 release=$3 name id now
  [[ -z $(finished "$release") ]] || stop "the release has its files already"
  # Left over from an attempt that was cut off. Without SHA256SUMS nobody has used them.
  while read -r id name; do
    if grep -qxF "$name" <<< "$(files "$version"; echo SHA256SUMS)"; then api "releases/assets/$id" -X DELETE; fi
  done <<< "$(api "releases/$release/assets?per_page=100" --jq '.[] | "\(.id) \(.name)"')"
  for name in $(files "$version"); do upload "$folder/$name" "$release"; done
  # What the person has left empty. Versions before 1.0 are previews.
  now=$(api "releases/$release")
  name=$(jq -r '.name // ""' <<< "$now")
  api "releases/$release" -X PATCH -f tag_name="v$version" -f name="${name:-JSSDB $version}" \
    -f body="$(jq -e -r '.body // "" | select(test("[^\\s]"))' <<< "$now" || notes "$version")" \
    -F prerelease="$([[ $version == 0.* ]] && echo true || jq .prerelease <<< "$now")" --jq .html_url
  # Last of all: with it the release counts as finished.
  upload "$folder/SHA256SUMS" "$release"
}

previous() { # ENDING FOLDER
  local tag id name there sums
  # Versions before 1.0 are marked as previews, so GitHub's own "latest" does not find them.
  tag=$(api "releases?per_page=100" --jq '.[] | select((.draft | not) and any(.assets[]; .name == "SHA256SUMS" and .state == "uploaded")) | .tag_name
    | select(test("^v[0-9]+[.][0-9]+[.][0-9]+$"))' | sort -V | tail -n 1)
  [[ -n $tag ]] || return 0
  there=$(api "releases/tags/$tag" --jq '.assets[] | "\(.name) \(.id)"')
  mkdir -p "$2"
  read -r name id < <(grep -F -- "$1 " <<< "$there") || stop "$tag has no file $1"
  api "releases/assets/$id" -H 'Accept: application/octet-stream' > "$2/$name"
  id=$(awk '$1 == "SHA256SUMS" {print $2}' <<< "$there")
  sums=$(api "releases/assets/$id" -H 'Accept: application/octet-stream')
  grep -qxF "$(sha256sum < "$2/$name" | cut -d ' ' -f 1)  $name" <<< "$sums" || stop "the checksum of $name is wrong"
  echo "$2/$name"
}

command=${1:-}
case $command in
  prepare | compare | attach | previous) shift && "$command" "$@" ;;
  *) stop "see the head of this file" ;;
esac
