#!/bin/sh
# Checks the structure of the workflows (workflows.jq), then shows that each check
# fails on a copy with its protection removed. Nothing here uses the network.
#
# usage: workflows.sh   (with yq and jq)
set -u

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd) || exit 1
# shellcheck source-path=SCRIPTDIR source=../../scripts/release/lib.sh
. "$repo/scripts/release/lib.sh"
checks=$repo/tests/release/workflows.jq

work=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-workflow-test.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

for name in release test; do
  yq -o=json '.' "$repo/.github/workflows/$name.yml" >"$work/$name.json" || exit 1
done
yq -o=json '.' "$repo/tests/release/pinned-jobs.yml" >"$work/pinned.json" || exit 1
# The SHA-256 of mise-v2026.11.14-linux-x64, as in that release's SHASUMS256.txt.
mise_sha256=6fa596291e9758106f761fea4f8e7fac6c3e7ff4714d5c0b9a76e16068db14f6
targets=$(printf '%s\n' "$release_targets" | tr ' ' '\n' | jq -R . | jq -sc .) || exit 1
jq -n --slurpfile release "$work/release.json" --slurpfile test "$work/test.json" \
  --slurpfile pinned "$work/pinned.json" --argjson targets "$targets" --arg mise "$mise_sha256" \
  '{release: $release[0], test: $test[0], pinned: $pinned[0], targets: $targets,
    mise: $mise}' \
  >"$work/real.json" || exit 1

cases=1
failures=0
if ! found=$(jq -r -f "$checks" "$work/real.json") || [ -n "$found" ]; then
  failures=1
  printf 'FAIL the workflows: %s\n' "${found:-the checks did not run}"
fi

# mutated CHECK MUTATION: with the jq MUTATION applied to a copy, CHECK fails.
mutated() {
  cases=$((cases + 1))
  if ! jq "$2" "$work/real.json" >"$work/mutated.json"; then
    failures=$((failures + 1))
    printf 'FAIL %s: the mutation did not apply: %s\n' "$1" "$2"
  elif cmp -s "$work/real.json" "$work/mutated.json" ||
    [ "$(jq -S . "$work/real.json")" = "$(jq -S . "$work/mutated.json")" ]; then
    failures=$((failures + 1))
    printf 'FAIL %s: the mutation changed nothing: %s\n' "$1" "$2"
  elif ! found=$(jq -r -f "$checks" "$work/mutated.json") ||
    ! printf '%s\n' "$found" | grep -qx -- "$1"; then
    failures=$((failures + 1))
    printf 'FAIL %s: not noticed: %s\n' "$1" "$2"
  fi
}

# step JOB TEXT: a jq path to the steps of a release job whose `uses` or `run` has TEXT.
step() {
  printf '(.release.jobs["%s"].steps[] | select((.uses // .run // "") | contains("%s")))' "$1" "$2"
}

mutated top-permissions '.release.permissions = {contents: "write"}'
mutated top-permissions 'del(.release.permissions)'
mutated top-permissions '.test.permissions = "write-all"'
mutated job-permissions '.release.jobs.build.permissions.contents = "write"'
mutated job-permissions '.release.jobs.plan.permissions["id-token"] = "write"'
mutated job-permissions 'del(.release.jobs.assemble.permissions)'
mutated job-permissions '.release.jobs.extra = {permissions: {contents: "write"}}'
mutated job-permissions '.test.jobs.hooks.permissions = {contents: "write"}'
mutated triggers '.release.on.pull_request_target = {}'
mutated triggers '.release.on.push.branches = ["main"]'
mutated triggers '.release.on.push.tags = ["*"]'
mutated triggers 'del(.release.on.pull_request.paths)'
mutated triggers '.release.on.workflow_dispatch = {inputs: {tag: {}}}'
mutated triggers '.test.on.pull_request_target = {}'
mutated needs-chain '.release.jobs.approve.needs = []'
mutated needs-chain '.release.jobs.attest.needs = ["plan", "draft"]'
mutated needs-chain '.release.jobs["publish-release"].needs = ["plan", "attest"]'
mutated needs-chain '.release.jobs["publish-crate"].needs -= ["verify-crate"]'
mutated needs-chain '.release.jobs["publish-registry"].needs -= ["approve"]'
mutated needs-chain '.release.jobs.build.needs = ["plan", "test"]'
mutated needs-chain '.release.jobs.draft.needs -= ["test"]'
# `build` runs beside `test`, so `draft` waits for it itself. The pinned copy changes too:
# the rule does not lean on it.
mutated tests-gate-publishing \
  '.release.jobs.draft.needs -= ["test"] | .pinned.jobs.draft.needs -= ["test"]'
# A later job cut loose from the chain, and one that runs after a failure.
for job in draft approve attest publish-release verify-crate publish-crate publish-registry; do
  mutated tests-gate-publishing ".release.jobs[\"$job\"].needs = [\"plan\"]"
done
for job in draft approve attest publish-release verify-crate publish-crate; do
  for status in '!cancelled()' 'always()' 'failure()' 'Always ()'; do
    mutated tests-gate-publishing ".release.jobs[\"$job\"].if |= \"$status && \" + ."
  done
done
mutated tests-gate-publishing \
  '.release.jobs["publish-registry"].if |= gsub("&& needs[.](approve|publish-release)[.]result == .success. "; "")'
mutated tests-gate-publishing '.release.jobs["publish-registry"].if += " || vars.FORCE == '\''true'\''"'
# A required result inside parentheses, here as one side of an `||`, requires nothing.
mutated tests-gate-publishing \
  '.release.jobs.draft.if = "!cancelled() && (needs.test.result == '\''success'\'' || true)"'
# Conditions that only look as if they require the result: the term is inside
# parentheses, or the text cannot be read for certain.
while IFS= read -r condition; do
  mutated tests-gate-publishing ".release.jobs.draft.if = $(printf '%s' "$condition" | jq -Rs .)"
done <<'CONDITIONS'
!cancelled() && (true || true && needs.test.result == 'success' && true)
!cancelled() && !(false && needs.test.result == 'success' && false)
${{ !cancelled() }} && needs.test.result == 'success' && true
!cancelled() && needs.test.result == 'success' && vars.A != '(' || vars.B != ')'
!cancelled() && needs.test.result == 'success' && (true
!cancelled() && needs.test.result == 'success' && vars.A != 'x
success() || true
CONDITIONS
mutated tests-gate-publishing '.release.jobs.extra = {permissions: {contents: "read"}}'
# A job that may run before the tests pass cannot write or sign.
mutated tests-gate-publishing '.release.jobs.test.permissions.contents = "write"'
mutated tests-gate-publishing '.release.jobs.build.permissions.contents = "write"'
mutated gate-environment 'del(.release.jobs.approve.environment)'
mutated gate-environment '.release.jobs.approve.environment = "staging"'
mutated gate-environment 'del(.release.jobs["publish-crate"].environment)'
mutated gate-approval-check "del($(step approve check-approval))"
mutated gate-approval-check "$(step approve check-approval).if = \"false\""
mutated gate-approval-check "$(step approve check-approval).run += \" || true\""
mutated no-ignored-failures "$(step approve check-approval)[\"continue-on-error\"] = true"
mutated no-ignored-failures '.release.jobs.approve["continue-on-error"] = true'
for job in draft approve attest publish-release verify-crate publish-crate publish-registry; do
  mutated tag-guards "del(.release.jobs[\"$job\"].if)"
  mutated tag-guards ".release.jobs[\"$job\"].if += \" || github.event_name == 'pull_request'\""
done
mutated tag-guards '.release.jobs["publish-registry"].if |= sub("&& needs.approve.result == .success."; "")'
mutated release-caches "$(step build mise-action).with.cache = true"
mutated release-caches "del($(step publish-crate mise-action).with.cache)"
mutated release-caches \
  '.release.jobs.build.steps += [{uses: "Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0"}]'
mutated test-caches-in-release \
  'del(.test.jobs.hooks.steps[] | select((.uses // "") | startswith("j178/")).with.cache)'
mutated test-caches-in-release '(.test.jobs.test.steps[] | select((.uses // "") | startswith("jdx/"))).with.cache = true'
mutated test-caches-in-release 'del(.test.jobs.test.steps[] | select((.uses // "") | startswith("Swatinem/")).if)'
mutated test-caches-in-release \
  '.test.jobs.hooks.steps += [{uses: "actions/cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0"}]'
mutated test-caches-in-release 'del(.release.jobs.test.with)'
mutated pinned-actions "$(step attest actions/attest).uses = \"actions/attest@v4\""
mutated pinned-actions '(.test.jobs.hooks.steps[] | select((.uses // "") | startswith("j178/"))).uses = "j178/prek-action@main"'
mutated checkout-credentials "$(step build actions/checkout).with[\"persist-credentials\"] = true"
for job in draft approve publish-release publish-crate publish-registry; do
  mutated mise-pinned-by-hash "del($(step "$job" mise-action).with.sha256)"
done
mutated no-build-with-credentials "$(step publish-crate 'cargo publish').run = \"cargo publish --locked\""
mutated no-build-with-credentials '.release.jobs.attest.steps += [{run: "cargo build --release"}]'
mutated no-build-with-credentials '.release.jobs["publish-crate"].steps += [{run: "cargo test"}]'
mutated crate-verified-without-credentials "del($(step verify-crate 'cargo package'))"
mutated crate-verified-without-credentials \
  "$(step verify-crate 'cargo package').env = {CARGO_REGISTRY_TOKEN: \"x\"}"
mutated crate-verified-without-credentials "$(step publish-crate actions/checkout).with.ref = \"main\""
mutated targets-agree \
  '.release.jobs.build.strategy.matrix.include += [{target: "x86_64-unknown-linux-gnu"}]'
mutated artifacts-by-name "$(step assemble download-artifact).with = {pattern: \"dist-*\", path: \"dist\", \"merge-multiple\": true}"
mutated artifacts-by-name "del($(step publish-release download-artifact).with.name)"
mutated publish-never-cancelled '.release.concurrency["cancel-in-progress"] = true'
# The pinned values cannot lose a job, or drift from the workflow.
mutated pinned-jobs 'del(.pinned.jobs.draft)'
mutated pinned-jobs '.pinned.jobs.approve.steps |= reverse'
mutated tooling-tests-in-ci 'del(.test.jobs["release-tooling"])'
# Every check of the test job runs, on each platform, in its own suite.
mutated runners 'del(.test.jobs.test.strategy.matrix.include[1])'
mutated runners '.test.jobs.test.strategy.matrix.include[3].suite = "debug"'
for run in 'cargo fmt' 'cargo clippy' 'cargo deny' 'cargo build' 'run --locked --run-ignored' 'run --release'; do
  mutated test-suites "del(.test.jobs.test.steps[] | select((.run // \"\") | contains(\"$run\")))"
  mutated test-suites "(.test.jobs.test.steps[] | select((.run // \"\") | contains(\"$run\"))).if = \"false\""
  mutated test-suites "(.test.jobs.test.steps[] | select((.run // \"\") | contains(\"$run\")))[\"continue-on-error\"] = true"
done
mutated test-suites '(.test.jobs.test.steps[] | select(.run == "cargo nextest run --locked")).if = "matrix.suite == '"'"'nightly'"'"'"'
mutated test-suites '.test.jobs.test.if = "false"'
mutated test-suites '.test.jobs.test["continue-on-error"] = true'
mutated test-suites 'del(.test.jobs.test.steps[] | select(.run == "cargo nextest run --locked"))'
# Nothing else turns a check into something that does nothing, or skips the job.
mutated test-suites '.test.jobs.test.needs = ["hooks"]'
mutated test-suites '.test.jobs.test.env = {PATH: "/nowhere"}'
mutated test-suites '.test.jobs.test["working-directory"] = "docs"'
for key in 'shell: "true {0}"' 'env: {CARGO: "true"}' '"working-directory": "docs"'; do
  mutated test-suites "(.test.jobs.test.steps[] | select(.run == \"cargo nextest run --locked\")) += {$key}"
done
# Both suites need the pinned browser, or their tests could find another one.
for name in 'Install headless Chromium' 'Check that headless Chromium starts'; do
  browser="(.test.jobs.test.steps[] | select(.name == \"$name\"))"
  mutated test-suites "del($browser)"
  mutated test-suites "$browser.if = \"matrix.suite == 'debug'\""
  mutated test-suites "${browser}[\"continue-on-error\"] = true"
  mutated test-suites "$browser.shell = \"true {0}\""
  mutated test-suites "${browser}[\"working-directory\"] = \"docs\""
done

# edit JOB MATCH OP TEXT: the YAML on stdin with TEXT put after, before or in place of
# the first line holding MATCH, within that job, or anywhere if JOB is empty. With OP
# `end`, TEXT goes after the last line of the job. Fails if there was no such place.
edit() {
  JOB=$1 MATCH=$2 OP=$3 TEXT=$4 awk '
    BEGIN { job = ENVIRON["JOB"]; match_ = ENVIRON["MATCH"]; op = ENVIRON["OP"]
            text = ENVIRON["TEXT"]; inside = (job == "") }
    /^  [A-Za-z0-9_-]+:$/ && job != "" {
      if (inside && op == "end" && !done) { print text; done = 1 }
      inside = ($0 == "  " job ":")
    }
    inside && !done && op != "end" && index($0, match_) {
      done = 1
      if (op == "before") { print text; print }
      else if (op == "after") { print; print text }
      else print text
      next
    }
    { print }
    END {
      if (inside && op == "end" && !done) { print text; done = 1 }
      exit !done
    }
  '
}

# yaml_mutated CHECK WORKFLOW JOB MATCH OP TEXT: the same as `mutated`, but with the
# text of that workflow file edited, as a change to the repository would be.
yaml_mutated() {
  cases=$((cases + 1))
  if ! edit "$3" "$4" "$5" "$6" <"$repo/.github/workflows/$2.yml" >"$work/mutated.yml" ||
    ! yq -o=json '.' "$work/mutated.yml" >"$work/mutated-workflow.json" ||
    ! jq --arg name "$2" --slurpfile workflow "$work/mutated-workflow.json" \
      '.[$name] = $workflow[0]' "$work/real.json" >"$work/mutated.json"; then
    failures=$((failures + 1))
    printf 'FAIL %s: the edit did not apply: %s %s %s\n' "$1" "$2" "$3" "$6"
  elif [ "$(jq -S . "$work/real.json")" = "$(jq -S . "$work/mutated.json")" ]; then
    failures=$((failures + 1))
    printf 'FAIL %s: the edit changed nothing: %s %s %s\n' "$1" "$2" "$3" "$6"
  elif ! found=$(jq -r -f "$checks" "$work/mutated.json") ||
    ! printf '%s\n' "$found" | grep -qx -- "$1"; then
    failures=$((failures + 1))
    printf 'FAIL %s: not noticed (checks that failed: %s): %s %s: %s\n' \
      "$1" "$(printf '%s' "${found:-none}" | tr '\n' ' ')" "$2" "$3" "$6"
  fi
}

# Nothing publishes before the approval.
# The variables are for the workflow's shell, so stay unexpanded.
# shellcheck disable=SC2016
{
yaml_mutated pinned-jobs release draft '' end '      - run: gh release edit "$GITHUB_REF_NAME" --draft=false
        env:
          GH_TOKEN: ${{ github.token }}'
yaml_mutated pinned-jobs release draft '' end \
  '      - run: sh scripts/release/publish-release.sh "$GITHUB_REF_NAME" "$RUNNER_TEMP/bundle" bundle'
yaml_mutated pinned-jobs release draft 'run: sh scripts/release/sync-draft.sh' replace \
  '        run: sh scripts/release/sync-draft.sh "$GITHUB_REF_NAME" "$RUNNER_TEMP/bundle" CHANGELOG.md && gh release edit "$GITHUB_REF_NAME" --draft=false'
}

yaml_mutated tests-gate-publishing release draft 'needs: [plan, test, assemble, installer-e2e]' \
  replace '    needs: [plan, assemble, installer-e2e]'

# The approval check cannot be switched off from beside it.
yaml_mutated pinned-jobs release approve 'run: sh scripts/release/check-approval.sh' after \
  '        shell: "true {0}"'
yaml_mutated workflow-defaults release '' '    shell: bash' replace '    shell: "true {0}"'
yaml_mutated pinned-jobs release approve '    steps:' before '    defaults:
      run:
        shell: "true {0}"'
yaml_mutated workflow-defaults release plan '    steps:' before '    defaults:
      run:
        shell: "true {0}"'
yaml_mutated workflow-defaults test '' 'env:' before 'defaults:
  run:
    shell: "true {0}"'
yaml_mutated pinned-jobs release approve "name: Require the owner's approval" before \
  "      - run: 'echo \"exit 0\" >scripts/release/check-approval.sh'"
yaml_mutated pinned-jobs release approve 'persist-credentials: false' after '          ref: main'
yaml_mutated pinned-jobs release publish-release 'persist-credentials: false' after \
  '          ref: main'
yaml_mutated pinned-jobs release draft 'persist-credentials: false' after '          ref: main'
yaml_mutated pinned-jobs release approve 'run: sh scripts/release/check-approval.sh' after \
  '        working-directory: /tmp'
yaml_mutated pinned-jobs release approve 'GH_TOKEN: ' after '          BASH_ENV: ./env.sh'
yaml_mutated workflow-environment release '' '  CARGO_TERM_COLOR: always' after \
  '  BASH_ENV: ./env.sh'
yaml_mutated workflow-environment release '' 'permissions: {}' after 'run-name: other'

# Nothing is compiled, and no project command runs, where there is a credential.
for job in attest publish-crate publish-registry; do
  for command in 'cargo +stable build' 'mise run build' make; do
    yaml_mutated pinned-jobs release "$job" '' end "      - run: $command"
  done
done
yaml_mutated pinned-jobs release verify-crate '' end '      - run: make'
yaml_mutated pinned-jobs release verify-crate '    steps:' before '    container: example/image'
yaml_mutated pinned-jobs release publish-release '    steps:' before '    outputs:
      other: x'

# Only GitHub's runners, and no secrets for the called tests.
yaml_mutated runners release publish-crate 'runs-on: ubuntu-24.04' replace \
  '    runs-on: self-hosted'
yaml_mutated runners release plan 'runs-on: ubuntu-24.04' replace '    runs-on: self-hosted'
yaml_mutated runners release assemble 'runs-on: ubuntu-24.04' replace \
  '    runs-on: [self-hosted, linux]'
yaml_mutated runners release build 'runner: macos-26' replace '            runner: self-hosted'
yaml_mutated runners release installer-e2e 'os: [macos-26, ubuntu-24.04]' replace \
  '        os: [macos-26, self-hosted]'
yaml_mutated runners test hooks 'runs-on: ubuntu-24.04' replace '    runs-on: self-hosted'
yaml_mutated runners test test '- os: ubuntu-24.04' replace '          - os: self-hosted'
yaml_mutated runners test release-tooling 'runs-on: macos-26' replace '    runs-on: self-hosted'
yaml_mutated no-secrets-passed release test '' end '    secrets: inherit'

# Every check has been seen to fail.
sed -n 's/^ *then "\([a-z-]*\)" else empty end),*$/\1/p' "$checks" | sort >"$work/checks"
sed -n 's/^ *\(yaml_\)\{0,1\}mutated \([a-z-]*\).*/\2/p' "$0" | sort -u >"$work/shown"
cases=$((cases + 1))
unshown=$(comm -23 "$work/checks" "$work/shown")
if [ -n "$unshown" ] || [ ! -s "$work/checks" ]; then
  failures=$((failures + 1))
  printf 'FAIL no mutation shows these checks failing: %s\n' "${unshown:-no checks found}"
fi

printf '%s cases, %s failed\n' "$cases" "$failures"
[ "$failures" -eq 0 ]
