#!/bin/sh
# Asks crates.io or the MCP Registry whether a version is already there, and prints yes
# or no. Read-only. Any other answer is an error, so a publish is never skipped or
# attempted on a guess.
#
# usage: already-published.sh crate NAME VERSION
#        already-published.sh registry NAME VERSION
set -eu

usage() {
  echo "usage: already-published.sh crate|registry NAME VERSION" >&2
  exit 2
}
[ $# -eq 3 ] || usage
channel=$1 name=$2 version=$3
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "already-published: $1" >&2
  exit 1
}
matches "$version" "$version_pattern" || die "bad version: $version"

case $channel in
  crate)
    # The sparse index files names of four or more characters under their first four.
    matches "$name" '[a-z0-9_-]{4,64}' || die "bad crate name: $name"
    first=$(printf '%s' "$name" | cut -c1-2)
    second=$(printf '%s' "$name" | cut -c3-4)
    url=https://index.crates.io/$first/$second/$name
    ;;
  registry)
    matches "$name" '[A-Za-z0-9.-]+/[A-Za-z0-9._-]+' || die "bad server name: $name"
    url=https://registry.modelcontextprotocol.io/v0.1/servers/${name%/*}%2F${name#*/}/versions/$version
    ;;
  *) usage ;;
esac

body=$(mktemp "${TMPDIR:-/tmp}/scuttle-mcp-query.XXXXXX")
trap 'rm -f "$body"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
status=$(curl --proto '=https' --tlsv1.2 -sS --retry 3 --max-time 60 \
  --user-agent scuttle-mcp-release -o "$body" -w '%{http_code}' "$url") ||
  die "cannot reach $url"

case $channel/$status in
  */404) echo no ;;
  crate/200)
    versions=$(jq -r .vers "$body") || die "cannot read the index at $url"
    [ -n "$versions" ] || die "the index at $url is empty"
    if printf '%s\n' "$versions" | grep -qxF -- "$version"; then echo yes; else echo no; fi
    ;;
  registry/200)
    # The output is compared, not `jq -e`: jq 1.6 succeeds with -e on no input.
    # shellcheck disable=SC2016 # $name and $version are jq variables.
    same=$(jq --arg name "$name" --arg version "$version" \
      '.server.name == $name and .server.version == $version' "$body") || same=
    [ "$same" = true ] || die "unexpected answer from $url"
    echo yes
    ;;
  *) die "$url answered $status" ;;
esac
