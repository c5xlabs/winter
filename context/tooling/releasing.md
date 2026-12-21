# Releasing

The maintainer procedure for publishing `winter`. The policy is shared governance, cited here and not restated:
`wctx:release-candidate-first`, `wctx:release-tag-approval`, `wctx:release-tags`, `wctx:release-required-checks`,
`wctx:release-attestations` and `wctx:release-runtime-baseline`, all in `winter-context:/delivery/releases.md`. Pushing
a release tag is the maintainer's act; an agent prepares the release up to the tag and stops.

## Prerequisites

- Actions is enabled on `c5xlabs/winter`. A tag pushed while it is disabled starts nothing, and no later run makes up
  for it.
- The workflows may create releases and write attestations. The `announce` job asks for `attestations: write`, and the
  repository's workflow permissions must not cap it below that.
- No tap credential exists. The release never pushes to a Homebrew tap, so nothing is configured for one and a release
  needs no secret beyond the run's own token.
- A checkout bootstrapped with `./scripts/bootstrap-dev.sh`, `gh` logged in, and git able to push tags. Fetch tags
  first: `git fetch origin --tags`.

## Targets

| Target                       | Runner             | Archive                                    |
| ---------------------------- | ------------------ | ------------------------------------------ |
| `x86_64-unknown-linux-musl`  | `ubuntu-24.04`     | `winter-x86_64-unknown-linux-musl.tar.xz`  |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` | `winter-aarch64-unknown-linux-musl.tar.xz` |
| `x86_64-apple-darwin`        | `macos-15-intel`   | `winter-x86_64-apple-darwin.tar.xz`        |
| `aarch64-apple-darwin`       | `macos-15`         | `winter-aarch64-apple-darwin.tar.xz`       |

Each archive has a `.sha256` asset beside it. The set is fixed by `dist-workspace.toml`; the baseline is
`wctx:release-runtime-baseline`.

## Cut a candidate

Every stable release is first a candidate, `vX.Y.Z-rc.N`, starting at `-rc.1`.

1. Branch from current `origin/master`, with every change for the release merged. Wait for the branch's `check` run to
   pass: `check.yml` does not run on tags, and nothing in the release workflow looks at its result.
2. `cargo dev notes cut X.Y.Z`. It moves `changes/unreleased/` into `changes/X.Y.Z/` and writes the `## X.Y.Z` section
   of `CHANGELOG.md`. A note left in `changes/unreleased/` fails `notes-present`.
3. Set `[workspace.package] version` in `Cargo.toml` to `X.Y.Z-rc.N`, then `cargo update --workspace`.
4. Commit, and pass `cargo dev check`.
5. Tag with a message and push the branch's commit and the tag:

   ```sh
   git tag -m vX.Y.Z-rc.N vX.Y.Z-rc.N
   git push origin vX.Y.Z-rc.N
   ```

   Plain `git tag vX.Y.Z-rc.N` fails where `tag.gpgsign` is set.

The tag starts the `Release` workflow. A candidate publishes as a prerelease.

## Promote it

Promote the candidate that announced and passed `release-verify`. The stable commit differs from the candidate's only in
the version.

1. Branch `release/X.Y.Z` from the candidate's tag.
2. Set `[workspace.package] version` to `X.Y.Z`, then `cargo update --workspace`, and commit.
3. `git tag -m vX.Y.Z vX.Y.Z`, then push the branch and the tag.

The `promotion` check fails the run when anything but the version differs, or when the candidate is not a published
prerelease.

## Read a failed run

Open the run from the repository's Actions tab. The job that failed names the check:

| Job                                              | Fails when                                                                                                                                                   |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `release-check-plan`, then `release-check`       | A named check of `scripts/release-check.sh` fails, such as `tag-format`, `version-agrees`, `notes-present`, `promotion`, `not-published` or `required-jobs`. |
| `release-smoke` (per target)                     | The extracted executable misses the runtime baseline or reports another version.                                                                             |
| `release-formula` (per target)                   | The generated formula fails to install, upgrade, run or uninstall in a throwaway tap.                                                                        |
| `announce`                                       | A build or an earlier job failed, so nothing is published.                                                                                                   |
| `release-verify`, `release-body` (post-announce) | A published asset fails its checksum or attestation, or the body edit fails.                                                                                 |

Every check in a script runs and prints one `name: reason` line, so read all of them before fixing. A failure before
`announce` publishes nothing. A failure in `release-verify` leaves the release published.

## Supersede a failed release

A candidate that did not announce, or failed verification, is replaced by the next candidate and is never promoted. A
published version is never replaced with different assets, and a tag that ran never moves.

1. Fix the defect in a change with the test that would have caught it, and merge it.
2. Repeat [Cut a candidate](#cut-a-candidate) for `-rc.N+1`, including `cargo dev notes cut X.Y.Z`. Cutting again takes
   in any note the fix brought, and a note left in `changes/unreleased/` fails `notes-present`.

## Rehearse

Prove a change to the release workflows, scripts or `dist-workspace.toml` on a fork before a real tag, with
[`winter:manual-release-rehearsal`](../verification/exercises.md#release-rehearsal-wintermanual-release-rehearsal).

## Install instructions

Users install from [the README](../../README.md#-installation); the release notes' `### Installing` section links there.
