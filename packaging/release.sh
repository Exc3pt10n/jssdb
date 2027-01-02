#!/usr/bin/env bash
# A new version, from the check before to the draft of its release. Used by .github/workflows; see docs/releasing.md.
#
#   release.sh notes VERSION             its part of CHANGELOG.md
#   release.sh tested [COMMIT]           the newest commit of main whose checks have passed; or COMMIT, if it may become a
#                                        version: see there
#   release.sh begin VERSION             check everything and make an empty draft for the commit that is checked out;
#                                        prints its number
#   release.sh add DRAFT FILE NAME       put a file into the draft as NAME; prints its checksum
#   release.sh finish DRAFT VERSION SUM...   compare all files with these checksums, and add SHA256SUMS
#   release.sh previous ENDING FOLDER    fetch the file with this ending from the newest published version and check it;
#                                        prints its path, or nothing if no version is published
#
# It never publishes anything. A draft can be seen only by people who may write to the repository.
# Needs gh with GH_TOKEN, and GITHUB_REPOSITORY; `begin` and `tested COMMIT` also GITHUB_REF, GITHUB_SHA and all commits.
# JSSDB_ROOT is the checkout to work on, if not the one this script is in.
set -euo pipefail
root=${JSSDB_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}

stop() { echo "release.sh: $*" >&2; exit 1; }
api() { gh api "repos/$GITHUB_REPOSITORY/$1" "${@:2}"; }
sum() { sha256sum < "$1" | cut -d ' ' -f 1; }

files() { # VERSION: what belongs to a version, besides SHA256SUMS
  printf '%s\n' "JSSDB-Setup-$1.cdx.json" "JSSDB-Setup-$1.zip" \
    "jssdb-server-$1-linux-x86_64.cdx.json" "jssdb-server-$1-linux-x86_64.tar.gz"
}

notes() { # VERSION
  local text
  text=$(tr -d '\r' < "$root/CHANGELOG.md" | awk -v head="## $1" '/^## /{on = $0 == head; next} on' | sed '/./,$!d')
  [[ -n $text ]] || stop "CHANGELOG.md says nothing about $1"
  printf '%s\n' "$text"
}

passed() { # COMMIT
  local runs
  runs=$(api "actions/workflows/checks.yml/runs?head_sha=$1&branch=main&event=push&status=success" --jq .total_count) ||
    stop "GitHub does not say whether the checks of $1 have passed"
  [[ $runs != 0 ]]
}

# Not simply the head of main: it moves on while its checks run, and a newer commit replaces one that waits for them.
#
# COMMIT is for a version whose number main has left behind. It has to be in the history of main. If the checks did not run
# for it, they must have passed on main for a commit before it, and since then only notices may have changed: the texts of
# licenses, what collects them, and the pages in the top folder. So the program is the one that was tested.
tested() { # [COMMIT]
  local commit=${1:-} before
  if [[ -n $commit ]]; then
    [[ $commit =~ ^[0-9a-f]{40}$ ]] || stop "the commit has to be named in full"
    git -C "$root" merge-base --is-ancestor "$commit" "$GITHUB_SHA" || stop "$commit is not in the history of main"
    for before in $(git -C "$root" rev-list --first-parent -n 20 "$commit"); do
      git -C "$root" diff --quiet "$before" "$commit" -- . ':!packaging/lizenzen' ':!packaging/windows/lizenzen.py' \
        ':(exclude,glob)*.md' || break
      if passed "$before"; then
        echo "$commit"
        return
      fi
    done
    stop "the checks of $commit on main have not passed"
  fi
  commit=$(api "actions/workflows/checks.yml/runs?branch=main&event=push&status=success&per_page=1" --jq '.workflow_runs[].head_sha')
  [[ -n $commit ]] || stop "no commit on main has passed the checks"
  echo "$commit"
}

begin() { # VERSION
  local version=$1 tag=v$1 own old commit
  commit=$(git -C "$root" rev-parse HEAD)
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || stop "a version looks like 0.2.0"
  [[ $GITHUB_REF == refs/heads/main ]] || stop "versions are made from main only"
  own=$(sed -nE 's/^version = "(.*)"/\1/p' "$root/Cargo.toml")
  [[ $own == "$version" ]] || stop "Cargo.toml says $own"
  notes "$version" > /dev/null
  old=$(api "git/matching-refs/tags/$tag" --jq ".[] | select(.ref == \"refs/tags/$tag\") | .ref")
  [[ -z $old ]] || stop "$version is out already"
  # Both packages are tried again in this run, but the tests of the program are not.
  tested "$commit" > /dev/null
  # Left over from an attempt before. Published ones stay. By name too: a draft can lose its tag, see `finish`.
  for old in $(api "releases?per_page=100" --jq ".[] | select(.draft and (.tag_name == \"$tag\" or .name == \"JSSDB $version\"
    or .name == \"JSSDB $version (unvollständig)\")) | .id"); do
    api "releases/$old" -X DELETE
  done
  api releases -f tag_name="$tag" -f target_commitish="$commit" -f name="JSSDB $version (unvollständig)" \
    -f body="$(notes "$version")" -F draft=true -F prerelease="$([[ $version == 0.* ]] && echo true || echo false)" --jq .id
}

add() { # DRAFT FILE NAME
  gh api -X POST "https://uploads.github.com/repos/$GITHUB_REPOSITORY/releases/$1/assets?name=$3" \
    -H 'Content-Type: application/octet-stream' --input "$2" > /dev/null
  sum "$2"
}

finish() { # DRAFT VERSION SUM... in the order of `files`
  local draft=$1 version=$2 folder name id there tag
  shift 2
  folder=$(mktemp -d)
  there=$(api "releases/$draft/assets?per_page=100" --jq '.[] | "\(.name) \(.id)"' | sort)
  [[ $(cut -d ' ' -f 1 <<< "$there") == "$(files "$version" | sort)" ]] || stop "these files are in the draft: $there"
  for name in $(files "$version"); do
    id=$(awk -v n="$name" '$1 == n {print $2}' <<< "$there")
    api "releases/assets/$id" -H 'Accept: application/octet-stream' > "$folder/$name"
    [[ $(sum "$folder/$name") == "${1:-}" ]] || stop "$name is not the file that was built"
    printf '%s  %s\n' "$1" "$name" >> "$folder/SHA256SUMS"
    shift
  done
  add "$draft" "$folder/SHA256SUMS" SHA256SUMS > /dev/null
  # With the tag and the commit again: the first draft, renamed without them, ended up with the tag "untagged-...", and
  # that would be the tag of the published version.
  api "releases/$draft" -X PATCH -f name="JSSDB $version" -f tag_name="v$version" \
    -f target_commitish="$(git -C "$root" rev-parse HEAD)" --jq .html_url
  tag=$(api "releases/$draft" --jq .tag_name)
  [[ $tag == "v$version" ]] || stop "the draft has the tag $tag"
  cat "$folder/SHA256SUMS"
  rm -r "$folder"
}

previous() { # ENDING FOLDER
  local tag id name there sums
  # Versions before 1.0 are marked as previews, so GitHub's own "latest" does not find them.
  tag=$(api "releases?per_page=100" --jq '.[] | select(.draft | not) | .tag_name | select(test("^v[0-9]+[.][0-9]+[.][0-9]+$"))' | sort -V | tail -n 1)
  [[ -n $tag ]] || return 0
  there=$(api "releases/tags/$tag" --jq '.assets[] | "\(.name) \(.id)"')
  mkdir -p "$2"
  read -r name id < <(grep -F -- "$1 " <<< "$there") || stop "$tag has no file $1"
  api "releases/assets/$id" -H 'Accept: application/octet-stream' > "$2/$name"
  id=$(awk '$1 == "SHA256SUMS" {print $2}' <<< "$there")
  sums=$(api "releases/assets/$id" -H 'Accept: application/octet-stream')
  grep -qxF "$(sum "$2/$name")  $name" <<< "$sums" || stop "the checksum of $name is wrong"
  echo "$2/$name"
}

command=${1:-}
case $command in
  notes | tested | begin | add | finish | previous) shift && "$command" "$@" ;;
  *) stop "see the head of this file" ;;
esac
