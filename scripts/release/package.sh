#!/bin/sh
# Makes the release archive for one target, with bsdtar (macOS).
#
# usage: package.sh BINARY VERSION TARGET OUTDIR
set -eu

[ $# -eq 4 ] || {
  echo "usage: package.sh BINARY VERSION TARGET OUTDIR" >&2
  exit 2
}
binary=$1 version=$2 target=$3 outdir=$4
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=$scripts/../..
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "package: $1" >&2
  exit 1
}
matches "$version" "$version_pattern" || die "bad version: $version"
matches "$target" "$target_pattern" || die "bad target: $target"
[ -f "$binary" ] || die "$binary is not a file"

top=scuttle-mcp-v$version-$target
stage=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-mcp-package.XXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir "$stage/$top"
cp -- "$binary" "$stage/$top/scuttle-mcp"
cp "$repo/README.md" "$repo/LICENSE-MIT" "$repo/LICENSE-APACHE" "$stage/$top/"
chmod 755 "$stage/$top" "$stage/$top/scuttle-mcp"
chmod 644 "$stage/$top/README.md" "$stage/$top/LICENSE-MIT" "$stage/$top/LICENSE-APACHE"

# Entries are named one by one, in a fixed order, without the builder's identity or
# macOS metadata. With the USTAR format bsdtar wrote no metadata even without the other
# settings against it, which are kept in case the format changes.
COPYFILE_DISABLE=1 tar -cf "$stage/archive.tar" -C "$stage" \
  --format ustar --uid 0 --gid 0 --uname '' --gname '' --numeric-owner \
  --no-xattrs --no-mac-metadata --no-recursion \
  "$top" "$top/scuttle-mcp" "$top/README.md" "$top/LICENSE-MIT" "$top/LICENSE-APACHE"
gzip -n -9 "$stage/archive.tar"

mkdir -p "$outdir"
mv -f "$stage/archive.tar.gz" "$outdir/$top.tar.gz"
echo "$outdir/$top.tar.gz"
