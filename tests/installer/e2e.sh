#!/bin/sh
# Runs the installer of a real release bundle, as the release workflow does before it
# drafts a release. Downloads come from the bundle through the curl shim. On a platform
# with no release, the installer must refuse and install nothing.
#
# usage: e2e.sh BUNDLE-DIR VERSION
set -eu

[ $# -eq 2 ] || {
  echo "usage: e2e.sh BUNDLE-DIR VERSION" >&2
  exit 2
}
version=$2
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
bundle=$(CDPATH='' cd -- "$1" && pwd)
die() {
  echo "e2e: $1" >&2
  exit 1
}

if command -v sha256sum >/dev/null; then
  (cd "$bundle" && sha256sum -c SHA256SUMS) || die "the bundle does not match SHA256SUMS"
else
  (cd "$bundle" && shasum -a 256 -c SHA256SUMS) || die "the bundle does not match SHA256SUMS"
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-e2e.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir "$work/home" "$work/tmp"

# An empty environment: the real HOME is never touched.
installer() {
  env -i HOME="$work/home" TMPDIR="$work/tmp" SHIM_ASSET_DIR="$bundle" \
    PATH="$repo/tests/installer/shims:/usr/bin:/bin:/usr/sbin:/sbin" \
    sh "$bundle/scuttle-mcp-installer.sh" "$@"
}

if [ "$(uname -s)" = Darwin ]; then
  installer || die "the install failed"
  server=$work/home/.local/bin/scuttle-mcp
  printed=$("$server" --version </dev/null) || die "the installed server does not run"
  [ "$printed" = "scuttle-mcp $version" ] || die "installed \"$printed\", expected $version"
  installer --uninstall || die "the uninstall failed"
  [ ! -e "$server" ] || die "the server is still there after uninstall"
else
  if output=$(installer 2>&1); then
    die "the installer succeeded on a platform with no release"
  fi
  printf '%s\n' "$output"
  case $output in
    *"not yet released for"*) ;;
    *) die "the installer failed for another reason" ;;
  esac
  [ ! -e "$work/home/.local" ] || die "the refused install wrote into HOME"
fi
[ -z "$(find "$work/tmp" -name 'scuttle-mcp-install.*')" ] || die "temporary files are left"
echo "e2e: ok"
