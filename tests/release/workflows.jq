# Structural checks of the workflows. The input is {release, test, pinned, targets, mise}:
# the two workflows and pinned-jobs.yml as JSON, the release targets of
# scripts/release/lib.sh and the SHA-256 that pins the mise binary. The output names each
# check that fails, once. They read the two workflow files only: not the scripts, tasks or
# actions that a step runs, nor any setting on GitHub.
#
# The expected values below are the design. A change to a workflow that these checks
# reject needs the same change here, made on purpose.

def squeeze: gsub("\\s+"; " ") | sub("^ "; "") | sub(" $"; "");
def list: if type == "array" then . elif . == null then [] else [.] end;
def jobs($workflow): $workflow.jobs | to_entries[] | .key as $id | .value + {id: $id};
def steps($workflow): jobs($workflow) | .id as $job | (.steps // [])[] | . + {job: $job};
def action: .uses // "" | split("@")[0];
# Jobs that can change something outside the run.
def privileged:
  (.environment != null)
  or ((.permissions // {}) | if type == "object" then any(.[]; . == "write") else true end);
# The terms that an `if` joins with `&&` outside all parentheses, or none if it cannot be
# read for certain: with `${{`, a quoted string of more than letters, digits and `_./-`, an
# unpaired quote or parenthesis, or an `||` outside all parentheses. So no parenthesis or
# operator is ever part of a string, and nothing inside parentheses is a term.
def required_terms:
  if contains("${{")
    or any(scan("'[^']*'"); test("^'[A-Za-z0-9_./-]*'$") | not)
    or (gsub("'[^']*'"; "") | contains("'"))
  then []
  else until(test("\\([^()]*\\)") | not; gsub("\\([^()]*\\)"; "@"))
    | if test("[()]|\\|\\|") then [] else split(" && ") end
  end;
# Whether the release job $id, other than `test`, can run only after `test` passed.
# Without a status function in its `if`, GitHub skips a job unless what it needs
# succeeded, so one gated need is enough. With one, such as `!cancelled()`, the job can run
# after a failure: a term of its `if` must then require the result of a gated need.
def gated($jobs; $id):
  def go($id; $seen):
    $id == "test"
    or (($seen | index($id) | not)
      and (($jobs[$id].if // "" | squeeze) as $if
        | ($jobs[$id].needs | list) as $needed
        | if $if | test("(success|failure|always|cancelled) ?\\("; "i") | not
          then any($needed[]; go(.; $seen + [$id]))
          else ($if | required_terms) as $terms
            | any($needed[];
                . as $need
                | any($terms[]; . == "needs.\($need).result == 'success'")
                  and go($need; $seen + [$id]))
          end));
  go($id; []);

"github.event_name != 'pull_request' && github.ref_type == 'tag' && startsWith(github.ref, 'refs/tags/v')"
  as $tag_only
| {
    test: {contents: "read"},
    plan: {contents: "read"},
    build: {contents: "read"},
    assemble: {contents: "read"},
    "installer-e2e": {contents: "read"},
    draft: {contents: "write"},
    approve: {actions: "read", contents: "read"},
    attest: {contents: "read", "id-token": "write", attestations: "write",
             "artifact-metadata": "write"},
    "publish-release": {contents: "write", attestations: "read"},
    "verify-crate": {contents: "read"},
    "publish-crate": {contents: "read", "id-token": "write"},
    "publish-registry": {contents: "read", "id-token": "write"}
  } as $permissions
| {
    test: [], plan: [], build: ["plan"], assemble: ["build", "plan"],
    "installer-e2e": ["assemble", "plan"],
    draft: ["assemble", "installer-e2e", "plan", "test"],
    approve: ["draft"],
    attest: ["approve", "plan"],
    "publish-release": ["approve", "attest", "plan"],
    "verify-crate": ["approve", "plan", "publish-release"],
    "publish-crate": ["approve", "plan", "publish-release", "verify-crate"],
    "publish-registry": ["approve", "plan", "publish-crate", "publish-release", "verify-crate"]
  } as $needs
| "\($tag_only) && vars.CRATES_TRUSTED_PUBLISHING == 'true'" as $crate_if
| {
    draft: $tag_only, approve: $tag_only, attest: $tag_only, "publish-release": $tag_only,
    "verify-crate": $crate_if, "publish-crate": $crate_if,
    "publish-registry": ("!cancelled() && \($tag_only) && needs.plan.result == 'success'"
      + " && needs.approve.result == 'success' && needs.publish-release.result == 'success'"
      + " && (needs.verify-crate.result == 'success' || needs.verify-crate.result == 'skipped')"
      + " && (needs.publish-crate.result == 'success' || needs.publish-crate.result == 'skipped')"
      + " && vars.MCP_REGISTRY_ENABLED == 'true'")
  } as $conditions
| ["actions/checkout", "actions/upload-artifact", "actions/download-artifact", "actions/attest",
   "jdx/mise-action", "rust-lang/crates-io-auth-action", "sigstore/cosign-installer",
   "./.github/workflows/test.yml"] as $release_actions
# An action may cache by default, so a new one in the tests is looked at first.
| ["actions/checkout", "jdx/mise-action", "Swatinem/rust-cache", "j178/prek-action"]
  as $test_actions
| ["approve", "attest", "draft", "publish-crate", "publish-registry", "publish-release",
   "test", "verify-crate"] as $pinned
# The jobs that may run before, or without, `test` passing. They can't write or sign. Any
# other job, a new one included, waits for it.
| ["assemble", "build", "installer-e2e", "plan", "test"] as $before_tests
# The runner of every job. The called tests have none of their own here.
| {
    test: null, plan: "ubuntu-24.04", build: "${{ matrix.runner }}",
    assemble: "ubuntu-24.04", "installer-e2e": "${{ matrix.os }}", draft: "ubuntu-24.04",
    approve: "ubuntu-24.04", attest: "ubuntu-24.04", "publish-release": "ubuntu-24.04",
    "verify-crate": "ubuntu-24.04", "publish-crate": "ubuntu-24.04",
    "publish-registry": "ubuntu-24.04"
  } as $release_runners
| {test: "${{ matrix.os }}", hooks: "ubuntu-24.04", "release-tooling": "macos-26"}
  as $test_runners
# Each platform runs each suite. `release` builds the server as it ships and tests that.
| [["ubuntu-24.04", "debug"], ["ubuntu-24.04", "release"],
   ["macos-26", "debug"], ["macos-26", "release"]] as $test_suites
# The checks of the test job, each with the only condition it may run under.
| "matrix.suite == 'debug'" as $debug
| "matrix.suite == 'release'" as $shipped
| [
    ["cargo fmt --check", $debug],
    ["cargo clippy --all-targets --locked -- -D warnings", $debug],
    ["cargo deny --locked check", "runner.os == 'Linux' && " + $debug],
    ["cargo build --release --locked", $shipped],
    ["cargo nextest run --locked", $debug],
    ["cargo nextest run --locked --run-ignored only", $debug],
    ["cargo nextest run --release --locked --test guarded_server --test limits --run-ignored all",
     $shipped]
  ] as $test_checks
# Steps both suites need unconditionally. Without them the tests could find another browser.
| ["Install headless Chromium", "Check that headless Chromium starts"] as $browser_steps
| . as $in | .release as $release | .test as $test
| [
    # These jobs are exactly as pinned-jobs.yml has them: no step is added, moved or
    # changed, and no key of a job or a step.
    (if ($in.pinned.jobs | keys) != $pinned
        or any($pinned[]; . as $id | $release.jobs[$id] != $in.pinned.jobs[$id])
     then "pinned-jobs" else empty end),

    # Another shell, such as `true {0}`, makes a step succeed without running.
    (if $release.defaults != {run: {shell: "bash"}} or ($test | has("defaults"))
        or any(jobs($release), jobs($test); has("defaults"))
     then "workflow-defaults" else empty end),

    # What reaches every job: a variable such as BASH_ENV runs code in each script.
    (if ($release | keys) != ["concurrency", "defaults", "env", "jobs", "name", "on",
          "permissions"]
        or $release.env != $in.pinned.env
     then "workflow-environment" else empty end),

    (if ($release.jobs | map_values(.["runs-on"])) != $release_runners
        or ([$release.jobs.build.strategy.matrix.include[].runner] != ["macos-26"])
        or $release.jobs["installer-e2e"].strategy.matrix
          != {os: ["macos-26", "ubuntu-24.04"]}
        or ($test.jobs | map_values(.["runs-on"])) != $test_runners
        or [$test.jobs.test.strategy.matrix.include[] | [.os, .suite]] != $test_suites
        or ($test.jobs.test.strategy.matrix | keys) != ["include"]
     then "runners" else empty end),

    # A mistyped condition skips a check without failing anything. So can a job it would
    # wait for, and another shell, environment or directory can make it do nothing.
    (if ($test.jobs.test | has("if") or has("continue-on-error") or has("needs") or has("env")
          or has("working-directory"))
        or any($test_checks[]; . as [$run, $when]
          | [$test.jobs.test.steps[] | select(.run == $run)
             | select(.if == $when and (has("continue-on-error") or has("shell") or has("env")
                 or has("working-directory") | not))] | length != 1)
        or any($browser_steps[]; . as $name
          | [$test.jobs.test.steps[] | select(.name == $name)
             | select(has("if") or has("continue-on-error") or has("shell")
                 or has("working-directory") | not)] | length != 1)
     then "test-suites" else empty end),

    (if any(jobs($release), jobs($test); has("secrets"))
     then "no-secrets-passed" else empty end),

    (if $release.permissions != {} or $test.permissions != {contents: "read"}
     then "top-permissions" else empty end),

    (if ($release.jobs | map_values(.permissions)) != $permissions
        or any(jobs($test); has("permissions"))
     then "job-permissions" else empty end),

    (if ($release.on | keys) != ["pull_request", "push", "workflow_dispatch"]
        or $release.on.push != {tags: ["v[0-9]+.[0-9]+.[0-9]+"]}
        or $release.on.workflow_dispatch != null
        or ($release.on.pull_request | keys) != ["paths"]
        or ($test.on | keys) != ["pull_request", "push", "workflow_call", "workflow_dispatch"]
     then "triggers" else empty end),

    (if ($release.jobs | map_values(.needs | list | sort)) != $needs
     then "needs-chain" else empty end),

    # Nothing that can write, sign or make a draft runs unless the tests passed. This
    # holds apart from the lists of needs and conditions above.
    (if any(jobs($release);
          if .id as $id | any($before_tests[]; . == $id)
          then privileged
          else gated($release.jobs; .id) | not
          end)
     then "tests-gate-publishing" else empty end),

    (if $release.jobs.approve.environment != "release"
        or $release.jobs["publish-crate"].environment != "release"
        or ([jobs($release) | select(.environment != null) | .id] | sort)
          != ["approve", "publish-crate"]
     then "gate-environment" else empty end),

    # The environment may be unprotected, so the job also asks who approved the run.
    (if [($release.jobs.approve.steps // [])[]
         | select((.run // "") == "sh scripts/release/check-approval.sh release")
         | select((has("if") or has("continue-on-error")) | not)] | length != 1
     then "gate-approval-check" else empty end),

    # No failure is passed over.
    (if any(jobs($release), steps($release); has("continue-on-error"))
        or any(steps($release); .job == "approve" and has("if"))
     then "no-ignored-failures" else empty end),

    # From `draft` on, jobs run only for a v* tag, and never for a pull request. The
    # conditions are compared whole: an added `|| …` would keep every part of them.
    (if ($release.jobs | with_entries(select(.value | has("if")))
         | map_values(.if | squeeze)) != $conditions
        or any(jobs($release) | select(privileged);
          (.if // "" | squeeze | contains($tag_only)) | not)
     then "tag-guards" else empty end),

    (if any(jobs($release), steps($release); .uses != null
          and (action as $name | any($release_actions[]; . == $name) | not))
        or any(steps($release); .job != null and action == "jdx/mise-action"
          and .with.cache != false)
     then "release-caches" else empty end),

    (if any(steps($test) | select(.uses != null);
          action as $name | any($test_actions[]; . == $name) | not)
        or any(steps($test) | select(action == "jdx/mise-action" or action == "j178/prek-action");
          .with.cache != "${{ !inputs.release }}")
        or any(steps($test) | select(action == "Swatinem/rust-cache");
          .if != "${{ !inputs.release }}")
        or $release.jobs.test.with != {release: true}
        or $release.jobs.test.uses != "./.github/workflows/test.yml"
     then "test-caches-in-release" else empty end),

    (if any((jobs($release), jobs($test), steps($release), steps($test)) | .uses // empty;
          . != "./.github/workflows/test.yml" and (test("^[^@]+@[0-9a-f]{40}$") | not))
     then "pinned-actions" else empty end),

    (if any(steps($release), steps($test); action == "actions/checkout"
          and .with["persist-credentials"] != false)
     then "checkout-credentials" else empty end),

    # Where a job can write or sign, the mise binary is pinned by its hash.
    (if any(jobs($release) | select(privileged) | (.steps // [])[];
          action == "jdx/mise-action"
          and (.with.sha256 != $in.mise or .with.version != "2026.11.14"))
     then "mise-pinned-by-hash" else empty end),

    # A job with a credential compiles nothing: building runs the build scripts of
    # every dependency.
    (if any(jobs($release) | select(privileged) | (.steps // [])[] | .run // empty;
          [scan("cargo\\s+[a-z-]+[^\\n]*")] | any(. != "cargo publish --locked --no-verify"))
        or ([($release.jobs["publish-crate"].steps // [])[] | .run // empty
             | select(. == "cargo publish --locked --no-verify")] | length != 1)
     then "no-build-with-credentials" else empty end),

    # Its stand-in compiles the same commit with nothing to steal.
    (if $release.jobs["verify-crate"] as $job
        | ([($job.steps // [])[] | select(.run == "cargo package --locked")] | length != 1)
          or ($job | tostring | test("secrets\\.|TOKEN|crates-io-auth"))
          or any(($release.jobs["verify-crate", "publish-crate"].steps // [])[];
            action == "actions/checkout" and (.with | keys) != ["persist-credentials"])
     then "crate-verified-without-credentials" else empty end),

    (if [$release.jobs.build.strategy.matrix.include[].target] != $in.targets
     then "targets-agree" else empty end),

    # Each target's artifact is asked for by name: a pattern would take in any other.
    (if ([($release.jobs.assemble.steps // [])[] | select(action == "actions/download-artifact")
          | .with] != [$in.targets[] | {name: "dist-\(.)", path: "dist"}])
        or any(steps($release) | select(action == "actions/download-artifact");
          .with | has("pattern") or (has("name") | not))
     then "artifacts-by-name" else empty end),

    (if $release.concurrency["cancel-in-progress"] != false
     then "publish-never-cancelled" else empty end),

    (if [steps($test) | select(.run == "mise run test:release-tooling")
         | select((has("if") or has("continue-on-error")) | not)] | length != 1
     then "tooling-tests-in-ci" else empty end)
  ]
| unique[]
