#!/bin/sh
# Checks the GitHub settings that a release depends on. The owner runs it right before
# pushing a tag, and pushes no tag unless it passes. It only reads: every request is a
# GET through `gh api`. It needs `gh` signed in with admin access to the repository.
#
# usage: check-settings.sh [--repo OWNER/REPO]
#
# Runs every check and reports each failure as `check-settings: FAIL <check>: <why>`.
# A setting that cannot be read counts as missing.
set -u

usage() {
  echo "usage: check-settings.sh [--repo OWNER/REPO]" >&2
  exit 2
}
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd) || exit 2
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
repo=vitalis/scuttle-mcp
while [ $# -gt 0 ]; do
  case $1 in
    --repo)
      [ $# -ge 2 ] || usage
      repo=$2
      ;;
    *) usage ;;
  esac
  shift 2
done
matches "$repo" "$repo_pattern" || usage
# The repository belongs to a personal account, and that account is the owner.
owner=${repo%/*}
for tool in gh jq; do
  command -v "$tool" >/dev/null || {
    echo "check-settings: $tool is required" >&2
    exit 2
  }
done

failed=0
fail() {
  echo "check-settings: FAIL $1: $2" >&2
  failed=1
}
pass() {
  echo "check-settings: ok $1: $2"
}

# get PATH: the response of a GET request, in $response. gh's message goes to stderr.
get() {
  response=$(gh api --method GET "$1")
}
# holds JSON FILTER [JQ-ARGS...]: the filter is true for the JSON. The output is
# compared, not `jq -e`: jq 1.6 succeeds with -e when it gets no input.
holds() {
  json=$1 filter=$2
  shift 2
  [ "$(printf '%s' "$json" | jq "$@" "$filter" 2>/dev/null)" = true ]
}

# The owner's account number, which ruleset bypass lists name users by.
owner_id=
if get "users/$owner"; then
  owner_id=$(printf '%s' "$response" | jq -er '.id | numbers' 2>/dev/null) || owner_id=
fi

# 1. Published releases cannot be changed.
if ! get "repos/$repo/immutable-releases"; then
  fail immutable-releases "cannot read the setting (off, or no admin access)"
elif ! holds "$response" '.enabled == true'; then
  fail immutable-releases "release immutability is off"
else
  pass immutable-releases "on"
fi

# 2. Tags v*: only the owner creates them, and nobody moves or deletes them. A bypass
# applies to a whole ruleset, so creation, which the owner must bypass, has to be in a
# ruleset of its own, and the others in one that nobody bypasses.
rulesets='[]'
if get "repos/$repo/rulesets?includes_parents=true&per_page=100"; then
  ids=$(printf '%s' "$response" |
    jq -r '.[] | select(.target == "tag" and .enforcement == "active") | .id | numbers' 2>/dev/null) ||
    ids=
  for id in $ids; do
    if ! get "repos/$repo/rulesets/$id"; then
      fail tag-ruleset "cannot read ruleset $id"
      continue
    fi
    # Only an active tag ruleset that covers every v* tag counts.
    rulesets=$(printf '%s' "$response" | jq -c --argjson all "$rulesets" '
      if .target == "tag" and .enforcement == "active"
        and any(.conditions.ref_name.include[]?; . == "refs/tags/v*" or . == "~ALL")
        and (.conditions.ref_name.exclude == [])
      then $all + [.] else $all end') || {
      fail tag-ruleset "cannot read ruleset $id"
      rulesets='[]'
    }
  done
  if [ "$rulesets" = '[]' ]; then
    fail tag-ruleset "no active tag ruleset covers refs/tags/v* without exclusions"
  else
    for rule in deletion update non_fast_forward; do
      # shellcheck disable=SC2016 # $rule is a jq variable.
      if holds "$rulesets" 'any(.[]; .bypass_actors == [] and any(.rules[]?; .type == $rule))' \
        --arg rule "$rule"; then
        pass tag-ruleset "$rule is blocked for everyone"
      else
        fail tag-ruleset "no ruleset without bypass actors has the $rule rule"
      fi
    done
    # Repository role 5 is admin, which on a personal repository is the owner alone.
    # shellcheck disable=SC2016 # $owner is a jq variable.
    if holds "$rulesets" 'any(.[];
        any(.rules[]?; .type == "creation")
        and (.bypass_actors | type == "array" and length > 0)
        and all(.bypass_actors[];
          (.actor_type == "RepositoryRole" and .actor_id == 5)
          or (.actor_type == "User" and (.actor_id | tostring) == $owner)))' \
      --arg owner "${owner_id:-unknown}"; then
      pass tag-ruleset "creation is restricted to the owner"
    else
      fail tag-ruleset "no ruleset restricts creation with only the owner (or the admin role) bypassing"
    fi
  fi
else
  fail tag-ruleset "cannot read the rulesets"
fi

# 3. The `release` environment: the run pauses until the owner approves, and only runs
# on v* tags can use it. If it does not, nothing stops a publish.
if get "repos/$repo/environments/release"; then
  environment=$response
  # Any one reviewer can approve, so the owner must be the only one.
  # shellcheck disable=SC2016 # $owner is a jq variable.
  if holds "$environment" '
      [.protection_rules[]? | select(.type == "required_reviewers")]
      | length == 1
        and (.[0].reviewers | length == 1)
        and .[0].reviewers[0].type == "User"
        and (.[0].reviewers[0].reviewer.login | ascii_downcase) == ($owner | ascii_downcase)' \
    --arg owner "$owner"; then
    pass environment-reviewer "$owner is the only required reviewer"
  else
    fail environment-reviewer "the release environment must require the review of $owner, and nobody else"
  fi
  # With bypass allowed, an administrator can start the waiting jobs without a review.
  # The field is in GitHub's answers but not in its published API description.
  # `approve` fails the run without it too (check-approval.sh).
  if holds "$environment" '.can_admins_bypass == false'; then
    pass environment-admin-bypass "administrators cannot bypass the protection"
  else
    fail environment-admin-bypass "turn off \"allow administrators to bypass\" for the release environment (can_admins_bypass must be reported as false)"
  fi
  # The owner pushes the tag, so could not approve the run if self-review were barred.
  if holds "$environment" 'any(.protection_rules[]?;
      .type == "required_reviewers" and .prevent_self_review == true)'; then
    fail environment-self-review "\"prevent self-review\" is on: the owner could not approve"
  fi
  if ! holds "$environment" '.deployment_branch_policy
      | .custom_branch_policies == true and .protected_branches == false'; then
    fail environment-tags "deployments are not limited to selected tags"
  elif ! get "repos/$repo/environments/release/deployment-branch-policies?per_page=100"; then
    fail environment-tags "cannot read the deployment policies"
  elif ! holds "$response" '.total_count == 1 and (.branch_policies | length == 1)
      and .branch_policies[0].type == "tag" and .branch_policies[0].name == "v*"'; then
    fail environment-tags "the only deployment policy must be the tag pattern v*"
  else
    pass environment-tags "only tags v* can deploy"
  fi
else
  fail environment "cannot read the release environment (it may not exist)"
fi

# 4. Until a release is published, the variables that turn on the later publishing jobs
# are unset: the first crate is published by hand, and the registry needs the crate.
if ! get "repos/$repo/releases?per_page=100"; then
  fail publishing-variables "cannot read the releases"
elif holds "$response" 'type == "array" and any(.[]; .draft == false)'; then
  pass publishing-variables "not the first release, so they may be set"
elif ! holds "$response" 'type == "array" and all(.[]; .draft == true)'; then
  fail publishing-variables "cannot read the releases"
elif ! get "repos/$repo/actions/variables?per_page=30"; then
  fail publishing-variables "cannot read the repository variables"
elif holds "$response" '(.variables | type == "array") and .total_count == (.variables | length)
    and all(.variables[];
      .name != "CRATES_TRUSTED_PUBLISHING" and .name != "MCP_REGISTRY_ENABLED")'; then
  pass publishing-variables "unset, as the first release needs"
else
  fail publishing-variables "for the first release, CRATES_TRUSTED_PUBLISHING and MCP_REGISTRY_ENABLED must be unset (and all variables fit on one page of 30)"
fi

if [ "$failed" -ne 0 ]; then
  echo "check-settings: $repo is not ready. Do not push a release tag." >&2
  exit 1
fi
echo "check-settings: ok, $repo is ready for a release tag"
