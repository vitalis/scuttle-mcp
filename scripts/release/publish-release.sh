#!/bin/sh
# Turns the draft release of a tag into the published release, then verifies it. It
# never replaces a file, and does nothing unless the tag still points to the commit of
# this run. It can be run again after any failure:
#
# - draft: the bundle's archives and installer must have this workflow's attestation for
#   this tag and commit, and the draft's files must be exactly the bundle's; then it is
#   published, compared with the bundle again, and verified.
# - published: verified only. With `bundle`, its files must also be exactly the
#   bundle's, so a release made from other builds fails, and they must have the same
#   attestation.
# - published, with `existing` (the release was already published when this run began,
#   so the bundle is a new build): the published files are downloaded. They must be
#   exactly the files of a release, match SHA256SUMS, belong to the release and have
#   this workflow's attestation for this tag and commit.
#
# Exit status 3: the release's files could not be read from GitHub, so nothing is known
# about whether they differ.
#
# usage: publish-release.sh vX.Y.Z BUNDLE-DIR bundle|existing
# with GITHUB_REPOSITORY and GITHUB_SHA, which Actions sets.
set -eu

usage() {
  echo "usage: publish-release.sh vX.Y.Z BUNDLE-DIR bundle|existing" >&2
  exit 2
}
[ $# -eq 3 ] || usage
tag=$1 bundle=$2 mode=$3
case $mode in
  bundle | existing) ;;
  *) usage ;;
esac
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "publish-release: $1" >&2
  exit 1
}
matches "$tag" "v$version_pattern" || die "bad tag: $tag"
matches "${GITHUB_REPOSITORY:-}" "$repo_pattern" || die "GITHUB_REPOSITORY is not set"
repository=$GITHUB_REPOSITORY
version=${tag#v}
files_of_release=$(release_files "$version")
if [ "$mode" = bundle ]; then
  only_files "$bundle" "$files_of_release" || die "the bundle is not a whole release"
fi

check_tag() {
  sh "$scripts/check-tag.sh" "$tag" || die "not publishing from a tag that is not this run's"
}

work=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-mcp-publish.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# retry COMMAND...: GitHub may take a moment to attest a release it has just published,
# or to show an attestation that was just made. Five tries, then it fails.
retry() {
  attempt=1
  until "$@"; do
    [ "$attempt" -lt 5 ] || return 1
    attempt=$((attempt + 1))
    sleep "${PUBLISH_RETRY_SECONDS:-15}"
  done
}

# unread MESSAGE: the release's files could not be read. Ends the script.
unread() {
  echo "publish-release: $1" >&2
  exit 3
}

# compare MESSAGE: the files of the release are the bundle's; it fails if they differ. If
# they cannot be read, it ends the script with MESSAGE, so that no caller reports a
# difference. Each step of the read is checked here: callers put this left of `||`,
# where `set -e` is off. The output of jq is compared, as jq 1.6 succeeds with -e on no
# input.
compare() {
  gh release view "$tag" --json assets >"$work/assets.json" || unread "$1"
  [ "$(jq '.assets | type == "array"' "$work/assets.json")" = true ] || unread "$1"
  sh "$scripts/compare-assets.sh" "$bundle" "$work/assets.json"
}

# check_published DIR: what DIR holds, downloaded from the release, is a whole release
# whose SHA256SUMS lists each other file with its true hash.
check_published() {
  only_files "$1" "$files_of_release" || die "the published release is not a whole release"
  others="$(release_archives "$version") scuttle-mcp-installer.sh"
  count=0
  for name in $others; do
    count=$((count + 1))
    want=$(awk -v name="$name" 'NF == 2 && $2 == name { print $1 }' "$1/SHA256SUMS")
    [ -n "$want" ] || die "SHA256SUMS does not list $name"
    [ "$want" = "$(sha256 "$1/$name")" ] || die "$name does not match SHA256SUMS"
  done
  [ "$(wc -l <"$1/SHA256SUMS" | tr -d ' ')" = "$count" ] ||
    die "SHA256SUMS lists more than the files of the release"
}

# attested FILE: this repository's release workflow built it, at this tag and commit.
attested() {
  gh attestation verify "$1" --repo "$repository" \
    --signer-workflow "$repository/.github/workflows/release.yml" \
    --source-ref "refs/tags/$tag" --source-digest "$GITHUB_SHA" --deny-self-hosted-runners
}

# check_provenance DIR: the archives and the installer in DIR are attested. SHA256SUMS
# itself has no attestation: its lines are the attested subjects.
check_provenance() {
  for name in $(release_archives "$version") scuttle-mcp-installer.sh; do
    retry attested "$1/$name" ||
      die "gh attestation verify failed for $name: see docs/releasing.md"
  done
}

state=$(sh "$scripts/release-state.sh" "$tag")
case $state/$mode in
  draft/bundle)
    # Publication cannot be undone, so bad provenance has to stop it. This can wait for
    # GitHub, so it comes before the last looks at the draft and the tag.
    check_provenance "$bundle"
    # The draft could have changed while it waited for approval.
    compare "cannot read the files of the draft: not published" ||
      die "the draft differs from this run's bundle: not published"
    # Last, so that as little time as possible passes before publishing.
    check_tag
    gh release edit "$tag" --draft=false
    # A change between the comparison and publication can only be detected.
    compare "cannot read the files of the release just published, so they were not compared again: see docs/releasing.md" ||
      die "the release changed while it was published: see docs/releasing.md"
    files=$bundle
    ;;
  published/bundle)
    check_tag
    compare "cannot read the files of the published release: see docs/releasing.md" ||
      die "the published release differs from this run's bundle. Never mix them: see docs/releasing.md"
    files=$bundle
    ;;
  published/existing)
    check_tag
    files=$work/published
    gh release download "$tag" --dir "$files"
    check_published "$files"
    ;;
  *) die "release $tag is in state $state, which this run cannot publish" ;;
esac

retry gh release verify "$tag" || die "gh release verify failed: see docs/releasing.md"
count=0
for file in "$files"/*; do
  [ -f "$file" ] || continue
  retry gh release verify-asset "$tag" "$file" ||
    die "gh release verify-asset failed for ${file##*/}: see docs/releasing.md"
  count=$((count + 1))
done
[ "$count" -gt 0 ] || die "no files to verify"
# A draft's bundle was checked before it was published.
[ "$state" != published ] || check_provenance "$files"
echo "publish-release: $tag is published and $count files verify"
