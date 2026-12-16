# Changelog

## 0.2.0

### Added

- `winter install <role> <version>` fetches a `workspace`, `hub` or `runner` release into the version cache, and bare
  `winter install` fetches every selected version. To rehearse an explicitly named version from a fork, set
  `WINTER_<ROLE>_RELEASE_REPO` to `owner/repo`; that release is cached apart from the official one.

### Changed

- When `winter workspace`, `winter hub` or `winter runner` finds its selected version missing from the cache, it now
  also prints the `winter install <role> <version>` command that fetches it.

### Installing

See [Install](https://github.com/c5xlabs/winter#install), including the one step a browser-downloaded macOS archive
needs before it runs.

<details><summary>Commits</summary>

<!-- dprint-ignore -->
- `docs(platform): document how installation changes and how to exercise it` (ba2444a)
- `Merge pull request #80 from c5xlabs/test/install-cross-process-service-cases` (df11479)
- `test(platform): record the shell launcher link as an expected write` (0e990f1)
- `test(platform): observe lock waiters and guard the install cases' controls` (866528f)
- `test(platform): prove installation across separate winter processes` (c4f8e62)
- `Merge pull request #79 from c5xlabs/feat/name-install-command-when-not-cached` (09de0c6)
- `test(platform): select the install hint test with the failure renderers` (91e98e5)
- `feat(platform): name the install command when a release is not cached` (f1e44c0)
- `Merge pull request #78 from c5xlabs/feat/wire-install-command` (70324b1)
- `test(platform): cover the fork rehearsal through the built launcher` (a68d066)
- `feat(platform): wire winter install` (2c67d13)
- `Merge pull request #76 from c5xlabs/feat/install-github-release-source` (7e7c9fb)
- `fix(test-harness): match the CoreFoundation encoding value the launcher sets on macOS` (82f9bd0)
- `fix(test-harness): pre-set the CoreFoundation encoding variable on macOS` (c81ab2c)
- `feat(platform): add the GitHub release source` (2fa2b7a)
- `Merge pull request #77 from c5xlabs/feat/install-version-cache` (680ffc3)
- `fix(platform): flush staged files as they are written and tidy the install re-export` (4e2daac)
- `feat(platform): build the version cache adapter` (5c11019)
- `Merge pull request #75 from c5xlabs/chore/install-release-fixtures` (fa832e7)
- `fix(test-harness): bound TLS socket progress and listener setup` (add9a0b)
- `fix(test-harness): bound archive fixture resources` (f4ca23b)
- `test(test-harness): pin proxy interruption and confinement` (74f6f91)
- `fix(test-harness): bound isolated jq selection` (fcd498d)
- `fix(test-harness): compare canonical fixture paths` (87de413)
- `fix(test-harness): select jq usable in isolated release tests` (2358ec0)
- `fix(test-harness): retry interrupted proxy io` (ccb4240)
- `fix(test-harness): bound and observe tls handshakes` (56653fe)
- `fix(test-harness): finish release responses cleanly` (973fb1c)
- `chore(test-harness): serve controlled release fixtures` (69c4906)
- `chore(test-harness): satisfy archive lint` (c91565b)
- `chore(test-harness): add release archive fixtures` (cd4fc9c)
- `Merge pull request #74 from c5xlabs/chore/tls-crates-build-prereqs` (0343582)
- `Merge pull request #73 from c5xlabs/feat/install-contract-selection-walk` (623344f)
- `feat(winter-cli): add the install contract and the selection walk` (ac39325)
- `chore(platform): say which CC variable overrides the musl default` (9d0c0a4)
- `chore(platform): add the TLS crates and their build prerequisites` (8da057d)

</details>

## 0.1.0

### Added

- The platform is licensed under FSL-1.1-ALv2, and `THIRD-PARTY-NOTICES.md` lists the licenses of the crates bundled in
  `winter`.
- Release archives are prebuilt for Linux and macOS on x86_64 and aarch64: static on Linux, and macOS 15.0 or later.
- A release is announced only after its generated Homebrew formula installs, upgrades, runs and uninstalls on all four
  runners.
- A published release is verified from outside: every asset's checksum and build attestation, and that the published
  Homebrew formula points only at published assets.

### Changed

- The release body no longer shows the Homebrew install hint until the tap is live.

### Installing

See [Install](https://github.com/c5xlabs/winter#install), including the one step a browser-downloaded macOS archive
needs before it runs.

<details><summary>Commits</summary>

<!-- dprint-ignore -->
- `Merge pull request #61 from c5xlabs/release-automation-release-docs` (0f2ac79)
- `docs(winter-cli): make the install commands copy-pasteable` (e90666c)
- `docs(winter-cli): document the release procedure and installation` (60a4eb8)
- `Merge pull request #60 from c5xlabs/release-automation-rehearsal` (e0e2749)
- `fix(winter-cli): clear an inherited Homebrew API setting and tighten the rehearsal steps` (28a6648)
- `docs(winter-cli): add the release rehearsal exercise` (1776cb5)
- `fix(winter-cli): keep docker pull progress out of the release smoke output` (e1cd68d)
- `fix(winter-cli): let the release formula check finish on the real runners` (5116fcf)
- `fix(winter-cli): make the release smoke script executable` (bcbc5de)
- `ci(winter-cli): run the check workflow on branches, not tags` (169ffc1)
- `test(winter-cli): let the packaged smoke tests follow the workspace version` (99942a2)
- `Merge pull request #58 from c5xlabs/release-automation-release-formula` (3b5a1aa)
- `Merge master into release-automation-release-formula` (113b1d9)
- `Merge pull request #56 from c5xlabs/release-automation-release-verify` (8c65ed9)
- `Merge master into release-automation-release-formula` (26d9461)
- `docs(release): note the published-release verification` (8821100)
- `test(release): cover the annotated-tag peel and a wrong-signer attestation` (b2b130c)
- `feat(release): verify the published release from outside` (2c19d15)
- `Merge pull request #57 from c5xlabs/release-automation-release-smoke` (8dd908e)
- `Merge master into release-automation-release-smoke` (f144eec)
- `docs(winter-cli): reflow the check list after adding the formula script` (64f6964)
- `fix(winter-cli): count the release-formula script in the syntax-check list` (f52ddc7)
- `fix(winter-cli): keep the release-formula temp dir and archive path form stable on macOS` (2aa68c1)
- `docs(winter-cli): wrap the release-formula change note` (ce91482)
- `docs(winter-cli): add the change note for the release-formula job` (638e052)
- `feat(winter-cli): prove the generated formula in a throwaway tap` (f2a7595)
- `Merge pull request #59 from c5xlabs/release-automation-release-body` (ad13b97)
- `docs(release): note that the release body hides the Homebrew hint` (2b9514a)
- `fix(winter-cli): gate the container-count assertion so macOS builds lint clean` (b326d9c)
- `feat(release): hold back the Homebrew hint in the release body` (5884154)
- `feat(winter-cli): smoke-test every packaged archive before announcing` (ff6178b)
- `Merge pull request #55 from c5xlabs/release-automation-release-workflow` (c745054)
- `fix(winter-cli): report a promotion failure when the stable tag is not local` (e11a2b5)
- `docs(winter-cli): document the release workflow gates and prebuilt archives` (15f30f0)
- `feat(winter-cli): configure cargo-dist behind the release checks` (6d7290a)
- `feat(winter-cli): configure release build settings for the four targets` (dc11684)
- `Merge pull request #54 from c5xlabs/release-automation-license-notices` (e5d672e)
- `test(winter-cli): pin the notices gate's license, text and offline promises` (2ec2933)
- `feat(winter-cli): license the platform and generate third-party notices` (dc89a7a)
- `Merge pull request #53 from c5xlabs/release-automation-change-note-owed-gate` (af56a97)
- `fix(test-harness): re-signal a process group until it empties` (2050b23)
- `fix(winter-cli): isolate owed tests and match only breaking footers` (bcb73b0)
- `feat(winter-cli): fail pull requests that owe a change note` (dc8b480)
- `Merge pull request #51 from c5xlabs/release-rename-cli-package` (a363ff8)
- `test(test-harness): serialize the driver tests' real Cargo builds` (54eb1c3)
- `docs(winter-cli): name the CLI crate exception in the naming rule` (47fec86)
- `refactor(winter-cli): rename the CLI package to winter` (962b2e3)
- `Merge pull request #52 from c5xlabs/release-automation-notes-cut` (1d4c11b)
- `fix(winter-cli): keep cut release notes valid across notes` (91fa63a)
- `feat(winter-cli): assemble release notes at the cut` (2156e1a)
- `Merge pull request #50 from c5xlabs/release-automation-change-note-check` (1e55c3b)
- `fix(winter-cli): close change note heading gaps found in review` (49e2ca1)
- `feat(winter-cli): validate change notes on every gate run` (9128854)
- `Merge pull request #34 from c5xlabs/launcher-dispatch-contributor-guidance` (72e6742)
- `docs(winter-cli): give each dispatch fact one owner and correct the lease rule` (02a056d)
- `docs(winter-cli): describe the dispatch boundaries for contributors` (e44c434)
- `Merge pull request #33 from c5xlabs/launcher-prove-fixture-launches` (07cefa5)
- `test(winter-cli): tighten lifecycle bounds and lease assertions` (a749fd2)
- `test(winter-cli): write executed test files from a child process` (7c5e480)
- `docs(test-harness): describe held invocations and the new stand-ins` (0f88454)
- `test(winter-cli): prove legacy leases across overlapping launches` (3248e06)
- `test(winter-cli): prove process preservation across both dispatch routes` (6d229d1)
- `fix(test-harness): skip processes ps lists without a group` (dcdab23)
- `test(test-harness): add held program, uv and handoff stand-ins` (c34a041)
- `test(test-harness): start, hold and own invocations by process group` (a3ae15a)
- `Merge pull request #32 from c5xlabs/launcher-wire-dispatch-surface` (53f9436)
- `fix(winter-cli): hand closed standard streams over closed` (f6cfa6e)
- `docs(winter-cli): describe the wired dispatch surface` (0fb5c80)
- `feat(winter-cli): wire the modern and legacy dispatch surface` (3fef91e)
- `feat(winter-platform): capture XDG directories and end by a signal` (8bb91a8)
- `Merge pull request #31 from c5xlabs/launcher-prepare-legacy-launch` (3369285)
- `test(harness): publish nested cargo readiness atomically` (b58cf70)
- `fix(platform): harden legacy preparation and its tests` (48da00c)
- `feat(platform): prepare and run the legacy CLI handoff` (8368f53)
- `feat(platform): run uv through a synchronizer adapter` (981ca6a)
- `Merge pull request #30 from c5xlabs/launcher-prepare-cached-dispatch` (172bb96)
- `refactor(winter-platform): separate manifest validation from the manifest read` (7e4e6fe)
- `feat(winter-platform): prepare and replace cached component executables` (123c46c)
- `Merge pull request #28 from c5xlabs/launcher-venv-lease-freshness` (f521335)
- `Merge master into launcher-venv-lease-freshness` (79b3496)
- `Merge pull request #29 from c5xlabs/launcher-legacy-target-selection` (31e2c90)
- `Merge master into launcher-venv-lease-freshness` (22663d6)
- `refactor(winter-platform): read legacy sources through the configuration port` (5129d46)
- `fix(winter-platform): keep the cause of a failed target CLI lookup` (684f06d)
- `feat(winter-platform): select and validate the legacy target and implementation` (d6a26b5)
- `Merge pull request #27 from c5xlabs/launcher-classify-native-routes` (513115f)
- `test(winter-platform): pin the venv variable lookup and sharpen lease tests` (aef176b)
- `feat(winter-platform): lease legacy venvs and track source-aware freshness` (007a1aa)
- `fix(winter-platform): give role names one definition and pin leading controls` (7876967)
- `feat(winter-platform): classify native routing tokens` (aa00ff5)
- `Merge pull request #26 from c5xlabs/launcher-resolve-role-versions` (b97be0c)
- `feat(winter-platform): resolve exact versions from pins, ancestors and defaults` (cabb7e9)
- `Merge pull request #25 from c5xlabs/launcher-process-boundary` (6b2930c)
- `test(winter-platform): close gaps in the process adapter coverage` (b2fbccf)
- `feat(winter-platform): extend the process boundary for production dispatch` (e7c4f98)
- `Merge pull request #13 from c5xlabs/cli-found-governed-context` (840231b)
- `docs(winter): route CLI, sample and test tasks from AGENTS.md` (7dc136c)
- `docs(winter): wrap the unsafe standard line` (fda5a1b)
- `docs(winter): point the unsafe standard at real examples` (58e8dc4)
- `docs(winter): publish governed contributor and review context` (49825a5)
- `Merge pull request #12 from c5xlabs/cli-found-architecture-gates` (e017d81)
- `ci(winter): shorten cold tool compiles so slow hosts fit the time limit` (57b3a07)
- `fix(test-harness): retry spawn while a fresh executable is busy` (646fd51)
- `ci(winter): save partially bootstrapped tools so slow hosts converge` (b97e13f)
- `fix(test-harness): use a valid UTF-8 spaced sample name on macOS` (3942fb4)
- `fix(test-harness): make the suite portable to macOS hosts` (5a16b22)
- `docs(winter): note the lockfile step in the injected-edge exercise` (288d5f8)
- `feat(test-harness): enforce architecture and run shared local and CI gates` (dcf77cc)
- `Merge pull request #11 from c5xlabs/cli-found-sample-handoff` (f56ad5e)
- `docs(winter): point manifest readers at the checkout wrapper` (542fc6c)
- `docs(winter): point at the checkout wrapper up front and fix sample ancestry wording` (d0982ec)
- `docs(winter): document the development sample handoff and its manual exercise` (78de29e)
- `feat(test-harness): add cargo dev sample to demonstrate the handoff` (eaf1efa)
- `feat(platform): hand the development sample off by process replacement` (5c6084f)
- `[CLI-FOUND] Add the bounded process harness and production regression suites` (2458784)
- `fix(test-harness): observe scope fixture group termination` (096f473)
- `fix(test-harness): enforce process ownership and bounded diagnostics` (ce3e6fc)
- `docs(test-harness): document verification and harden cleanup evidence` (f364d1d)
- `feat(cli): add checkout-specific development wrapper` (0e5506d)
- `test(cli): cover platform and executable contracts` (449416a)
- `feat(test-harness): add bounded development driver` (cbf4ff7)
- `feat(test-harness): add bounded runtime fixtures` (bf459aa)
- `feat(dev-sample): implement the independent development sample` (63992cd)
- `feat(winter): establish the Rust workspace and standalone CLI` (18bdd79)
- `Initial commit` (6e61fcb)

</details>
