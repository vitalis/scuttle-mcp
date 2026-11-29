#!/bin/sh
# Makes the draft release of a tag hold exactly the files in the bundle, creating the
# draft if there is none. It never creates a tag and never changes a published release.
#
# usage: sync-draft.sh vX.Y.Z BUNDLE-DIR CHANGELOG
set -eu

[ $# -eq 3 ] || {
  echo "usage: sync-draft.sh vX.Y.Z BUNDLE-DIR CHANGELOG" >&2
  exit 2
}
tag=$1 bundle=$2 changelog=$3
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "sync-draft: $1" >&2
  exit 1
}
matches "$tag" "v$version_pattern" || die "bad tag: $tag"
[ -f "$bundle/SHA256SUMS" ] || die "$bundle has no SHA256SUMS"

work=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-mcp-draft.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# The release notes: the changelog's section for this version, without its heading.
changelog_section "${tag#v}" "$changelog" >"$work/notes.md"
grep -q '[^[:space:]]' "$work/notes.md" || die "$changelog has no notes for ${tag#v}"

state=$(sh "$scripts/release-state.sh" "$tag")
case $state in
  none)
    gh release create "$tag" --draft --verify-tag --title "$tag" --notes-file "$work/notes.md"
    ;;
  draft) gh release edit "$tag" --title "$tag" --notes-file "$work/notes.md" ;;
  published) die "release $tag is published: its files are never changed" ;;
esac

# Anything on the draft that the bundle lacks is removed.
gh release view "$tag" --json assets --jq '.assets[].name' >"$work/names"
while IFS= read -r name; do
  [ -z "$name" ] && continue
  case $name in
    */*) die "unexpected asset name: $name" ;;
  esac
  [ -f "$bundle/$name" ] || gh release delete-asset "$tag" "$name" --yes
done <"$work/names"

# --clobber replaces a file of the same name, left by an earlier attempt.
for file in "$bundle"/*; do
  [ -f "$file" ] || continue
  gh release upload "$tag" "$file" --clobber
done

gh release view "$tag" --json assets >"$work/assets.json"
sh "$scripts/compare-assets.sh" "$bundle" "$work/assets.json"
