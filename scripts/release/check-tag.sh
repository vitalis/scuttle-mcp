#!/bin/sh
# Checks that the tag on GitHub still points to the commit of this run. An annotated tag
# is followed to its commit. Read-only.
#
# usage: check-tag.sh vX.Y.Z   (with `gh`, jq, GITHUB_REPOSITORY and GITHUB_SHA)
set -eu

[ $# -eq 1 ] || {
  echo "usage: check-tag.sh vX.Y.Z" >&2
  exit 2
}
tag=$1
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "check-tag: $1" >&2
  exit 1
}
matches "$tag" "v$version_pattern" || die "bad tag: $tag"
matches "${GITHUB_REPOSITORY:-}" "$repo_pattern" || die "GITHUB_REPOSITORY is not set"
matches "${GITHUB_SHA:-}" '[0-9a-f]{40}' || die "GITHUB_SHA is not set"

# object PATH: sets `type` and `sha` to the object that the answer of a GET names.
object() {
  answer=$(gh api --method GET "repos/$GITHUB_REPOSITORY/$1") || die "cannot read the tag $tag"
  named=$(printf '%s' "$answer" | jq -r '.object | "\(.type) \(.sha)"') ||
    die "cannot read the tag $tag"
  type=${named%% *} sha=${named#* }
  matches "$sha" '[0-9a-f]{40}' || die "cannot read the tag $tag"
}

object "git/ref/tags/$tag"
[ "$type" != tag ] || object "git/tags/$sha"
[ "$type" = commit ] || die "refs/tags/$tag does not name a commit"
[ "$sha" = "$GITHUB_SHA" ] ||
  die "refs/tags/$tag points to $sha, not to the commit of this run, $GITHUB_SHA"
echo "check-tag: ok, $tag is $sha"
