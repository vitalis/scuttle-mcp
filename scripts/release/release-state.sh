#!/bin/sh
# Prints the state of the GitHub release of a tag: none, draft or published. Read-only.
# Any other answer from GitHub, or more than one release for the tag, is an error, so
# nothing is built or published on a guess.
#
# The answer comes from the list of all releases, and `none` only from a list that was
# read whole and has no release of the tag. `gh release view` cannot say that: it makes
# two requests, and if both fail and either says "not found", it reports only "release
# not found" (FetchRelease, gh 2.103.0).
#
# GitHub lists drafts only to a token with push access (`contents: write`). With any
# other token, a draft is not seen, and `none` means only that no release is published:
# act on nothing but `published` then.
#
# usage: release-state.sh vX.Y.Z   (with `gh` and jq; set GH_REPO outside a checkout)
set -eu

[ $# -eq 1 ] || {
  echo "usage: release-state.sh vX.Y.Z" >&2
  exit 2
}
tag=$1
die() {
  echo "release-state: $1" >&2
  exit 1
}

# Every page, as one array of pages. gh fails if any request does. {owner} and {repo}
# are filled in by gh.
pages=$(gh api --method GET --paginate --slurp 'repos/{owner}/{repo}/releases?per_page=100') ||
  die "cannot read the release of $tag: gh cannot list the releases"
# The output is compared, not the exit status: jq 1.6 succeeds with -e on no input.
state=$(printf '%s' "$pages" | jq -r --arg tag "$tag" '
  if type == "array" and length > 0
    and all(.[]; type == "array"
      and all(.[]; (.tag_name | type) == "string" and (.draft | type) == "boolean"))
  then [.[][] | select(.tag_name == $tag) | if .draft then "draft" else "published" end]
    | if length == 0 then "none" elif length == 1 then .[0] else "several" end
  else "unexpected" end') || state=
case $state in
  none | draft | published) echo "$state" ;;
  several) die "there is more than one release for $tag: see docs/releasing.md" ;;
  *) die "cannot read the release of $tag: unexpected list of releases" ;;
esac
