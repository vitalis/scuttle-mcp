#!/bin/sh
# Tests what the documents tell people to run. The tag commands of docs/releasing.md are
# taken from it and run with a `git` and an `sh` that only record what they are asked,
# so nothing is tagged, pushed or sent anywhere.
set -u

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd) || exit 1
runbook=$repo/docs/releasing.md

work=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-docs-test.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cases=0
failures=0
check() {
  cases=$((cases + 1))
}
report() {
  failures=$((failures + 1))
  printf 'FAIL %s\n' "$1"
}

# block HEADING: the first sh block under that heading of the runbook.
block() {
  awk -v heading="$1" '
    /^#+ / { found = ($0 == heading) }
    found && !done && inside && /^```$/ { done = 1; inside = 0 }
    found && !done && inside { print }
    found && !done && /^```sh$/ { inside = 1 }
  ' "$runbook"
}

mkdir "$work/bin"
cat >"$work/bin/record" <<'SHIM'
#!/bin/sh
# Records the command, and fails the one that holds $FAIL.
line="${0##*/} $*"
echo "$line" >>"$LOG"
case $line in
  *"${FAIL:-nothing fails}"*) exit 1 ;;
esac
SHIM
chmod 755 "$work/bin/record"
ln -s record "$work/bin/git"
ln -s record "$work/bin/sh"

block '### 3. Tag' | sed 's/vX\.Y\.Z/v1.2.3/g' >"$work/tag.sh"
# paste FAIL: runs the block as a shell runs pasted lines, going on after a failure.
paste() {
  : >"$work/log"
  env -i PATH="$work/bin:/usr/bin:/bin" LOG="$work/log" FAIL="$1" /bin/sh "$work/tag.sh" \
    >/dev/null 2>&1
}

check
paste ''
[ "$(tail -n 1 "$work/log")" = "git push origin v1.2.3" ] ||
  report "tag block: with nothing failing, the push is not the last command"
# Each of these has to come before the push, and its failure has to prevent it.
for step in check-settings.sh 'git switch main' 'git pull --ff-only' 'git tag v1.2.3' \
  'check-version.sh --tag v1.2.3'; do
  check
  paste "$step"
  if ! grep -qF -- "$step" "$work/log"; then
    report "tag block: does not run: $step"
  elif grep -q '^git push' "$work/log"; then
    report "tag block: pushes after a failed: $step"
  fi
done

# The backquotes are Markdown's, so they stay unexpanded.
# shellcheck disable=SC2016
upload='`cargo publish --locked --no-verify`' compiling='`cargo publish --locked`'

# The crate: everything is compiled before there is a token, and the upload compiles
# nothing.
publishing=$(sed -n '/^## First crates.io publish/,/^## MCP Registry/p' "$runbook")
check
publishes=$(printf '%s\n' "$publishing" | grep -F 'Run `' | grep -F 'cargo publish --')
case $publishes in
  *"$upload"*) ;;
  *) report "first publish: the upload is not cargo publish --locked --no-verify" ;;
esac
check
if grep -qF -- "$compiling" "$runbook"; then
  report "runbook: a cargo publish that compiles"
fi
check
checked=$(printf '%s\n' "$publishing" | grep -nF 'mise run release:check' | head -n 1 | cut -d: -f1)
token=$(printf '%s\n' "$publishing" | grep -nF 'Create a crates.io token' | head -n 1 | cut -d: -f1)
[ -n "$checked" ] && [ -n "$token" ] && [ "$checked" -lt "$token" ] ||
  report "first publish: the build is not checked before the token exists"

# Until the owner has published the crate, anyone could take its name, so nothing that
# users read sends them to it. The runbook is for the owner, who publishes it, and
# server.json has to name the package it will list. Remove this after the first publish,
# with the section it keeps out.

# user_files: every file users read, as far as it is here: before the release-prep
# commit, CHANGELOG.md and docs/install.md are not.
user_files() {
  for file in "$repo/README.md" "$repo/CHANGELOG.md" "$repo"/docs/*.md \
    "$repo/scripts/install.sh.in"; do
    [ ! -f "$file" ] || [ "$file" = "$runbook" ] || printf '%s\n' "${file#"$repo"/}"
  done
}

# The name as it ends a word. crates.io treats `-` and `_` alike.
name='scuttle[-_]mcp'
end='([^a-z0-9_-]|$)'
# A Cargo command that takes the crate by name. The name after a `/`, as in a
# repository's URL, is not it.
command="cargo[- ]([^\`&|;]* )?(install|binstall|add|info) ([^\`&|;]*[ =\"'])?$name(@[^ \`\"']*)?([ \`\"'.,:;)<&|]|$)"
# Its pages and badges.
pages="(crates\\.io|lib\\.rs|docs\\.rs)/((api/v1/)?crates?/)?$name$end"
badges="(shields\\.io/(crates|docsrs)/([^ )\"]*/)?|badge\\.fury\\.io/rs/)$name$end"
# A line of Cargo.toml that depends on it.
dependency="^[[:space:]]*${name}[[:space:]]*=[[:space:]]*[\"{]"

# names_crate FILE: FILE sends its reader to the crate. Lines that end in `\` are joined.
names_crate() {
  awk '/\\$/ { sub(/\\$/, " "); held = held $0; next } { print held $0; held = "" }
    END { if (held != "") print held }' "$1" |
    grep -qiE -e "$command" -e "$pages" -e "$badges" -e "$dependency"
}

# The guard itself: each of these lines is refused, and each of those passes. `\n` stands
# for a line break.
while IFS= read -r sample; do
  check
  printf '%b\n' "$sample" >"$work/sample.md"
  names_crate "$work/sample.md" || report "the crate guard passes: $sample"
done <<'REFUSED'
cargo install scuttle-mcp
cargo install --locked scuttle-mcp
Run `cargo install scuttle-mcp`.
cargo +1.100.1 install --locked scuttle-mcp
cargo +stable install scuttle-mcp@0.1.0 --locked
cargo install --version 0.1.0 "scuttle-mcp"
cargo --locked install scuttle-mcp && scuttle-mcp -v
cargo install --locked \\\n    scuttle-mcp
cargo binstall scuttle-mcp
cargo-binstall -y scuttle-mcp
cargo add scuttle-mcp
cargo +nightly add scuttle_mcp --features x
cargo info scuttle-mcp
scuttle-mcp = "0.1"
[crate](https://crates.io/crates/scuttle-mcp)
https://crates.io/api/v1/crates/scuttle-mcp/0.1.0/download
https://lib.rs/crates/scuttle-mcp
[![Crates.io](https://img.shields.io/crates/v/scuttle-mcp.svg)](#)
![Downloads](https://img.shields.io/crates/d/scuttle-mcp?color=blue)
![docs](https://img.shields.io/docsrs/scuttle-mcp)
https://docs.rs/scuttle-mcp
[![docs.rs](https://docs.rs/scuttle-mcp/badge.svg)](#)
https://docs.rs/crate/scuttle_mcp/latest
https://badge.fury.io/rs/scuttle-mcp.svg
HTTPS://Crates.IO/crates/Scuttle-MCP
REFUSED
while IFS= read -r sample; do
  check
  printf '%b\n' "$sample" >"$work/sample.md"
  ! names_crate "$work/sample.md" || report "the crate guard refuses: $sample"
done <<'ALLOWED'
cargo build --release --locked
cargo install --locked --path .
cd scuttle-mcp && cargo install --locked --path .
cargo install --git https://github.com/vitalis/scuttle-mcp --locked
cargo install cargo-nextest
cargo add scuttle-mcp-other
Build with `cargo build`, then `claude mcp add scuttle -- /path/to/scuttle-mcp`
git clone https://github.com/vitalis/scuttle-mcp.git
MCP Registry name: mcp-name: io.github.vitalis/scuttle-mcp
https://github.com/vitalis/scuttle-mcp/releases/tag/v0.1.0
https://docs.rs/scraper and https://crates.io/crates/scraper
MARKER='scuttle-mcp:installed-server:v1'
ALLOWED

# Every document is looked at, new ones included.
check
guarded=$(user_files)
for file in "$repo/README.md" "$repo"/docs/*.md "$repo/scripts/install.sh.in"; do
  name=${file#"$repo"/}
  [ "$name" = docs/releasing.md ] || printf '%s\n' "$guarded" | grep -qxF -- "$name" ||
    report "the crate guard does not look at $name"
done
for file in $guarded; do
  check
  ! names_crate "$repo/$file" || report "$file sends readers to the crate before it is published"
done

# The MCP Registry lists the crate, so server.json names it.
check
jq -e '[.packages[] | select(.registryType == "cargo" and .identifier == "scuttle-mcp")]
  | length == 1' "$repo/server.json" >/dev/null || report "server.json does not name the crate"

printf '%s cases, %s failed\n' "$cases" "$failures"
[ "$failures" -eq 0 ]
