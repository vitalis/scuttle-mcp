# shellcheck shell=sh
# Sourced by the release scripts.

# sha256 FILE: prints the hex digest. macOS has `shasum`, Linux has `sha256sum`.
sha256() {
  if command -v sha256sum >/dev/null; then
    set -- "$(sha256sum <"$1")"
  else
    set -- "$(shasum -a 256 <"$1")"
  fi
  set -- "${1%% *}"
  [ "${#1}" -eq 64 ] && printf '%s\n' "$1"
}

# matches VALUE REGEX: the whole value, which must be one line, matches.
matches() {
  case $1 in *"
"*) return 1 ;; esac
  printf '%s\n' "$1" | grep -qxE -- "$2"
}

# The targets a release has an archive for. The build matrix of release.yml lists the
# same ones.
release_targets='aarch64-apple-darwin'

# release_archives VERSION: the names of those archives, one to a line.
release_archives() {
  for target in $release_targets; do
    printf 'scuttle-mcp-v%s-%s.tar.gz\n' "$1" "$target"
  done
}

# release_files VERSION: the names of every file of a release, one to a line.
release_files() {
  release_archives "$1"
  printf '%s\n' scuttle-mcp-installer.sh SHA256SUMS
}

# listed NAME NAMES...: NAME is one of NAMES.
listed() {
  wanted=$1
  shift
  for candidate in "$@"; do
    [ "$candidate" != "$wanted" ] || return 0
  done
  return 1
}

# only_files DIR REQUIRED [OPTIONAL]: DIR holds a regular file for each REQUIRED name,
# and nothing, hidden or not, that neither list names. Each list is one argument, its
# names separated by white space. Every difference is reported.
only_files() {
  differing=0
  for entry in $2; do
    if [ ! -f "$1/$entry" ] || [ -L "$1/$entry" ]; then
      echo "missing file: $entry" >&2
      differing=1
    fi
  done
  for found in "$1"/* "$1"/.[!.]* "$1"/..?*; do
    [ -e "$found" ] || [ -L "$found" ] || continue
    # shellcheck disable=SC2086 # The lists are split into names.
    if ! listed "${found##*/}" $2 ${3:-}; then
      echo "unexpected file: ${found##*/}" >&2
      differing=1
    fi
  done
  return "$differing"
}

# changelog_section VERSION FILE: the lines of that version's section, without its
# heading.
changelog_section() {
  awk -v heading="## $1" '
    /^## / { inside = ($0 == heading || index($0, heading " ") == 1); next }
    inside
  ' "$2"
}

# shellcheck disable=SC2034 # The patterns are used by the scripts that source this.
{
  version_pattern='[0-9]+\.[0-9]+\.[0-9]+'
  target_pattern='[a-z0-9_]+(-[a-z0-9_]+)+'
  repo_pattern='[A-Za-z0-9._-]+/[A-Za-z0-9._-]+'
}
