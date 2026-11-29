#!/bin/sh
# Tests the scripts in scripts/release/ that need no installer. Nothing here uses the
# network: Git works on a temporary repository, and `gh`, `lipo` and `codesign` are shims.
set -u

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd) || exit 1
fixtures=$repo/tests/release/fixtures
check=$repo/scripts/release/check-version.sh
compare=$repo/scripts/release/compare-assets.sh
binary_check=$repo/scripts/release/check-binary.sh

work=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-release-test.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Keeps the user's and the system's Git settings out of the temporary repository.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

cases=0
failures=0

report() {
  failures=$((failures + 1))
  printf 'FAIL %s: %s\n' "$1" "$2"
  sed 's/^/    /' "$work/output"
}

run() {
  cases=$((cases + 1))
  "$@" >"$work/output" 2>&1
  status=$?
}

expect_pass() {
  label=$1
  shift
  run "$@"
  [ "$status" -eq 0 ] || report "$label" "exit $status, expected 0"
}

# expect_fail LABEL TEXT COMMAND...: the command fails and says TEXT.
expect_fail() {
  label=$1 text=$2
  shift 2
  run "$@"
  if [ "$status" -eq 0 ]; then
    report "$label" "passed, expected a failure"
  elif ! grep -qF -- "$text" "$work/output"; then
    report "$label" "failed without saying: $text"
  fi
}

# expect_check LABEL CHECK TEXT COMMAND...: CHECK is the only check that fails.
expect_check() {
  label=$1 name=$2 text=$3
  shift 3
  run "$@"
  failed=$(sed -n 's/^check-version: FAIL \([a-z-]*\):.*/\1/p' "$work/output" | sort -u)
  if [ "$status" -ne 1 ]; then
    report "$label" "exit $status, expected 1"
  elif [ "$failed" != "$name" ]; then
    report "$label" "expected only check $name to fail"
  elif ! grep -qF -- "$text" "$work/output"; then
    report "$label" "failed without saying: $text"
  fi
}

# check-version.sh without a tag: checks 1 to 5.
expect_pass good sh "$check" --root "$fixtures/good"
while IFS='|' read -r fixture name text; do
  expect_check "$fixture" "$name" "$text" sh "$check" --root "$fixtures/$fixture"
done <<'CASES'
server-version|server-json|.version is 1.2.2
cargo-package-version|server-json|cargo package version is 1.2.2
identifier|server-json|identifier is scuttle,
mcp-name-missing|mcp-name|no visible line
mcp-name-comment|mcp-name|no visible line
mcp-name-quickstart|mcp-name|inside Quickstart
install-command-missing|install-url|Quickstart has no one-line install command
url-readme|install-url|README.md: releases/download/v1.2.2
url-docs|install-url|docs/install.md: releases/download/v1.2.30
url-latest|install-url|releases/latest
no-changelog|changelog|no "## 1.2.3" section
CASES

# changed NAME FILE LINE: a copy of the good fixture with LINE added to FILE.
changed() {
  cp -R "$fixtures/good" "$work/$1"
  printf '\n%s\n' "$3" >>"$work/$1/$2"
}
# Every other way the documents name a version: each must name this one.
number=0
while IFS='|' read -r file name line; do
  number=$((number + 1))
  changed "wrong-$number" "$file" "$line"
  expect_check "$file: $line" "$name" "does not name v1.2.3" \
    sh "$check" --root "$work/wrong-$number"
  changed "right-$number" "$file" "$(printf '%s' "$line" | sed -e 's/v1\.2\.2/v1.2.3/' -e 's|blob/main|blob/v1.2.3|')"
  expect_pass "$file: the same with v1.2.3" sh "$check" --root "$work/right-$number"
done <<'CASES'
README.md|version-refs|gh release verify v1.2.2 -R vitalis/scuttle-mcp
docs/install.md|version-refs|gh release verify-asset v1.2.2 file -R vitalis/scuttle-mcp
README.md|version-refs|gh attestation verify file --source-ref refs/tags/v1.2.2 --deny-self-hosted-runners
docs/install.md|version-refs|[release](https://github.com/vitalis/scuttle-mcp/releases/tag/v1.2.2)
docs/install.md|version-refs|[docs](https://github.com/vitalis/scuttle-mcp/blob/v1.2.2/docs/security.md)
README.md|version-refs|https://github.com/vitalis/scuttle-mcp/blob/main/docs/security.md
CHANGELOG.md|version-refs|[docs](https://github.com/vitalis/scuttle-mcp/blob/v1.2.2/docs/security.md)
README.md|version-refs|tar -xzf scuttle-mcp-v1.2.2-aarch64-apple-darwin.tar.gz
docs/install.md|version-refs|grep ' scuttle-mcp-v1.2.2-aarch64-apple-darwin.tar.gz$' SHA256SUMS
CASES
changed relative-link CHANGELOG.md 'See [Security](docs/security.md).'
expect_check "relative link in the release notes" changelog "relative link: docs/security.md" \
  sh "$check" --root "$work/relative-link"
# Older sections are not release notes of this version.
changed older-section CHANGELOG.md '## 1.2.2

[old](https://github.com/vitalis/scuttle-mcp/blob/v1.2.2/docs/security.md)'
expect_pass "an older section keeps its version" sh "$check" --root "$work/older-section"

# A tag brings in check 6, which needs a repository, `origin/main` and `gh`.
mkdir "$work/bin"
cat >"$work/bin/gh" <<'SHIM'
#!/bin/sh
# listed DRAFT: the listing of releases, with one of this tag.
listed() { printf '[[{"tag_name":"v1.2.3","draft":%s}]]\n' "$1"; }
case "$*" in
  'api --method GET --paginate --slurp repos/{owner}/{repo}/releases?per_page=100')
    case "${SHIM_RELEASE:-none}" in
      none) echo '[[]]' ;;
      draft) listed true ;;
      published | hidden) listed false ;;
      error) echo "gh: Bad credentials (HTTP 401)" >&2; exit 1 ;;
    esac
    ;;
  "release view "*)
    case "${SHIM_RELEASE:-none}" in
      # `hidden`: published, but gh reports only the "not found" of its other request.
      none | hidden) echo "release not found" >&2; exit 1 ;;
      draft) echo true ;;
      published) echo false ;;
      error) echo "HTTP 401: Bad credentials" >&2; exit 1 ;;
    esac
    ;;
  *) exit 64 ;;
esac
SHIM
chmod 755 "$work/bin/gh"
tagged=$work/tagged
cp -R "$fixtures/tag-mismatch" "$tagged"
g() { git -C "$tagged" -c user.name=test -c user.email=test@example.invalid "$@"; }
g init -q -b main && g add . && g commit -q -m release || exit 1
g tag v1.2.3 && g tag v1.2.4 && g update-ref refs/remotes/origin/main HEAD || exit 1

# with_release STATE ARGS...: runs check-version.sh on the repository with the gh shim.
with_release() {
  state=$1
  shift
  PATH="$work/bin:$PATH" SHIM_RELEASE=$state sh "$check" --root "$tagged" "$@"
}

expect_pass "tag, no release" with_release none --tag v1.2.3
expect_pass "tag, draft release" with_release draft --tag v1.2.3
expect_check tag-mismatch version-tag "tag v1.2.4 does not match package version 1.2.3" \
  with_release none --tag v1.2.4
expect_check "published release" tag-git "already published" with_release published --tag v1.2.3
expect_check "published release that gh release view hides" tag-git "already published" \
  with_release hidden --tag v1.2.3
expect_pass "published release, allowed" with_release published --tag v1.2.3 --allow-published
expect_check "gh error, published allowed" tag-git "cannot tell whether" \
  with_release error --tag v1.2.3 --allow-published
expect_check "gh error" tag-git "cannot tell whether" with_release error --tag v1.2.3
g commit -q --allow-empty -m later && g tag -f v1.2.3 >/dev/null || exit 1
expect_check "tag not on main" tag-git "not an ancestor of origin/main" \
  with_release none --tag v1.2.3
g tag -d v1.2.3 >/dev/null || exit 1
expect_check "tag absent" tag-git "no tag v1.2.3" with_release none --tag v1.2.3
expect_fail "malformed tag" "usage:" sh "$check" --tag 1.2.3
expect_fail "unknown option" "usage:" sh "$check" --nope

# compare-assets.sh against saved `gh release view --json assets` output.
assets=$repo/tests/release/assets
expect_pass "assets match" sh "$compare" "$assets/bundle" "$assets/match.json"
expect_fail "assets without digests" "no digest: SHA256SUMS" \
  sh "$compare" "$assets/bundle" "$assets/match-without-digests.json"
expect_fail "asset missing" "missing from the release: SHA256SUMS" \
  sh "$compare" "$assets/bundle" "$assets/missing.json"
expect_fail "extra asset" "not in the bundle: stray.txt" \
  sh "$compare" "$assets/bundle" "$assets/extra.json"
expect_fail "asset size" "size differs: scuttle-mcp-installer.sh" \
  sh "$compare" "$assets/bundle" "$assets/size-mismatch.json"
expect_fail "asset digest" "digest differs: scuttle-mcp-v1.2.3-aarch64-apple-darwin.tar.gz" \
  sh "$compare" "$assets/bundle" "$assets/digest-mismatch.json"
printf 'not json\n' >"$work/bad.json"
expect_fail "assets not JSON" "cannot read" sh "$compare" "$assets/bundle" "$work/bad.json"
mkdir "$work/empty"
printf '{"assets":[]}\n' >"$work/none.json"
expect_fail "empty bundle" "no files" sh "$compare" "$work/empty" "$work/none.json"

# check-binary.sh, with `lipo` and `codesign` shimmed so any platform can run this.
cat >"$work/bin/lipo" <<'SHIM'
#!/bin/sh
echo "${SHIM_ARCHS:-arm64}"
SHIM
cat >"$work/bin/codesign" <<'SHIM'
#!/bin/sh
case $1 in
  --verify) exit "${SHIM_VERIFY:-0}" ;;
  -dv) echo "Signature=${SHIM_SIGNATURE:-adhoc}" >&2 ;;
esac
SHIM
cat >"$work/server" <<'STUB'
#!/bin/sh
# scuttle-mcp:installed-server:v1
echo "scuttle-mcp 1.2.3"
STUB
grep -v '^#' "$work/server" | sed '1i\
#!/bin/sh' >"$work/unmarked"
chmod 755 "$work/bin/lipo" "$work/bin/codesign" "$work/server" "$work/unmarked"

# with_tools SETTING ARGS...: runs check-binary.sh with one shim setting.
with_tools() {
  setting=$1
  shift
  env "$setting" PATH="$work/bin:$PATH" sh "$binary_check" "$@"
}
expect_pass "binary" with_tools SHIM_ARCHS=arm64 "$work/server" aarch64-apple-darwin 1.2.3
expect_fail "binary architecture" "architecture is x86_64, expected arm64" \
  with_tools SHIM_ARCHS=x86_64 "$work/server" aarch64-apple-darwin 1.2.3
expect_fail "universal binary" "architecture is x86_64 arm64" \
  with_tools "SHIM_ARCHS=x86_64 arm64" "$work/server" aarch64-apple-darwin 1.2.3
expect_fail "invalid signature" "signature does not verify" \
  with_tools SHIM_VERIFY=1 "$work/server" aarch64-apple-darwin 1.2.3
expect_fail "other signature" "not ad-hoc signed" \
  with_tools SHIM_SIGNATURE=size=9000 "$work/server" aarch64-apple-darwin 1.2.3
expect_fail "binary version" "--version printed" \
  with_tools SHIM_ARCHS=arm64 "$work/server" aarch64-apple-darwin 1.2.4
expect_fail "binary without the marker" "uninstall could not know it" \
  with_tools SHIM_ARCHS=arm64 "$work/unmarked" aarch64-apple-darwin 1.2.3
expect_fail "unknown target" "unsupported target" \
  with_tools SHIM_ARCHS=arm64 "$work/server" x86_64-unknown-linux-gnu 1.2.3

printf '%s cases, %s failed\n' "$cases" "$failures"
[ "$failures" -eq 0 ]
