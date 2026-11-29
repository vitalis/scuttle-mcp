#!/bin/sh
# Checks that a release holds exactly the files in the bundle: the same names, sizes
# and SHA-256. A file for which GitHub reports no SHA-256 counts as different.
#
# usage: compare-assets.sh BUNDLE-DIR ASSETS-JSON
#
# ASSETS-JSON is the output of `gh release view TAG --json assets`.
set -eu

[ $# -eq 2 ] || {
  echo "usage: compare-assets.sh BUNDLE-DIR ASSETS-JSON" >&2
  exit 2
}
bundle=$1
die() {
  echo "compare-assets: $1" >&2
  exit 1
}
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$(dirname -- "$0")/lib.sh"

# One line for each asset: name, size, and digest or `-`.
listed=$(jq -er '.assets | if type == "array" then
    "\(length)", (.[] | "\(.name)\t\(.size)\t\(.digest // "-")")
  else error("no assets") end' "$2") || die "cannot read the assets in $2"
listed=$(printf '%s\n' "$listed" | sed 1d)
tab=$(printf '\t')

differences=0
differ() {
  echo "compare-assets: $1" >&2
  differences=1
}

count=0
for path in "$bundle"/*; do
  [ -f "$path" ] || continue
  count=$((count + 1))
  name=${path##*/}
  entry=$(printf '%s\n' "$listed" | awk -F "$tab" -v name="$name" '$1 == name')
  if [ -z "$entry" ]; then
    differ "missing from the release: $name"
    continue
  fi
  size=$(wc -c <"$path" | tr -d ' ')
  [ "$(printf '%s' "$entry" | cut -f2)" = "$size" ] || differ "size differs: $name"
  digest=$(printf '%s' "$entry" | cut -f3)
  if [ "$digest" = - ]; then
    differ "no digest: $name"
  else
    hash=$(sha256 "$path")
    [ "$digest" = "sha256:$hash" ] || differ "digest differs: $name"
  fi
done
[ "$count" -gt 0 ] || die "the bundle $bundle has no files"

# Names on the release that the bundle lacks, and names listed twice.
names=$(printf '%s\n' "$listed" | cut -f1)
while IFS= read -r name; do
  [ -z "$name" ] && continue
  case $name in */*) differ "not in the bundle: $name" && continue ;; esac
  [ -f "$bundle/$name" ] || differ "not in the bundle: $name"
done <<EOF_NAMES
$names
EOF_NAMES
[ -z "$(printf '%s\n' "$names" | sort | uniq -d)" ] || differ "the release lists a name twice"

[ "$differences" -eq 0 ] || exit 1
echo "compare-assets: $count files match"
