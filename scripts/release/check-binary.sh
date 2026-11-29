#!/bin/sh
# Checks a built macOS binary before it is packaged.
#
# usage: check-binary.sh BINARY TARGET VERSION
set -eu

[ $# -eq 3 ] || {
  echo "usage: check-binary.sh BINARY TARGET VERSION" >&2
  exit 2
}
binary=$1 target=$2 version=$3
die() {
  echo "check-binary: $1" >&2
  exit 1
}

case $target in
  aarch64-apple-darwin) expected=arm64 ;;
  x86_64-apple-darwin) expected=x86_64 ;;
  *) die "unsupported target $target" ;;
esac
[ -f "$binary" ] && [ -x "$binary" ] || die "$binary is not an executable file"
case $binary in */*) ;; *) binary=./$binary ;; esac

archs=$(lipo -archs "$binary") || die "cannot read the architecture of $binary"
[ "$archs" = "$expected" ] || die "architecture is $archs, expected $expected"

# Apple silicon runs only signed code. The linker's ad-hoc signature is enough.
codesign --verify "$binary" || die "the code signature does not verify"
signature=$(codesign -dv "$binary" 2>&1) || die "cannot read the code signature"
printf '%s\n' "$signature" | grep -qx 'Signature=adhoc' || die "$binary is not ad-hoc signed"

# The installer's --uninstall knows a server by this text, without running it.
LC_ALL=C grep -qF -- scuttle-mcp:installed-server:v1 "$binary" ||
  die "$binary lacks the installer's marker: uninstall could not know it"

printed=$("$binary" --version </dev/null) || die "$binary --version failed"
[ "$printed" = "scuttle-mcp $version" ] ||
  die "--version printed \"$printed\", expected \"scuttle-mcp $version\""
echo "check-binary: ok, $expected, ad-hoc signed, $printed"
