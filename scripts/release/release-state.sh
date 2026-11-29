#!/bin/sh
# Prints the state of the GitHub release of a tag: none, draft or published. Read-only.
# Any other answer from GitHub is an error, so nothing is built or published on a guess.
# A draft is visible only to a token that can write the repository's contents.
#
# usage: release-state.sh vX.Y.Z   (with `gh`; set GH_REPO outside a checkout)
set -eu

[ $# -eq 1 ] || {
  echo "usage: release-state.sh vX.Y.Z" >&2
  exit 2
}
if answer=$(gh release view "$1" --json isDraft --jq .isDraft 2>&1); then
  case $answer in
    true) echo draft ;;
    false) echo published ;;
    *)
      echo "release-state: unexpected answer for $1: $answer" >&2
      exit 1
      ;;
  esac
elif [ "$answer" = "release not found" ]; then
  echo none
else
  echo "release-state: cannot read the release of $1: $answer" >&2
  exit 1
fi
