#!/bin/sh
# Renders scripts/install.sh.in, writing in the version, the repository and the hash of
# each target's archive.
#
# usage: render-installer.sh SHA256SUMS VERSION REPO OUTPUT
set -eu

[ $# -eq 4 ] || {
  echo "usage: render-installer.sh SHA256SUMS VERSION REPO OUTPUT" >&2
  exit 2
}
sums=$1 version=$2 repo=$3 output=$4
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "render-installer: $1" >&2
  exit 1
}
# Everything written into the installer is checked, so none of it can be shell code.
matches "$version" "$version_pattern" || die "bad version: $version"
matches "$repo" "$repo_pattern" || die "bad repository: $repo"

archives=$(release_archives "$version")
table=
seen=
while read -r hash name rest; do
  [ "$name" = scuttle-mcp-installer.sh ] && continue
  matches "$hash" '[0-9a-f]{64}' && [ -z "$rest" ] || die "bad hash line for $name"
  # shellcheck disable=SC2086 # The lists are split into names.
  listed "$name" $archives || die "unexpected file in $sums: $name"
  # shellcheck disable=SC2086
  ! listed "$name" $seen || die "$name is listed twice"
  seen="$seen $name"
  target=${name#"scuttle-mcp-v$version-"}
  target=${target%.tar.gz}
  table="$table    $target) echo $hash ;;
"
done <"$sums"
for name in $archives; do
  # shellcheck disable=SC2086
  listed "$name" $seen || die "missing file: $name is not listed in $sums"
done

TABLE=${table%?} awk -v version="$version" -v repo="$repo" '
  $0 == "    # @TABLE@" { print ENVIRON["TABLE"]; next }
  { gsub(/@VERSION@/, version); gsub(/@REPO@/, repo); print }
' "$scripts/../install.sh.in" >"$output"
chmod 755 "$output"
