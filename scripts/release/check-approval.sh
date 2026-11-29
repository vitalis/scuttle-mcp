#!/bin/sh
# Fails unless the repository owner approved this run for ENVIRONMENT, and the
# environment would still make a job wait for the owner. The pause comes from the
# settings of the environment, and GitHub makes a missing environment without any
# protection, so a job in it that runs proves nothing. Two things are therefore read:
#
# 1. The run's review history has an approval by the owner. The history belongs to the
#    run, not to one attempt of it, as far as the API shows: it has no attempt number.
#    An approval given in an earlier attempt therefore counts, and this alone would pass
#    an attempt that never paused.
# 2. The environment, as it is now, has the owner as its only required reviewer, and
#    says that administrators cannot bypass that. An attempt can then not have run past
#    a protection that was removed before it.
#
# Anything else, an unreadable or empty answer or a missing field included, is a
# failure. Neither shows what the settings were when this job started: settings that
# were off then and are back by the time of this check are not seen.
#
# Read-only. The token needs `actions: read`, which GitHub's permission list names for
# both requests.
#
# usage: check-approval.sh ENVIRONMENT
# with `gh`, jq, GITHUB_REPOSITORY, GITHUB_RUN_ID and GITHUB_REPOSITORY_OWNER_ID.
set -eu

[ $# -eq 1 ] || {
  echo "usage: check-approval.sh ENVIRONMENT" >&2
  exit 2
}
environment=$1
scripts=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
. "$scripts/lib.sh"
die() {
  echo "check-approval: $1" >&2
  exit 1
}
matches "${GITHUB_REPOSITORY:-}" "$repo_pattern" || die "GITHUB_REPOSITORY is not set"
matches "${GITHUB_RUN_ID:-}" '[0-9]+' || die "GITHUB_RUN_ID is not set"
matches "${GITHUB_REPOSITORY_OWNER_ID:-}" '[0-9]+' || die "GITHUB_REPOSITORY_OWNER_ID is not set"

matches "$environment" '[A-Za-z0-9_-]+' || die "bad environment name"

# holds JSON FILTER: the filter is true for the JSON. The output, not the exit status,
# is asked for: jq 1.6 succeeds on no input.
holds() {
  [ "$(printf '%s' "$1" | jq --arg name "$environment" \
    --arg owner "$GITHUB_REPOSITORY_OWNER_ID" "$2")" = true ]
}

history=$(gh api --method GET "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/approvals") ||
  die "cannot read the approvals of this run"
stop="Nothing may be published: see docs/releasing.md"
# shellcheck disable=SC2016 # $name and $owner are jq variables.
holds "$history" 'type == "array" and any(.[];
    .state == "approved" and (.user.id | tostring) == $owner
    and any(.environments[]?; .name == $name))' ||
  die "this run has no approval by the owner for the environment $environment. Is it \
missing or unprotected? $stop"

settings=$(gh api --method GET "repos/$GITHUB_REPOSITORY/environments/$environment") ||
  die "cannot read the environment $environment. $stop"
# shellcheck disable=SC2016 # $owner is a jq variable.
holds "$settings" '[.protection_rules[]? | select(.type == "required_reviewers")]
    | length == 1
      and (.[0].reviewers | length == 1)
      and .[0].reviewers[0].type == "User"
      and (.[0].reviewers[0].reviewer.id | tostring) == $owner' ||
  die "the environment $environment does not now require the owner's review, and only \
the owner's, so this attempt may not have waited for it. $stop"
holds "$settings" '.can_admins_bypass == false' ||
  die "the environment $environment does not report that administrators cannot bypass \
its protection. $stop"
echo "check-approval: this run was approved by the owner for $environment, which still \
requires that review"
