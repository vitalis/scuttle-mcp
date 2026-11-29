#!/bin/sh
# Checks that everything naming the release version agrees.
#
# usage: check-version.sh [--root DIR] [--tag vX.Y.Z] [--allow-published]
#
# Runs every check and reports each failure as `check-version: FAIL <check>: <why>`.
# With --tag it also checks the tag itself, which needs Git, `origin/main` and `gh`.
# --allow-published accepts a published release: the workflow passes it only for a run
# that publishes the later channels of that release and leaves the release alone.
set -u

usage() {
  echo "usage: check-version.sh [--root DIR] [--tag vX.Y.Z] [--allow-published]" >&2
  exit 2
}

scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd) || exit 2
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
root=$scripts/../..
tag=
allow_published=
while [ $# -gt 0 ]; do
  case $1 in
    --allow-published)
      allow_published=yes
      shift
      continue
      ;;
    --root)
      [ $# -ge 2 ] || usage
      root=$2
      ;;
    --tag)
      [ $# -ge 2 ] || usage
      tag=$2
      matches "$tag" "v$version_pattern" || usage
      ;;
    *) usage ;;
  esac
  shift 2
done
for tool in cargo jq; do
  command -v "$tool" >/dev/null || {
    echo "check-version: $tool is required" >&2
    exit 2
  }
done

failed=0
fail() {
  echo "check-version: FAIL $1: $2" >&2
  failed=1
}

# 1. The package version, which the tag must name.
if ! metadata=$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml") ||
  ! version=$(printf '%s' "$metadata" |
    jq -er '.packages[] | select(.name == "scuttle-mcp") | .version'); then
  fail version-tag "cannot read the scuttle-mcp package version in $root/Cargo.toml"
  exit 1
fi
if [ -n "$tag" ] && [ "$tag" != "v$version" ]; then
  fail version-tag "tag $tag does not match package version $version"
fi
version_re=$(printf '%s' "$version" | sed 's/\./\\./g')

# 2. server.json.
name=
if json=$(jq -c . "$root/server.json") && [ -n "$json" ]; then
  # query FILTER: one line for each result.
  query() { printf '%s' "$json" | jq -r "$1" 2>/dev/null; }
  server_version=$(query '.version')
  [ "$server_version" = "$version" ] ||
    fail server-json ".version is $server_version, expected $version"
  cargo_versions=$(query '.packages[] | select(.registryType == "cargo") | .version')
  [ "$cargo_versions" = "$version" ] ||
    fail server-json "cargo package version is ${cargo_versions:-missing}, expected $version"
  identifiers=$(query '.packages[].identifier' | sort -u)
  [ "$identifiers" = scuttle-mcp ] ||
    fail server-json "package identifier is ${identifiers:-missing}, expected scuttle-mcp"
  name=$(query '.name // empty')
  [ -n "$name" ] || fail server-json ".name is missing"
else
  fail server-json "cannot read $root/server.json"
fi

# The README as a reader sees it: without HTML comments, which crates.io removes.
visible() {
  awk '{
    line = $0; out = ""
    while (line != "") {
      if (comment) {
        end = index(line, "-->")
        if (!end) break
        line = substr(line, end + 3); comment = 0
      } else {
        start = index(line, "<!--")
        if (!start) { out = out line; break }
        out = out substr(line, 1, start - 1)
        line = substr(line, start + 4); comment = 1
      }
    }
    print out
  }' "$1"
}
# From `### Quickstart` to the next `### ` heading.
quickstart() {
  awk '/^### / { inside = ($0 ~ /^### Quickstart[ \t]*$/) } inside'
}

readme=
if [ -f "$root/README.md" ]; then
  readme=$(visible "$root/README.md")
fi

# 3. The line the MCP Registry looks for in the crate's README.
if [ -n "$name" ]; then
  name_re=$(printf '%s' "$name" | sed 's/\./\\./g')
  line_re="mcp-name: $name_re([^A-Za-z0-9._/-]|\$)"
  if printf '%s\n' "$readme" | quickstart | grep -qE -- "$line_re"; then
    fail mcp-name "\"mcp-name: $name\" is inside Quickstart"
  elif ! printf '%s\n' "$readme" | grep -qE -- "$line_re"; then
    fail mcp-name "README.md has no visible line \"mcp-name: $name\""
  fi
fi

# 4. The install command, and every versioned or unversioned download URL.
url="https://github\\.com/vitalis/scuttle-mcp/releases/download/v$version_re/scuttle-mcp-installer\\.sh"
printf '%s\n' "$readme" | quickstart |
  grep -qE -- "curl .*${url}[[:space:]]*\\|[[:space:]]*sh([[:space:]]|\$)" ||
  fail install-url "README.md Quickstart has no one-line install command for v$version"
for file in README.md docs/install.md; do
  if [ ! -f "$root/$file" ]; then
    fail install-url "$file is missing"
    continue
  fi
  others=$(grep -oE "releases/download/v[^][/[:space:]\"'\`()<>]*" "$root/$file" |
    sort -u | grep -vxF "releases/download/v$version")
  while IFS= read -r found; do
    [ -z "$found" ] || fail install-url "$file: $found does not name v$version"
  done <<EOF_URLS
$others
EOF_URLS
  if grep -qF 'releases/latest' "$root/$file"; then
    fail install-url "$file: uses releases/latest"
  fi
done

# 5. The release notes.
grep -qE "^## $version_re([[:space:]]|\$)" "$root/CHANGELOG.md" 2>/dev/null ||
  fail changelog "CHANGELOG.md has no \"## $version\" section"
notes=$(changelog_section "$version" "$root/CHANGELOG.md" 2>/dev/null) || notes=
# A release page resolves a relative link against its own address, so it breaks there.
relative=$(printf '%s\n' "$notes" | grep -oE '\]\([^)]*\)|^\[[^]]*\]:[[:space:]]+[^[:space:]]+' |
  sed -e 's/^](//' -e 's/)$//' -e 's/^\[[^]]*\]:[[:space:]]*//' |
  grep -vE '^(https?://|mailto:|#)')
while IFS= read -r found; do
  [ -z "$found" ] || fail changelog "CHANGELOG.md: the notes of $version have a relative link: $found"
done <<EOF_LINKS
$relative
EOF_LINKS

# 6. Every other place that names the version: the commands that verify a download, the
# names of the archives, and the links to the release and to files at the tag.
# references TEXT: each such reference in TEXT, one to a line, ending with the version.
references() {
  printf '%s\n' "$1" | grep -oE \
    -e 'gh release verify(-asset)? +v[0-9][0-9A-Za-z._-]*' \
    -e '--source-ref[ =]+refs/tags/[0-9A-Za-z._-]+' \
    -e 'github\.com/vitalis/scuttle-mcp/(releases/tag|blob)/[0-9A-Za-z._-]+'
  # An archive's name ends with its target, which is removed to leave the version.
  printf '%s\n' "$1" | grep -oE 'scuttle-mcp-v[0-9][0-9A-Za-z.-]*-(aarch64|x86_64)-' |
    sed -E 's/-(aarch64|x86_64)-$//; s/^scuttle-mcp-/archive /'
}
for file in README.md docs/install.md CHANGELOG.md; do
  case $file in
    CHANGELOG.md) text=$notes ;;
    *) text=$(cat "$root/$file" 2>/dev/null) || text= ;;
  esac
  while IFS= read -r found; do
    [ -n "$found" ] || continue
    named=${found##*[ =/]}
    # A full stop that ends a sentence is not part of the version.
    [ "${named%.}" = "v$version" ] ||
      fail version-refs "$file: \"$found\" does not name v$version"
  done <<EOF_REFERENCES
$(references "$text")
EOF_REFERENCES
done

# 7. The tag. A published release must never be built again.
if [ -n "$tag" ]; then
  if ! commit=$(git -C "$root" rev-parse -q --verify "refs/tags/$tag^{commit}"); then
    fail tag-git "there is no tag $tag"
  elif ! git -C "$root" merge-base --is-ancestor "$commit" refs/remotes/origin/main; then
    fail tag-git "the commit of $tag is not an ancestor of origin/main"
  fi
  # Any error stops the release: release-state.sh says what it can tell.
  if ! state=$(cd "$root" && sh "$scripts/release-state.sh" "$tag"); then
    fail tag-git "cannot tell whether release $tag is published"
  elif [ "$state" = published ] && [ -z "$allow_published" ]; then
    fail tag-git "release $tag is already published"
  fi
fi

[ "$failed" -eq 0 ] || exit 1
echo "check-version: ok, version $version"
