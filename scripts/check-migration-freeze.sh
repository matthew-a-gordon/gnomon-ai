#!/usr/bin/env bash
# Fails when a migration file that a v* tag released has changed (ADR-0006).
# A consumer copies the files into its own migration chain and applies only
# the new ones at an upgrade, so a released file must never change under it.
#
#   scripts/check-migration-freeze.sh [repository]
#
# The repository defaults to the one holding this script. Every file under
# crates/gnomon/migrations at a v* tag that the checked-out commit descends
# from, pre-release tags such as v0.1.0-rc.1 included since the release
# workflow publishes on every v* tag, must be byte-identical in the commit:
# not edited, not deleted and not renumbered. The newest such tag holds every
# file released so far. The check reads every such tag, not only the newest,
# so that a tag on a merged branch cannot hide a later one. A file with a
# higher number than any tagged one is a new file and always allowed. With no
# such tag the check passes, so the files may be reshaped until 0.1.
#
# It exits 1, naming each changed file once with the tag that froze it, the
# oldest by version that holds it. It compares the commit, not the working
# tree, and needs the tags and the history down to them: a shallow clone sees
# no tag and passes. The lint job runs it after a checkout with fetch-depth 0
# and fetch-tags.
set -euo pipefail
repo=${1:-"$(dirname "$0")/.."}
migrations=crates/gnomon/migrations
# A path outside any repository fails here, with git's exit code.
top=$(git -C "$repo" rev-parse --show-toplevel)
cd "$top"

# Oldest first. The suffix setting sorts v0.1.0-rc.1 before v0.1.0.
tags=$(git -c versionsort.suffix=- tag --merged HEAD --list 'v*' --sort=v:refname)
if [[ -z $tags ]]; then
  echo "no v* tag precedes this commit: the migration files are not frozen yet"
  exit 0
fi

# The commit's migration files, one "<mode> blob <object>\t<path>" per line.
current=$(git ls-tree -r HEAD -- "$migrations/")
seen=$'\n'
released=0
failed=0
while read -r tag; do
  while IFS=$'\t' read -r -d '' entry path; do
    [[ $seen == *$'\n'"$path"$'\n'* ]] && continue
    seen+="$path"$'\n'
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
      echo "$path was released in $tag and has been deleted, or renamed and edited: restore it" >&2
    fi
  done < <(git ls-tree -r -z "$tag" -- "$migrations/")
done <<<"$tags"

if ((failed)); then
  exit 1
fi
echo "the $released migration files that v* tags released are unchanged (latest: ${tags##*$'\n'})"
