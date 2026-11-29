#!/bin/sh
# Completes a release in DIST-DIR, which holds the archive of each release target and
# nothing else: writes SHA256SUMS and renders the installer with the same hashes. Those
# two files may be there from an earlier run, and are written again. render-installer.sh
# refuses a bad version or repository.
#
# usage: assemble.sh DIST-DIR VERSION REPO
set -eu

[ $# -eq 3 ] || {
  echo "usage: assemble.sh DIST-DIR VERSION REPO" >&2
  exit 2
}
dist=$1 version=$2 repo=$3
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "assemble: $1" >&2
  exit 1
}

matches "$version" "$version_pattern" || die "bad version: $version"
archives=$(release_archives "$version")
only_files "$dist" "$archives" "SHA256SUMS scuttle-mcp-installer.sh" ||
  die "$dist must hold the archives of version $version and nothing else"

sums=
for name in $archives; do
  hash=$(sha256 "$dist/$name") || die "cannot hash $name"
  sums="$sums$hash  $name
"
done
printf '%s' "$sums" >"$dist/SHA256SUMS"

installer=$dist/scuttle-mcp-installer.sh
sh "$scripts/render-installer.sh" "$dist/SHA256SUMS" "$version" "$repo" "$installer"
hash=$(sha256 "$installer") || die "cannot hash the installer"
printf '%s  %s\n' "$hash" "${installer##*/}" >>"$dist/SHA256SUMS"
cat "$dist/SHA256SUMS"
