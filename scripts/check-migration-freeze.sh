#!/usr/bin/env bash
# Fails when a migration file that a v* tag released has changed (ADR-0006).
# A consumer copies the files into its own migration chain and applies only
# the new ones at an upgrade, so a released file must never change under it.
#
#   scripts/check-migration-freeze.sh [repository]
#
# The repository defaults to the one holding this script. The check takes the
# newest v* tag the checked-out commit descends from, pre-release tags such as
# v0.1.0-rc.1 included, since the release workflow publishes on every v* tag.
# Every file under crates/gnomon/migrations at that tag must be byte-identical
# in the commit: not edited, not deleted and not renumbered. A file with a
# higher number than any tagged one is a new file and always allowed. With no
# such tag the check passes, so the files may be reshaped until 0.1.
#
# It compares the commit, not the working tree, and needs the tags and the
# history down to the tag: a shallow clone sees no tag and passes. The lint
# job runs it after a checkout with fetch-depth 0 and fetch-tags.
set -euo pipefail
repo=${1:-"$(dirname "$0")/.."}
migrations=crates/gnomon/migrations
cd "$repo"

if ! tag=$(git describe --tags --abbrev=0 --match 'v*' HEAD 2>/dev/null); then
  echo "no v* tag precedes this commit: the migration files are not frozen yet"
  exit 0
fi

# The commit's migration files, one "<mode> blob <object>\t<path>" per line.
current=$(git ls-tree -r HEAD -- "$migrations/")
released=0
failed=0
while IFS=$'\t' read -r -d '' entry path; do
  released=$((released + 1))
  object=${entry##* }
  now=$(git rev-parse --verify --quiet "HEAD:$path") || now=
  [[ $now == "$object" ]] && continue
  failed=1
  if [[ -n $now ]]; then
    echo "$path was released in $tag and has changed since: put the change in a new migration file" >&2
    continue
  fi
  # The same bytes under another name mean the file was renumbered.
  moved=$(awk -F'\t' -v object="$object" \
    'split($1, entry, " ") == 3 && entry[3] == object { print $2; exit }' <<<"$current")
  if [[ -n $moved ]]; then
    echo "$path was released in $tag and has been renumbered to $moved: restore its name" >&2
  else
    echo "$path was released in $tag and has been deleted: restore it" >&2
  fi
done < <(git ls-tree -r -z "$tag" -- "$migrations/")

if ((failed)); then
  exit 1
fi
echo "the $released migration files released in $tag are unchanged"
