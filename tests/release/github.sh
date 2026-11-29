#!/bin/sh
# Tests the release scripts that talk to GitHub, crates.io and the MCP Registry. `gh` and
# `curl` are fakes that answer from files, so nothing here uses the network. The fake
# `gh` keeps a release in a directory and logs every call.
set -u

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd) || exit 1
scripts=$repo/scripts/release
created=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-github-test.XXXXXX") || exit 1
work=$(CDPATH='' cd -- "$created" && pwd -P) || exit 1
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cases=0
failures=0
sha=1111111111111111111111111111111111111111
report() {
  failures=$((failures + 1))
  printf 'FAIL %s: %s\n' "$label" "$1"
  sed 's/^/    /' "$work/output"
}
run() {
  cases=$((cases + 1))
  PATH="$work/bin:$PATH" GH_FAKE="$work/gh" PUBLISH_RETRY_SECONDS=0 \
    GITHUB_REPOSITORY=vitalis/scuttle-mcp GITHUB_SHA=$sha GITHUB_RUN_ID=99 \
    GITHUB_REPOSITORY_OWNER_ID=42 "$@" >"$work/output" 2>&1
  status=$?
}
# ok LABEL TEXT COMMAND...: succeeds and says TEXT. no LABEL TEXT COMMAND...: fails.
ok() {
  label=$1 text=$2
  shift 2
  run "$@"
  if [ "$status" -ne 0 ]; then
    report "exit $status, expected 0"
  elif ! grep -qF -- "$text" "$work/output"; then
    report "succeeded without saying: $text"
  fi
}
no() {
  label=$1 text=$2
  shift 2
  run "$@"
  if [ "$status" -eq 0 ]; then
    report "passed, expected a failure"
  elif ! grep -qF -- "$text" "$work/output"; then
    report "failed without saying: $text"
  fi
}

mkdir "$work/bin"
cat >"$work/bin/gh" <<'SHIM'
#!/bin/sh
# State in $GH_FAKE: api/ holds the answers of GET requests; release/ is the release,
# with `state` (draft or published) and assets/.
echo "$*" >>"$GH_FAKE/log"
release=$GH_FAKE/release
case "$1 ${2:-}" in
  "api "*)
    # Anything but a plain GET is refused, and recorded.
    if [ $# -ne 4 ] || [ "$2 $3" != "--method GET" ]; then
      echo "fake gh: not a read-only request: $*" >&2
      echo "$*" >>"$GH_FAKE/writes"
      exit 64
    fi
    file=$GH_FAKE/api/$(printf '%s' "${4%%\?*}" | tr / _)
    [ -f "$file" ] || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    cat "$file"
    ;;
  "release view")
    [ ! -e "$GH_FAKE/view-fails" ] || { echo "HTTP 401: Bad credentials" >&2; exit 1; }
    [ -f "$release/state" ] || { echo "release not found" >&2; exit 1; }
    case "$*" in
      *isDraft*) if [ "$(cat "$release/state")" = draft ]; then echo true; else echo false; fi ;;
      *.assets\[\].name*) ls "$release/assets" ;;
      *)
        for file in "$release/assets"/*; do
          [ -f "$file" ] || continue
          jq -n --arg n "${file##*/}" --argjson s "$(wc -c <"$file")" \
            --arg d "sha256:$(shasum -a 256 <"$file" | cut -d' ' -f1)" \
            --argjson none "$([ -e "$GH_FAKE/no-digests" ] && echo true || echo false)" \
            '{name: $n, size: $s, digest: (if $none then null else $d end)}'
        done | jq -s '{assets: .}'
        ;;
    esac
    ;;
  "release create")
    case "$*" in *--draft*--verify-tag*) ;; *) exit 64 ;; esac
    mkdir -p "$release/assets"
    echo draft >"$release/state"
    while [ $# -gt 1 ]; do
      [ "$1" != --notes-file ] || cp "$2" "$GH_FAKE/notes"
      shift
    done
    ;;
  "release edit")
    case "$*" in
      *--draft=false*)
        echo published >"$release/state"
        # Someone changes a file between the last look at the draft and publication.
        [ ! -e "$GH_FAKE/changes-on-publish" ] || echo swapped >"$release/assets/SHA256SUMS"
        ;;
    esac
    ;;
  "release upload") cp "$4" "$release/assets/" ;;
  "release delete-asset") rm "$release/assets/$4" ;;
  "release download")
    mkdir -p "$5" && cp "$release/assets"/* "$5/"
    ;;
  "release verify") [ "$(cat "$release/state")" = published ] && [ ! -e "$GH_FAKE/verify-fails" ] ;;
  "release verify-asset") cmp -s "$4" "$release/assets/${4##*/}" ;;
  "attestation verify")
    [ ! -e "$GH_FAKE/attestation-fails" ] || exit 1
    ;;
  *) exit 64 ;;
esac
SHIM
cat >"$work/bin/curl" <<'SHIM'
#!/bin/sh
# Writes SHIM_BODY to the -o file and prints SHIM_STATUS, as -w '%{http_code}' would.
[ "${SHIM_STATUS:-}" != unreachable ] || exit 6
echo "$*" >>"$GH_FAKE/curl.log"
while [ $# -gt 1 ]; do
  [ "$1" != -o ] || printf '%s\n' "${SHIM_BODY:-}" >"$2"
  shift
done
printf '%s' "${SHIM_STATUS:?}"
SHIM
chmod 755 "$work/bin/gh" "$work/bin/curl"

# check-settings.sh. `settings` writes the answers of a repository set up as designed.
settings() {
  rm -rf "$work/gh"
  mkdir -p "$work/gh/api"
  api users_vitalis '{"login":"vitalis","id":42}'
  api repos_vitalis_scuttle-mcp_immutable-releases '{"enabled":true,"enforced_by_owner":false}'
  api repos_vitalis_scuttle-mcp_rulesets \
    '[{"id":1,"target":"tag","enforcement":"active"},{"id":2,"target":"tag","enforcement":"active"},{"id":3,"target":"branch","enforcement":"active"}]'
  api repos_vitalis_scuttle-mcp_rulesets_1 '{"id":1,"target":"tag","enforcement":"active","bypass_actors":[],"conditions":{"ref_name":{"include":["refs/tags/v*"],"exclude":[]}},"rules":[{"type":"deletion"},{"type":"update"},{"type":"non_fast_forward"}]}'
  api repos_vitalis_scuttle-mcp_rulesets_2 '{"id":2,"target":"tag","enforcement":"active","bypass_actors":[{"actor_type":"RepositoryRole","actor_id":5,"bypass_mode":"always"}],"conditions":{"ref_name":{"include":["refs/tags/v*"],"exclude":[]}},"rules":[{"type":"creation"}]}'
  api repos_vitalis_scuttle-mcp_environments_release '{"name":"release","protection_rules":[{"type":"required_reviewers","prevent_self_review":false,"reviewers":[{"type":"User","reviewer":{"login":"vitalis","id":42}}]},{"type":"branch_policy"}],"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true},"can_admins_bypass":false}'
  api repos_vitalis_scuttle-mcp_environments_release_deployment-branch-policies \
    '{"total_count":1,"branch_policies":[{"name":"v*","type":"tag"}]}'
  api repos_vitalis_scuttle-mcp_releases '[]'
  api repos_vitalis_scuttle-mcp_actions_variables '{"total_count":0,"variables":[]}'
}
api() { printf '%s\n' "$2" >"$work/gh/api/$1"; }
# change NAME JQ-FILTER: edits one answer.
change() {
  jq -c "$2" "$work/gh/api/$1" >"$work/changed" && mv "$work/changed" "$work/gh/api/$1"
}
# broken LABEL CHECK ANSWER FILTER: with that one change (or the answer removed, if
# the filter is `-`) the script fails and names CHECK.
broken() {
  settings
  if [ "$4" = - ]; then rm "$work/gh/api/$3"; else change "$3" "$4"; fi
  no "settings: $1" "FAIL $2:" sh "$scripts/check-settings.sh"
}

settings
ok "settings: all made" "ready for a release tag" sh "$scripts/check-settings.sh"
[ ! -e "$work/gh/writes" ] || report "made a request that is not a GET"
if grep -qv '^api --method GET ' "$work/gh/log"; then report "ran something other than a GET"; fi

p=repos_vitalis_scuttle-mcp
e=${p}_environments_release
broken "immutability off" immutable-releases ${p}_immutable-releases '.enabled = false'
broken "immutability unreadable" immutable-releases ${p}_immutable-releases -
broken "no rulesets" tag-ruleset ${p}_rulesets '[]'
broken "rulesets unreadable" tag-ruleset ${p}_rulesets -
broken "one ruleset unreadable" tag-ruleset ${p}_rulesets_1 -
broken "ruleset disabled" tag-ruleset ${p}_rulesets_1 '.enforcement = "evaluate"'
broken "ruleset for branches" tag-ruleset ${p}_rulesets_1 '.target = "branch"'
broken "ruleset for other tags" tag-ruleset ${p}_rulesets_1 '.conditions.ref_name.include = ["refs/tags/x*"]'
broken "ruleset with an exclusion" tag-ruleset ${p}_rulesets_1 '.conditions.ref_name.exclude = ["refs/tags/v9*"]'
for rule in deletion update non_fast_forward; do
  broken "no $rule rule" tag-ruleset ${p}_rulesets_1 ".rules |= map(select(.type != \"$rule\"))"
done
broken "deletion can be bypassed" tag-ruleset ${p}_rulesets_1 '.bypass_actors = [{"actor_type":"RepositoryRole","actor_id":5}]'
broken "bypass actors hidden" tag-ruleset ${p}_rulesets_1 'del(.bypass_actors)'
broken "no creation rule" tag-ruleset ${p}_rulesets_2 '.rules = []'
broken "creation with no bypass" tag-ruleset ${p}_rulesets_2 '.bypass_actors = []'
broken "writers create tags" tag-ruleset ${p}_rulesets_2 '.bypass_actors += [{"actor_type":"RepositoryRole","actor_id":4}]'
broken "another user creates tags" tag-ruleset ${p}_rulesets_2 '.bypass_actors = [{"actor_type":"User","actor_id":43}]'
broken "no environment" environment $e -
broken "no reviewer" environment-reviewer $e '.protection_rules |= map(select(.type != "required_reviewers"))'
broken "empty reviewers" environment-reviewer $e '.protection_rules[0].reviewers = []'
broken "another reviewer" environment-reviewer $e '.protection_rules[0].reviewers[0].reviewer.login = "someone"'
broken "a second reviewer" environment-reviewer $e '.protection_rules[0].reviewers += [{"type":"User","reviewer":{"login":"someone"}}]'
broken "self-review barred" environment-self-review $e '.protection_rules[0].prevent_self_review = true'
broken "any ref deploys" environment-tags $e '.deployment_branch_policy = null'
broken "protected branches deploy" environment-tags $e '.deployment_branch_policy = {"protected_branches":true,"custom_branch_policies":false}'
broken "policies unreadable" environment-tags ${e}_deployment-branch-policies -
broken "no policy" environment-tags ${e}_deployment-branch-policies '{"total_count":0,"branch_policies":[]}'
broken "a branch policy" environment-tags ${e}_deployment-branch-policies '.branch_policies[0].type = "branch"'
broken "an extra policy" environment-tags ${e}_deployment-branch-policies '.total_count = 2 | .branch_policies += [{"name":"main","type":"branch"}]'
broken "a wider pattern" environment-tags ${e}_deployment-branch-policies '.branch_policies[0].name = "*"'
broken "administrators bypass" environment-admin-bypass $e '. + {can_admins_bypass: true}'
broken "variables unreadable" publishing-variables ${p}_actions_variables -
broken "releases unreadable" publishing-variables ${p}_releases -
for name in CRATES_TRUSTED_PUBLISHING MCP_REGISTRY_ENABLED; do
  broken "$name set for the first release" publishing-variables ${p}_actions_variables \
    ". = {total_count: 1, variables: [{name: \"$name\", value: \"false\"}]}"
done
broken "variables not all listed" publishing-variables ${p}_actions_variables '.total_count = 31'
settings
api ${p}_releases '[{"tag_name":"v0.2.0","draft":true}]'
api ${p}_actions_variables '{"total_count":1,"variables":[{"name":"MCP_REGISTRY_ENABLED","value":"true"}]}'
broken_draft_only() { no "settings: only a draft is still the first release" \
  "FAIL publishing-variables:" sh "$scripts/check-settings.sh"; }
broken_draft_only
api ${p}_releases '[{"tag_name":"v0.1.0","draft":false}]'
ok "settings: variables are allowed after a release" "ready for a release tag" \
  sh "$scripts/check-settings.sh"
settings
change $e '. + {can_admins_bypass: false}'
ok "settings: administrators cannot bypass" "ok environment-admin-bypass" sh "$scripts/check-settings.sh"
# A setting that is not reported counts as missing.
broken "admin bypass not reported" environment-admin-bypass $e 'del(.can_admins_bypass)'
broken "admin bypass null" environment-admin-bypass $e '.can_admins_bypass = null'

# jq 1.6 exits 0 from `-e` when there is no input, so an empty answer must not pass.
old_jq=$work/old-jq
mkdir "$old_jq"
cat >"$old_jq/jq" <<SHIM
#!/bin/sh
# The real jq is the next one on PATH.
PATH=\${PATH#"$old_jq:"}
case "\$1" in
  -e*)
    input=\$(mktemp "$work/jq.XXXXXX")
    cat >"\$input"
    for last; do :; done
    [ ! -f "\$last" ] || cat "\$last" >"\$input"
    [ -s "\$input" ] || exit 0
    [ -f "\$last" ] && exec jq "\$@"
    exec jq "\$@" <"\$input"
    ;;
esac
exec jq "\$@"
SHIM
chmod 755 "$old_jq/jq"
for answer in immutable-releases:immutable-releases \
  environments_release_deployment-branch-policies:environment-tags; do
  settings
  : >"$work/gh/api/${p}_${answer%:*}"
  no "settings: empty ${answer%:*} answer, old jq" "FAIL ${answer#*:}:" \
    env "PATH=$old_jq:$work/bin:$PATH" sh "$scripts/check-settings.sh"
done
settings
: >"$work/gh/api/$e"
no "settings: empty environment answer, old jq" "FAIL environment-reviewer:" \
  env "PATH=$old_jq:$work/bin:$PATH" sh "$scripts/check-settings.sh"

# check-approval.sh: the run goes on only after the owner approved it, and only while
# the environment would still make a job wait for the owner. The history is the run's,
# not the attempt's, so an old approval alone proves nothing about this attempt.
approvals=repos_vitalis_scuttle-mcp_actions_runs_99_approvals
by_owner='{"state":"approved","environments":[{"name":"release"}],"user":{"login":"vitalis","id":42}}'
cat >"$work/bin/gate" <<SHIM
#!/bin/sh
exec sh "$scripts/check-approval.sh" release
SHIM
chmod 755 "$work/bin/gate"
settings
api $approvals "[$by_owner]"
ok "approval by the owner" "approved by the owner" "$work/bin/gate"
api $approvals "[{\"state\":\"rejected\",\"environments\":[{\"name\":\"release\"}],\"user\":{\"id\":42}},$by_owner]"
ok "approval after an earlier rejection" "approved by the owner" "$work/bin/gate"
while IFS='|' read -r label answer; do
  api $approvals "$answer"
  no "approval: $label" "no approval by the owner" "$work/bin/gate"
done <<'CASES'
none, as with an unprotected environment|[]
rejected only|[{"state":"rejected","environments":[{"name":"release"}],"user":{"id":42}}]
pending only|[{"state":"pending","environments":[{"name":"release"}],"user":{"id":42}}]
another user|[{"state":"approved","environments":[{"name":"release"}],"user":{"id":43}}]
another environment|[{"state":"approved","environments":[{"name":"staging"}],"user":{"id":42}}]
no user|[{"state":"approved","environments":[{"name":"release"}]}]
not a list|{"message":"Not Found"}
not JSON|oops
CASES
: >"$work/gh/api/$approvals"
no "approval: empty answer" "no approval by the owner" "$work/bin/gate"
no "approval: empty answer, old jq" "no approval by the owner" \
  env "PATH=$old_jq:$work/bin:$PATH" sh "$scripts/check-approval.sh" release
rm "$work/gh/api/$approvals"
no "approval: unreadable" "cannot read the approvals" "$work/bin/gate"
no "approval: no owner number" "GITHUB_REPOSITORY_OWNER_ID" \
  env GITHUB_REPOSITORY_OWNER_ID= sh "$scripts/check-approval.sh" release
# unprotected LABEL TEXT FILTER: with the owner's approval in the history, as from an
# earlier attempt, and that change to the environment (`-`: it cannot be read).
unprotected() {
  settings
  api $approvals "[$by_owner]"
  if [ "$3" = - ]; then rm "$work/gh/api/$e"; else change $e "$3"; fi
  no "approval: $1" "$2" "$work/bin/gate"
}
reviewer="does not now require the owner's review"
bypass="does not report that administrators cannot bypass"
unprotected "protection removed" "$reviewer" '.protection_rules = []'
unprotected "only a branch rule left" "$reviewer" '.protection_rules |= map(select(.type != "required_reviewers"))'
unprotected "no rules reported" "$reviewer" 'del(.protection_rules)'
unprotected "no reviewers" "$reviewer" '.protection_rules[0].reviewers = []'
unprotected "another reviewer" "$reviewer" '.protection_rules[0].reviewers[0].reviewer.id = 43'
unprotected "a second reviewer" "$reviewer" \
  '.protection_rules[0].reviewers += [{"type":"User","reviewer":{"login":"someone","id":43}}]'
unprotected "a team with the owner's number" "$reviewer" '.protection_rules[0].reviewers[0].type = "Team"'
unprotected "a reviewer without a number" "$reviewer" 'del(.protection_rules[0].reviewers[0].reviewer.id)'
unprotected "administrators bypass" "$bypass" '.can_admins_bypass = true'
unprotected "admin bypass not reported" "$bypass" 'del(.can_admins_bypass)'
unprotected "admin bypass as text" "$bypass" '.can_admins_bypass = "false"'
unprotected "environment unreadable" "cannot read the environment" -
settings
api $approvals "[$by_owner]"
for answer in '' oops '[]' '{"message":"Not Found"}'; do
  printf '%s' "$answer" >"$work/gh/api/$e"
  no "approval: environment answer '$answer'" "environment release" "$work/bin/gate"
done
: >"$work/gh/api/$e"
no "approval: empty environment answer, old jq" "environment release" \
  env "PATH=$old_jq:$work/bin:$PATH" sh "$scripts/check-approval.sh" release
settings
api $approvals "[]"
no "approval: protected now, never approved" "no approval by the owner" "$work/bin/gate"
[ ! -e "$work/gh/writes" ] || report "made a request that is not a GET"

settings
change ${p}_rulesets_2 '.bypass_actors = [{"actor_type":"User","actor_id":42}]'
ok "settings: the owner bypasses by name" "ready for a release tag" sh "$scripts/check-settings.sh"
rm -rf "$work/gh/api"
no "settings: nothing readable" "Do not push a release tag" sh "$scripts/check-settings.sh"
[ ! -e "$work/gh/writes" ] || report "made a request that is not a GET"
no "settings: bad repository" "usage:" sh "$scripts/check-settings.sh" --repo 'a/b/../c'

# The draft and the publication, in order, as the workflow would run them.
bundle=$work/bundle
archive=scuttle-mcp-v1.2.3-aarch64-apple-darwin.tar.gz
# make_bundle DIR: the files of a release, with true checksums.
make_bundle() {
  mkdir -p "$1"
  for file in "$archive" scuttle-mcp-installer.sh; do echo "$file" >"$1/$file"; done
  (cd "$1" && shasum -a 256 "$archive" scuttle-mcp-installer.sh >SHA256SUMS)
}
make_bundle "$bundle"
cp "$bundle/SHA256SUMS" "$work/sums"
# tag_at SHA [TYPE]: what GitHub says the tag points to.
tag_at() {
  mkdir -p "$work/gh/api"
  api repos_vitalis_scuttle-mcp_git_ref_tags_v1.2.3 \
    "{\"ref\":\"refs/tags/v1.2.3\",\"object\":{\"type\":\"${2:-commit}\",\"sha\":\"$1\"}}"
}
printf '# Changelog\n\n## 1.2.3\n\nThe notes.\n\n## 1.2.2\n\nOld notes.\n' >"$work/CHANGELOG.md"
rm -rf "$work/gh"
mkdir "$work/gh"
tag_at $sha
cat >"$work/bin/draft" <<SHIM
#!/bin/sh
exec sh "$scripts/sync-draft.sh" v1.2.3 "$bundle" "$work/CHANGELOG.md"
SHIM
cat >"$work/bin/publish" <<SHIM
#!/bin/sh
exec sh "$scripts/publish-release.sh" v1.2.3 "$bundle" "\$1"
SHIM
chmod 755 "$work/bin/draft" "$work/bin/publish"
assets=$work/gh/release/assets

no "publish with no release" "state none" "$work/bin/publish" bundle
ok "draft created" "3 files match" "$work/bin/draft"
if ! grep -qx 'The notes.' "$work/gh/notes" || grep -q 'Old notes' "$work/gh/notes"; then
  report "wrong release notes"
fi
echo stale >"$assets/SHA256SUMS"
rm "$assets/scuttle-mcp-installer.sh"
echo stray >"$assets/stray.txt"
ok "draft synced" "3 files match" "$work/bin/draft"
[ ! -e "$assets/stray.txt" ] || report "kept a stray file"
[ "$(grep -c '^release create' "$work/gh/log")" = 1 ] || report "created a second release"
echo changed >"$assets/SHA256SUMS"
no "a changed draft is not published" "not published" "$work/bin/publish" bundle
[ "$(cat "$work/gh/release/state")" = draft ] || report "published it"
ok "draft synced again" "3 files match" "$work/bin/draft"

# unpublished LABEL TEXT: publishing fails with TEXT and leaves the draft a draft.
unpublished() {
  : >"$work/gh/log"
  no "$1" "$2" "$work/bin/publish" bundle
  [ "$(cat "$work/gh/release/state")" = draft ] || report "published it"
  if grep -q '^release edit' "$work/gh/log"; then report "edited the release"; fi
}
tag_at 2222222222222222222222222222222222222222
unpublished "the tag was moved" "points to 2222222222222222222222222222222222222222"
rm "$work/gh/api/repos_vitalis_scuttle-mcp_git_ref_tags_v1.2.3"
unpublished "the tag cannot be read" "cannot read the tag"
tag_at 3333333333333333333333333333333333333333 tag
api repos_vitalis_scuttle-mcp_git_tags_3333333333333333333333333333333333333333 \
  '{"object":{"type":"commit","sha":"2222222222222222222222222222222222222222"}}'
unpublished "an annotated tag on another commit" "points to 2222"
touch "$work/gh/no-digests"
tag_at $sha
unpublished "GitHub reports no digests" "no digest"
rm "$work/gh/no-digests"
cp "$bundle/SHA256SUMS" "$assets/stray.txt"
cp "$bundle/SHA256SUMS" "$bundle/stray.txt"
unpublished "an extra file in the bundle and the draft" "unexpected file: stray.txt"
rm "$assets/stray.txt" "$bundle/stray.txt"

touch "$work/gh/changes-on-publish"
no "a file changed while publishing" "changed while it was published" "$work/bin/publish" bundle
rm "$work/gh/changes-on-publish"
cp "$work/sums" "$assets/SHA256SUMS"
echo draft >"$work/gh/release/state"

# An annotated tag on the right commit is the right tag.
tag_at 3333333333333333333333333333333333333333 tag
api repos_vitalis_scuttle-mcp_git_tags_3333333333333333333333333333333333333333 \
  "{\"object\":{\"type\":\"commit\",\"sha\":\"$sha\"}}"
touch "$work/gh/verify-fails"
no "verify fails after publishing" "gh release verify failed" "$work/bin/publish" bundle
rm "$work/gh/verify-fails"
tag_at $sha
: >"$work/gh/log"
ok "published, run again" "3 files verify" "$work/bin/publish" bundle
if grep -qE '^release (create|edit|upload|delete)' "$work/gh/log"; then report "changed a published release"; fi
: >"$work/gh/log"
no "a published release is not synced" "never changed" "$work/bin/draft"
if grep -qE '^release (create|edit|upload|delete)' "$work/gh/log"; then report "changed a published release"; fi
echo rebuilt >"$bundle/SHA256SUMS"
: >"$work/gh/log"
no "rebuilt files are not mixed in" "Never mix them" "$work/bin/publish" bundle
ok "already published before this run" "3 files verify" "$work/bin/publish" existing
if grep -qE '^release (create|edit|upload|delete)' "$work/gh/log"; then report "changed a published release"; fi
cmp -s "$assets/SHA256SUMS" "$work/sums" || report "replaced a published file"
flags="--repo vitalis/scuttle-mcp --signer-workflow vitalis/scuttle-mcp/.github/workflows/release.yml --source-ref refs/tags/v1.2.3 --source-digest $sha --deny-self-hosted-runners"
for file in "$archive" scuttle-mcp-installer.sh; do
  grep -qE "^attestation verify [^ ]*/$file $flags\$" "$work/gh/log" ||
    report "no attestation check of $file"
done

# What is published must be the whole release and nothing else, with its provenance.
touch "$work/gh/attestation-fails"
no "existing: no provenance" "gh attestation verify failed" "$work/bin/publish" existing
rm "$work/gh/attestation-fails"
echo stray >"$assets/stray.txt"
no "existing: an extra file" "unexpected file: stray.txt" "$work/bin/publish" existing
rm "$assets/stray.txt"
mv "$assets/$archive" "$work/kept"
no "existing: no archive" "missing file: $archive" "$work/bin/publish" existing
mv "$work/kept" "$assets/$archive"
mv "$assets/scuttle-mcp-installer.sh" "$work/kept"
no "existing: no installer" "missing file: scuttle-mcp-installer.sh" "$work/bin/publish" existing
mv "$work/kept" "$assets/scuttle-mcp-installer.sh"
echo swapped >"$assets/$archive"
no "existing: checksums do not match" "does not match SHA256SUMS" "$work/bin/publish" existing
echo "$archive" >"$assets/$archive"
sed -n 1p "$work/sums" >"$assets/SHA256SUMS"
no "existing: a file not in SHA256SUMS" "SHA256SUMS does not list" "$work/bin/publish" existing
cp "$work/sums" "$assets/SHA256SUMS"
tag_at 2222222222222222222222222222222222222222
no "existing: the run is not on the tagged commit" "points to 2222" "$work/bin/publish" existing
tag_at $sha
echo draft >"$work/gh/release/state"
no "existing mode never publishes a draft" "cannot publish" "$work/bin/publish" existing
[ "$(cat "$work/gh/release/state")" = draft ] || report "published it"
rm -rf "$work/gh/release"
printf '## 9.9.9\n\nOther.\n' >"$work/CHANGELOG.md"
no "no notes" "no notes for 1.2.3" "$work/bin/draft"

# An error from GitHub is never taken for "no release".
rm -rf "$work/gh"
mkdir "$work/gh"
printf '## 1.2.3\n\nThe notes.\n' >"$work/CHANGELOG.md"
ok "state: none" "none" sh "$scripts/release-state.sh" v1.2.3
touch "$work/gh/view-fails"
no "state: gh error" "cannot read the release" sh "$scripts/release-state.sh" v1.2.3
no "draft on a gh error" "cannot read the release" "$work/bin/draft"
if grep -qE '^release (create|edit|upload|delete)' "$work/gh/log"; then report "wrote after an error"; fi
rm "$work/gh/view-fails"

# already-published.sh.
ask=$scripts/already-published.sh
ok "crate absent" "no" env SHIM_STATUS=404 sh "$ask" crate scuttle-mcp 1.2.3
grep -qF 'https://index.crates.io/sc/ut/scuttle-mcp' "$work/gh/curl.log" || report "wrong index URL"
ok "crate version there" "yes" env SHIM_STATUS=200 'SHIM_BODY={"vers":"1.2.3"}' sh "$ask" crate scuttle-mcp 1.2.3
ok "other crate version" "no" env SHIM_STATUS=200 'SHIM_BODY={"vers":"1.2.30"}' sh "$ask" crate scuttle-mcp 1.2.3
no "crates.io error" "answered 500" env SHIM_STATUS=500 sh "$ask" crate scuttle-mcp 1.2.3
no "crates.io unreachable" "cannot reach" env SHIM_STATUS=unreachable sh "$ask" crate scuttle-mcp 1.2.3
no "broken index" "cannot read the index" env SHIM_STATUS=200 SHIM_BODY=oops sh "$ask" crate scuttle-mcp 1.2.3
ok "registry entry absent" "no" env SHIM_STATUS=404 sh "$ask" registry io.github.vitalis/scuttle-mcp 1.2.3
grep -qF '/v0.1/servers/io.github.vitalis%2Fscuttle-mcp/versions/1.2.3' "$work/gh/curl.log" || report "wrong registry URL"
ok "registry entry there" "yes" env SHIM_STATUS=200 \
  'SHIM_BODY={"server":{"name":"io.github.vitalis/scuttle-mcp","version":"1.2.3"}}' \
  sh "$ask" registry io.github.vitalis/scuttle-mcp 1.2.3
no "other registry answer" "unexpected answer" env SHIM_STATUS=200 'SHIM_BODY={}' \
  sh "$ask" registry io.github.vitalis/scuttle-mcp 1.2.3
no "no registry answer, old jq" "unexpected answer" env SHIM_STATUS=200 SHIM_BODY= \
  "PATH=$old_jq:$work/bin:$PATH" sh "$ask" registry io.github.vitalis/scuttle-mcp 1.2.3

printf '%s cases, %s failed\n' "$cases" "$failures"
[ "$failures" -eq 0 ]
