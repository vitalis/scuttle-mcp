# Releasing

For the maintainer. A release is a `vX.Y.Z` tag on `main`. [release.yml](../.github/workflows/release.yml) runs these jobs:

`plan` → `build` → `assemble` → `installer-e2e` → `draft` → **`approve`** → `attest` → `publish-release` → `verify-crate` → `publish-crate` → `publish-registry`

`test` runs alongside the jobs before `draft`. `draft` waits for both `test` and `installer-e2e`, so no draft is made, and no later job runs, unless the tests passed. If `test` fails, the jobs before `draft` can still pass and upload workflow artifacts.

On a pull request, or a dispatch on a branch, it stops after `installer-e2e`. Nothing before `approve` is irreversible, apart from the tag itself: the jobs create only a draft (which can be deleted), workflow artifacts and logs.

**Never** move, delete or re-push a release tag. Never delete a published release (its tag name can never be used again) or replace its files. Fix a bad version with a new version.

**GitHub's side of this first ran for v0.1.0** ([run 46297274252](https://github.com/vitalis/scuttle-mcp/actions/runs/46297274252), 2026-11-29): the draft, approval, attestation, immutability and verification steps passed. v0.1.0, v0.1.1, v0.1.2, v0.2.0 and v0.3.0 are released and immutable; the latest, v0.3.0, was published on 2026-11-30 ([run 46355494137](https://github.com/vitalis/scuttle-mcp/actions/runs/46355494137)). The crates.io and MCP Registry jobs have never run. Local tests use a fake `gh`.

## Repository settings

**Done:** the repository is public, these are configured, and `check-settings.sh` passed before v0.3.0 was tagged. Keep them so. The names of the settings in GitHub's pages may differ.

1. **Release immutability:** on.
2. **Tag ruleset 1**, active, for tags matching `v*`: restrict creations. Bypass list: the repository admin role only.
3. **Tag ruleset 2**, active, for tags matching `v*`: restrict updates, restrict deletions and block force pushes. **Empty bypass list.** A bypass covers a whole ruleset, so these rules can't share ruleset 1.
4. **Environment `release`:** the only required reviewer is the repository owner; "prevent self-review" is off; "allow administrators to bypass configured protection rules" is off; deployment branches and tags are "selected", with one **tag** rule, `v*`, and nothing else.

`sh scripts/release/check-settings.sh` checks all four. While no release is published, it also checks that the two variables below are unset. A setting that it can't read, or that GitHub's answer leaves out, whether administrators can bypass included, fails it. It only reads, and needs `gh` signed in with admin access. Its first passing run, before any release, printed the lines below. Now that a release exists, the variables line reads `ok publishing-variables: not the first release, so they may be set`.

```text
check-settings: ok immutable-releases: on
check-settings: ok tag-ruleset: deletion is blocked for everyone
check-settings: ok tag-ruleset: update is blocked for everyone
check-settings: ok tag-ruleset: non_fast_forward is blocked for everyone
check-settings: ok tag-ruleset: creation is restricted to the owner
check-settings: ok environment-reviewer: vitalis is the only required reviewer
check-settings: ok environment-admin-bypass: administrators cannot bypass the protection
check-settings: ok environment-tags: only tags v* can deploy
check-settings: ok publishing-variables: unset, as the first release needs
check-settings: ok, vitalis/scuttle-mcp is ready for a release tag
```

The workflow also reads two repository variables. Leave each unset until its channel is set up, below. Both are unset now.

| Variable | `true` turns on |
|---|---|
| `CRATES_TRUSTED_PUBLISHING` | `publish-crate` |
| `MCP_REGISTRY_ENABLED` | `publish-registry` |

## Dry run

Before a release, you can start a dry run (`gh workflow run release.yml --ref BRANCH`) on the release-prep branch of step 1 below, or on `main` if its changes are there already. For v0.1.0, a dry run on `main` passed on 2026-11-29 ([run 46289860279](https://github.com/vitalis/scuttle-mcp/actions/runs/46289860279), commit `a507230`).

`plan` also checks the install command in `README.md` and `docs/install.md`. A dry run stops there if either is missing or wrong.

Check that:

- `draft` and every job after it show as skipped;
- the `test` jobs, `build` and both `installer-e2e` jobs passed;
- `release tooling`, among the `test` jobs, passed;
- the `release-bundle` artifact holds one archive, `scuttle-mcp-installer.sh` and `SHA256SUMS`.

The release scripts' own tests (`mise run test:release-tooling`) run in CI on macOS, for every pull request and release, with fakes in place of GitHub, crates.io and the registry.

### What the workflow tests catch

`tests/release/workflows.sh` reads `release.yml` and `test.yml`:

- The jobs `test` (the call of `test.yml`), `draft`, `approve`, `attest`, `publish-release`, `verify-crate`, `publish-crate` and `publish-registry` must equal [pinned-jobs.yml](../tests/release/pinned-jobs.yml): every key of the job, and every step in order, with its command, action commit, inputs, shell and conditions. So must the release workflow's top-level `env`. Comments are not compared. **A change to one of these jobs, a Renovate update of an action in them included, fails until `pinned-jobs.yml` has the same change.** Review the two together, as a change to the release.
- For both files it also checks the rules listed in [workflows.jq](../tests/release/workflows.jq): among them the triggers, permissions, `needs`, tag guards, the default shell, the runner of every job, no secrets passed to a called workflow, no caches in a release, and actions pinned by commit. Each of these checks has a changed copy that it is shown to fail on. One rule doesn't rely on the pinned values or the list of `needs`: every job in `release.yml` other than `test`, `plan`, `build`, `assemble` and `installer-e2e` can run only after `test` passed, and none of those five may write or sign.

They can't catch:

- **What a step runs.** The pinned values hold the command, not what is behind it: the scripts in `scripts/release/` and `tests/installer/`, `mise.toml` and the tools it installs, the code and build scripts that `cargo` compiles, `server.json`, or an action's code at its pinned commit. Review changes to those as changes to the release.
- **Other steps.** The steps of `plan`, `build`, `assemble`, `installer-e2e` and the jobs of `test.yml` are not pinned. These jobs can't write or sign, but they make the files you are asked to approve, and `plan` decides whether the release counts as already published. For the `test` job, `workflows.jq` does check its suites, its check commands and their conditions, and its browser steps.
- **Other workflow files.** A new file in `.github/workflows/` is not looked at.
- **A change to the tests with the workflow.** Whoever can change `release.yml` can change `pinned-jobs.yml` and the checks in the same commit, and a tag runs the files at that tag. The tests make a change visible in review; they don't stop an author who means it.
- **GitHub itself:** the repository settings, and how GitHub reads the workflow.

## Each release

### 1. Release-prep commit

- Set the version in `Cargo.toml` (and `Cargo.lock`) and twice in `server.json`.
- Add a `## X.Y.Z` section to `CHANGELOG.md`. It becomes the release notes. If an earlier tag was never released, say so.
- Change every versioned URL and command in `README.md` and `docs/install.md`.

The tagged README names download URLs that don't work until the release is published, so push the tag straight after this commit merges.

### 2. Checks

On the merged `main`, with a clean tree and green CI:

```sh
mise run release:check
mise run lint:deps
mise run test:release-tooling
sh scripts/release/check-settings.sh
```

The tag's run repeats `cargo deny` against the current advisory database, so run `lint:deps` just before tagging: a new advisory found after the push uses up the version.

**If `check-settings.sh` fails, push no tag.** It is the only thing that shows, before the run, that the approval pause will happen.

### 3. Tag

Paste the whole block. Each line runs only if every line before it succeeded, so nothing is pushed after a failure, and a failed settings check stops it before there is a tag.

```sh
git switch main &&
git pull --ff-only &&
sh scripts/release/check-settings.sh &&
git tag vX.Y.Z &&
sh scripts/release/check-version.sh --tag vX.Y.Z &&
git push origin vX.Y.Z
```

If `check-version.sh` fails, the tag is still only local: delete it (`git tag -d vX.Y.Z`) and fix the cause.

### 4. Watch, review, approve

Watch the run. **It must pause at `approve`** each time that job runs. Do not use "Start all waiting jobs", which skips the review.

The pause comes from the environment's settings, and GitHub makes a missing environment without protection. So after the pause, `approve` reads two things, and fails unless both hold:

- the run's review history has your approval;
- the `release` environment, as it is now, has you as its only required reviewer and reports that administrators can't bypass that. If it can't be read, or leaves either out, the job fails.

Every later job needs `approve`. See [When something fails](#when-something-fails).

The second check is there because the history belongs to the whole run, not to one attempt: after "Re-run all jobs", which builds new files, your earlier approval is still in it. **What the checks can't see** is the settings at the moment the job started. If protection was off then and was back before the check ran (it runs after the job's tools are installed), or if GitHub let a later attempt of a protected environment through without asking again, the checks pass on the earlier approval. How GitHub treats a repeated attempt has not been tried. So if `approve` runs without pausing, whatever it reports, cancel the run and find out why.

While it waits, check the draft on GitHub: the notes, and exactly three files (one archive for each target, the installer and `SHA256SUMS`) with plausible sizes. Then approve. To reject it, reject the deployment, delete the draft, fix the cause and release the next patch version.

Merge no workflow changes to `main` between pushing the tag and publishing: GitHub may then refuse the job's token when it creates the release.

A waiting run holds back any other run for the same tag. `publish-crate` uses the same environment, so it may ask for a second approval.

Before it publishes, `publish-release` runs `gh attestation verify` on the run's archive and installer: they must be attested as built by this workflow at this tag and commit, on a GitHub-hosted runner. It tries each file up to five times, 15 seconds apart, as a new attestation may not be visible at once. Then it checks that the draft still matches the run's files (names, sizes and the digests GitHub reports, which must be there) and that the tag still points to the run's commit. It publishes the draft, compares the files again, which can only detect a change made in between, then runs `gh release verify` and `gh release verify-asset` on each file.

`verify-crate` builds the package with no credentials. `publish-crate` then uploads the same commit with `--no-verify`, so no build script runs while a job holds a registry token or can ask for one.

### 5. Verify as a user

They need a published release. Run them all and fix any wrong text on `main`. For v0.1.0, on one Mac with a temporary home directory, these passed: the one-line install and a reinstall, `--version`, `--dir` through the pipe, `--uninstall`, the checks of the downloads and the attestations, and `xattr -l` (no quarantine attribute). The installed server answered over stdio and fetched a page, but reported the wrong name and version (fixed in 0.1.1). For v0.3.0, on the maintainer's Mac, the release and attestation checks passed, the published installer replaced an earlier copy, and `claude mcp list` showed the server connected. Not run for v0.3.0: a clean user account, a `render_js` fetch with the installed release, `--dir`, `--uninstall` and `xattr -l`.

- both install paths in the README, on a clean macOS user account: the install goes to `~/.local/bin` without `sudo`;
- `claude mcp add --scope user scuttle -- "$HOME/.local/bin/scuttle-mcp"`, then `claude mcp list` shows it connected, and a `render_js` fetch works after the documented Chromium step;
- `--dir` through the pipe, and `--uninstall`;
- the three checks in [Verifying downloads](install.md#verifying-downloads), including `gh attestation verify`, on the archive and on the installer;
- `xattr -l` on the installed server, for quarantine attributes;
- the links to the release page, and to the documentation at the tag that the installer prints.

## First crates.io publish

**Pending.** None of this has been done. On 2026-11-30 the maintainer decided not to publish to crates.io for now. Treat publishing as permanent: a version can be yanked but not replaced, and crates.io's policy allows deleting a whole crate only under conditions.

crates.io needs the first publish by hand. Building a package runs the build script of every dependency, so build it first, while there is no token to take. From a clean checkout of the published tag, with `CARGO_REGISTRY_TOKEN` unset and no stored `cargo login`:

1. Run `mise run release:check`. Its dry run builds the package as crates.io would receive it. Go on only if it passes.
2. Create a crates.io token scoped to `publish-new`, with a short expiry.
3. Run `cargo publish --locked --no-verify`, in the same unchanged checkout. It uploads without building. Give the token through `CARGO_REGISTRY_TOKEN` for this command only, not `cargo login`.
4. Revoke the token.
5. Configure trusted publishing: repository `vitalis/scuttle-mcp`, workflow `release.yml`, environment `release`.
6. Turn on the setting that allows only trusted publishing.
7. Set the repository variable `CRATES_TRUSTED_PUBLISHING` to `true`.

Then check `cargo install --locked scuttle-mcp` with Rust 1.100.

Only now that the crate name is ours, add on `main` a "From crates.io" section to [install.md](install.md), with that command and `claude mcp add --scope user scuttle -- "$(command -v scuttle-mcp)"`. Say that Cargo installs into `~/.cargo/bin` and that attestations don't cover such a build. Remove the check in `tests/release/docs.sh` that keeps the crate out of the documents. Before the first publish, anyone could take the name, so nothing users read may send them to it. The installer of a release can't be changed, so it never names the crate.

Never run a plain `cargo package` or `cargo publish --dry-run` here: with the shared target directory, Cargo can then take the packaged copy's build for the working tree's and silently skip rebuilding after edits. `release:check` uses `--target-dir target/publish-check`.

## MCP Registry

**Pending:** it needs the crate.

After the crate is on crates.io (the registry checks its README for the `mcp-name:` line):

1. Set `MCP_REGISTRY_ENABLED` to `true`.
2. Run the workflow on the tag: `gh workflow run release.yml --ref vX.Y.Z`. Approve it.
3. Check that the registry returns `io.github.vitalis/scuttle-mcp` at that version.

A dispatch on the tag runs all the tests again, with the tag's `Cargo.lock` and `deny.toml` but the current advisory database, runner images and downloads. If something that changed after the release makes them fail, no run on that tag reaches `publish-registry`: publish its `server.json` by hand with `mcp-publisher publish`, or release the next patch version. The hand publish has not been tried.

Once both variables are set, one tag push and the approval publish everything.

## When something fails

"Re-run" means **Re-run failed jobs** on the same run. A dispatch on the tag starts a new run, **with the workflow and scripts as they are at that tag**: a fix to them needs a new tag.

A new run on a published tag leaves the release alone. It builds and tests, but `draft` and `attest` do nothing, and `publish-release` only downloads and verifies the published files. It fails unless they are exactly the archive of each target, the installer and `SHA256SUMS`; the other two match `SHA256SUMS`; `gh release verify` and `gh release verify-asset` pass; and `gh attestation verify` shows that this workflow built the archive and the installer at this tag and commit, on a GitHub-hosted runner. Its new builds are never attached or attested. It then publishes whatever is missing from crates.io and the registry. It still asks for approval.

| Failed at | State left behind | Recovery |
|---|---|---|
| Settings check | Nothing | Fix the setting |
| `test`, or `plan` to `installer-e2e` | A tag, no release | Passing or settings cause: re-run. Code or workflow cause: fix on `main` and release the next patch version. The old tag stays |
| `draft` | Maybe an incomplete draft | Re-run: it makes the draft match the bundle. Or delete the draft |
| Any job reports "more than one release for" the tag | Two or more releases of one tag. Nothing is written by the step that reports it | Find out who made the extra one. Never delete a published release. If `draft` reported it, delete the extra drafts and re-run. If `publish-release` or a later job reported it before publication, delete the drafts and use **Re-run all jobs**: it builds new files, makes a new draft and must pause at `approve` again. A token without push access, as in `plan`, does not see drafts |
| `approve` fails with "no approval by the owner", "does not now require the owner's review" or "administrators cannot bypass": the run did not pause, the review was skipped, or the environment is not as designed | A draft. On an already published tag, the published release, untouched. Nothing was attested or published by this attempt | Fix the settings until `check-settings.sh` passes. Then "Re-run failed jobs": `approve` runs again and must pause. Delete nothing that is published |
| `approve` cannot read the review history or the environment | As above | Re-run. If it needs a workflow fix and nothing is published: delete the draft and release the next patch version |
| A later job ran although nobody approved | Possibly publishing | Cancel at once. If the release is still a draft, delete it, fix the cause and release the next patch version. If it is published, delete nothing: see "after publishing" below |
| `approve` rejected | A draft, or on an already published tag, the published release | For a draft: delete it, fix, release the next patch version. For a published release: delete nothing; start a new run when ready |
| `attest` | A draft, maybe some public log entries | Re-run. If the workflow needs a fix: delete the draft and release the next patch version. Unused log entries are harmless |
| `publish-release`, before publishing | A draft | Re-run. If it reports that the draft differs from the bundle, or that the tag points to another commit, find out who changed it before doing anything else. For the tag, read the line above first: `cannot read the tag` means only that the read failed, so re-run. If GitHub reports no digest for a file, re-run later: it is never published without one |
| `publish-release` reports "gh attestation verify failed" before publishing | A draft | Read `gh`'s error above the message, then re-run: the attestation may not have been visible yet. If it fails again, don't publish the draft by hand. Find the cause; if it needs a code or workflow fix, delete the draft and release the next patch version |
| `publish-release`, after publishing | Published | Re-run: it verifies and goes on. If verification still fails, or the release really changed while it was published (see the next row), delete nothing: edit the notes to say "do not use", and release the next patch version |
| `publish-release` reports "the release changed while it was published" | Published | The files were read, and differ: the `compare-assets:` lines above the message name a digest or size difference, no digest, or a missing or extra file. For no digest alone, re-run later. Otherwise treat it as a release that really changed: delete nothing, edit the notes to say "do not use", and release the next patch version |
| `publish-release` reports "cannot read the files of" the release (exit status 3) | A draft if it says "of the draft", otherwise published | Nothing is known about a difference. Re-run: it reads and compares again |
| `publish-release` says the published release differs from this run's bundle | Published, and this run built other files | Don't force it. Find out which run published it. If that explains it, start a new run on the tag for the remaining channels: it makes all the checks of a published release listed above. If one of them fails, treat it as "after publishing" |
| `verify-crate` | Release live, no crate | Re-run. If the package at the tag does not build, the version stays on GitHub only: say so in the release notes, and fix it in the next version |
| `publish-crate` | Release live, no crate | Re-run: it skips a version crates.io has. If crates.io rejects the crate for good, say in the release notes that the version is on GitHub only, and fix it in the next version. If the first trusted publishing fails, publish that version by hand once with a short-lived token |
| `publish-registry` | Crate live, no entry | Re-run, or dispatch on the tag. It skips an entry the registry has. The registry is in preview and its data may be reset: `server.json` at the tag allows publishing again |
| Wrong install or verify text | Published | Fix the docs on `main`. The release stays |

Never automated: deleting a release, moving or deleting a tag, `cargo yank`, or changing a registry entry's status. After a replacement is out, the maintainer may yank the crate, mark the registry version deprecated, and edit the old release notes to point at the new one.

## Why it is built this way

- **Fixed rules:** nothing is published through npm, Chromium is never bundled or downloaded by the server, and notarization is put off.
- **Own workflow and installer:** cargo-dist was rejected after a trial: zizmor reported high findings, it piped unverified installers, and its installer skipped verification. release-plz and release-please are not needed for rare releases bumped by hand.
- **No cosign or minisign signatures:** they would be a second trust root. GitHub's attestations are free for public repositories.
- **One workflow for every channel:** with one workflow per channel, each would need its own tag checks, and the order of the steps that can't be undone would be implicit.
- **No rehearsal repository:** the maintainer rejected one, so GitHub's side first ran on the real v0.1.0.
- **Not chosen:** homebrew/core needs notability; a container image needs a fresh security review; cross-compiling with zigbuild or cross risks the `aws-lc-sys` toolchain; x86_64 macOS is untested hardware.
