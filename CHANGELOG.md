# Changelog

## 0.3.1

### Changed

- `winter use` and other edits to user defaults normally keep the lock file in the cache. If the resolved `winter/`
  cache directory is read-only or lies at or below the configuration directory, Winter can lock the configuration
  directory alone. Winter ignores any old `config.toml.lock` beside your configuration.
- `winter --help`, and the new `winter help`, lead with the three tools, then group the version commands. `winter help
  <COMMAND>` shows a command's help, and `winter context offline` and `winter context legacy` now hold the notes on
  offline use and the Python commands.
- A mistyped `winter` command line now gives one short error that quotes the input and suggests up to three close names,
  such as `tip: did you mean 'workspace'?` for `winter wrkspace`, and still exits 2. `winter context topics` lists the
  guides, the new `variables` and `exit-codes` guides join them, and `winter run`, `use`, `install` and `uninstall` show
  examples in their help.

### Fixed

- `scripts/cli-conformance.py` checks help examples without running them. Use `--example-parser` to validate arguments
  and command selection in addition to the static help checks.

### Installing

See [Installation](https://github.com/c5xlabs/winter#-installation).

<details><summary>Commits</summary>

<!-- dprint-ignore -->
- `ci(check): give the checks 60 minutes` (494f3a2)
- `Merge pull request #144 from c5xlabs/chore/ci-linux-default-macos-release` (5b2384e)
- `ci(check): run Linux on PRs and include Macs for releases and manual runs` (fc7ed80)
- `docs(release): publish the documentation with each release` (331a2e5)
- `Merge pull request #141 from c5xlabs/docs/point-links-to-winter-site` (c7d315e)
- `docs(winter): link the documentation at winter.c5xlabs.com` (165932c)
- `Merge pull request #140 from c5xlabs/feat/workspace-cli-conformance` (7555d2e)
- `test(cli): guard real socket listen calls portably and surface fixture stderr` (5bacf59)
- `test(cli): inspect the reserved socket instead of relying on loopback refusal timing` (7e98dc6)
- `test(cli): distinguish a connected service port from a native socket error` (871617f)
- `fix(cli): check displayed usage independently and enforce ordered diagnostics` (8ebd4e5)
- `fix(cli): enforce compatibility exits and fail on missing group evidence` (f0189e5)
- `fix(cli): require a safe child slot and report missing typo coverage` (f7af65c)
- `fix(cli): isolate probes from launcher selections and share logical example parsing` (ebb503a)
- `fix(cli): keep example checks static without a parser and verify diagnostic destinations` (448ebb6)
- `fix(cli): probe the help command with an isolated option typo` (b4b6c52)
- `fix(cli): reject interactive history expansion in double-quoted examples` (75c79a0)
- `fix(cli): reject shell expansion and confirm optional groups under either bare contract` (66f0bd2)
- `fix(cli): stop example continuations at blank physical lines` (af926b7)
- `fix(cli): recognize example continuations only outside shell comments and literal quotes` (3c0eb81)
- `fix(cli): reject shell operators and verify bare help on parser-confirmed groups` (08a2fa1)
- `test(cli): require dry-run examples and verify launcher routes with shell quoting` (9839985)
- `fix(cli): check every runnable usage form without joining program names` (5a51715)
- `fix(cli): compare parsed example paths and walk grouped children in either usage order` (e8afce3)
- `fix(cli): distinguish optional child slots from runnable alternatives` (71ec14a)
- `fix(cli): guard runnable groups and validate examples with the original argv` (5845142)
- `fix(cli): isolate probes, honor gate cancellation and support complete parser checks` (2d853f6)
- `test(cli): select usage alternatives before validating example operands` (ad0bee3)
- `test(cli): validate complete example operands and guard mixed command probes` (3e14cd9)
- `test(cli): check required operands before probing example help` (f04650e)
- `test(cli): distinguish topic status and positional command forms in conformance checks` (19d1861)
- `Merge pull request #139 from c5xlabs/feat/cli-conformance-check` (4179da2)
- `fix(check): resolve scratch paths, bound timeouts, and run bare only confirmed groups` (9fe2d06)
- `fix(platform): refuse extra words after help help, and correct the exit codes` (455880e)
- `fix(check): catch rows under no heading, unnamed arguments and option order` (f2e37d5)
- `fix(platform): complete the variables and exit-codes guides, and the last clap errors` (e3cb47b)
- `docs(context): add the style check to the gate exercise and state its limits` (044129b)
- `fix(check): read two-word CLIs, parse examples naming a tool, report unchecked commands` (ab64e34)
- `fix(platform): tip only close names, name repeats, and complete the exit codes` (2652d23)
- `fix(check): classify help robustly and never pass what was not checked` (5eee6bb)
- `fix(platform): suggest latest for a mistyped version` (1af96b9)
- `feat(check): hold the launcher to the command-line style` (18d1642)
- `feat(platform): give usage errors one form, and add the topics and two guides` (9abdb59)
- `Merge pull request #138 from c5xlabs/feat/launcher-help` (28d8d2e)
- `feat(platform): give help and context their own help, and refresh the docs` (4219dc4)
- `feat(platform): lead the launcher's help with the three tools` (de81a5b)
- `docs(winter): add CONTRIBUTING and the shared closing sections` (e38363b)
- `Merge pull request #134 from c5xlabs/fix/launcher-locks-and-fixture-retries` (94b9379)
- `docs: scope defaults coordination to one host and one view` (a09bf2d)
- `test: preserve socket timeout budgets across interrupted reads` (2adffc3)
- `docs: clarify single-host coordination for user defaults` (031c63a)
- `fix: retry defaults sentinel setup once after cache cleanup` (a888a68)
- `fix: allow defaults edits with a read-only cache` (37d893a)
- `fix: check each resolved cache parent before creating defaults directories` (667a532)
- `fix: avoid creating defaults cache paths inside the configuration tree` (af733f8)
- `fix: use the directory lock alone when cache and config coincide` (562e5fc)
- `fix: keep user defaults locks in the cache and retry interrupted fixture reads` (12c90b1)
- `docs(context): stand alone from the extensions` (0746acc)
- `docs(context): cite winter-context's release rules at their new path` (b8dc0c7)
- `docs(readme): link Winter Workspace at its new home` (329b9c3)
- `docs(readme): link Winter Workspace to its main branch` (64c3e85)
- `Merge pull request #131 from c5xlabs/release/0.3.0` (966f482)

</details>

## 0.3.0

### Upgrade notes

Scripts that relied on dispatch never contacting a release source or writing your configuration must pass `--offline`
before the command or export `WINTER_OFFLINE=1`: a missing selected release then fails naming the exact `winter install
<role> <version>` to run, and a role with no selection fails naming `winter use <role> <version>` instead of saving a
default.

<!-- -->

Scripts that need cached-only dispatch or install pass `--offline` before the command or export `WINTER_OFFLINE=1`.
Unset `WINTER_OFFLINE` or set it to `0` wherever it holds another value. A legacy command line carrying `--offline`
among the leading `-v`, `--verbose` and `--offline` options now runs without it; pass that option after the legacy
command name instead.

<!-- -->

Move the outermost link, or the bad entry, aside without deleting anything it points to, then run `winter install <role>
<version>` for that exact release.

### Added

- `winter current` shows, for each role, the version that would run from the current directory, the pin, `.winterrc` or
  user default file that selected it, and whether it is installed or missing; a role with no selection says that its
  first online run resolves the latest stable release. An invalid selection or cache entry is reported as `invalid` with
  its reason and exits 1 without hiding the other roles. It works offline and never installs, runs or saves anything.
- `winter list [<role>]` lists the installed versions of each role for this machine, highest first, marking the user
  default and the version selected here with its source file, a selected version that is not installed, an unselected
  role and a role with none installed; it works offline. `winter list <role> --available` lists the releases published
  for that role and machine as stable or prerelease and marks the installed ones. Neither form installs a release or
  changes a selection.
- `winter install <role>` installs the version selected for that role, or the latest stable release when none is, and
  `winter install <role> latest` installs the latest stable release and names the selection that still picks another
  version. Both need online access to find the latest release, and neither changes a selection.
- `winter run <role> <version> -- [<args>...]` runs exactly that release of `workspace`, `hub` or `runner` with every
  argument after `--` unchanged, whatever version is selected, and saves no selection. A release that is not cached is
  fetched from the official repository first, or, offline, refused with exit 127 and the `winter install` command that
  fetches it.
- `winter uninstall <role> <version>` removes a cached component version for the current target. It refuses versions
  protected by the effective selection or user default, even when the cached entry is absent.
- `winter update [<role>]` installs each newer stable release and moves your user default to it, skipping roles without
  a default; `--check` only reports what is available. Only your user configuration changes, and Winter names any
  workspace pin or `.winterrc` that still selects another version.
- `winter use <role> <version>` and `winter use <role> latest` install the release if needed and save its exact version
  as your user default for that role; `winter use <role> --clear` removes it. Only your user configuration changes, and
  Winter names any workspace pin or `.winterrc` that still selects another version; a cached exact version can be set
  offline.
- `winter which <role>` prints the absolute path of the executable that `winter <role>` would run, exactly as dispatch
  names it, followed by a line feed. It reads only the effective selection and the cache, and never installs, fetches or
  runs anything. A role that is unselected, not cached, or whose selection or cache entry is invalid or unreadable exits
  1 with `winter: cannot locate <role>` on stderr and nothing on stdout.

### Changed

- `winter workspace`, `winter hub` and `winter runner` now fetch and verify a selected release that is missing from the
  cache before running it. With no selection at all, the first invocation installs the latest stable release, saves it
  as your user default, says so on stderr with `winter: saved <role> <version> as your default`, and later invocations
  run that release offline without checking for newer ones.
- `winter --offline <command>`, or `WINTER_OFFLINE=1`, keeps `winter install` and component dispatch from contacting any
  release source: a cached release still installs and runs, and a missing one fails naming the `winter install <role>
  <version>` to run online. Without the flag, any `WINTER_OFFLINE` value other than empty, `0` or `1` now stops `winter
  install` and `winter workspace`, `hub` or `runner` with exit 2 and `winter: invalid WINTER_OFFLINE; use 0 or 1`.
- `winter install` and `winter workspace`, `hub` or `runner` now refuse a cached release reached through a symlink below
  the cache home, on the way to its directory, `component.toml` or executable. They also refuse one whose
  `component.toml` or executable is missing or unusable, and `winter install` never overwrites such an entry.

### Installing

See [Installation](https://github.com/c5xlabs/winter#-installation).

<details><summary>Commits</summary>

<!-- dprint-ignore -->
- `Merge pull request #129 from c5xlabs/docs/winter-104-version-management` (fec2a50)
- `docs(launcher): anchor cache recovery before the selection changes` (6dfeb5a)
- `docs(launcher): trace version management and exercise the loopback workflow` (53709a3)
- `Merge pull request #128 from c5xlabs/test/winter-103-version-publication` (ffaae66)
- `test(harness): isolate component lock and spawn tests` (aedcc8c)
- `test(harness): witness gate lifetimes and inheritance` (6f3f63a)
- `test(harness): harden process gates and lock holds` (e8e8c81)
- `test(harness): report unexpected fixture socket errors` (d825cdd)
- `docs(winter): route version race verification` (8c66680)
- `test(winter): check complete contention cache entries` (abbf627)
- `docs(winter): register version race tests` (12aca14)
- `test(winter): prove interruption at adapter renames` (cfdddf2)
- `test(winter): use native stand-in for retirement race` (7af14bd)
- `test(winter): exercise competing version operations` (b586204)
- `Merge pull request #126 from c5xlabs/feat/winter-102-uninstall` (7c04ded)
- `fix(platform): protect cache retirement across aliases` (f0c23f7)
- `feat(platform): protect selections during uninstall` (152e8b7)
- `Merge pull request #127 from c5xlabs/feat/winter-95-role-latest-install` (0235c08)
- `docs(winter): probe the install exercise's target offline` (f837a5a)
- ``fix(manage): keep `use` naming a catalog failure as discovery`` (21bef93)
- `refactor(install): answer the review of the role-only and latest installs` (76297ca)
- `feat(install): resolve role-only and latest installs` (9bcb268)
- `refactor(platform): carry an InstallTarget on the install route` (403568b)
- `Merge pull request #125 from c5xlabs/feat/winter-100-update-defaults` (b7f073f)
- `refactor(manage): name update outcomes accurately and tighten the update tests` (271d3be)
- ``feat(manage): add `winter update` to move user defaults to the latest stable release`` (8fb5705)
- `Merge pull request #124 from c5xlabs/feat/winter-99-current-selection` (a75ba66)
- `feat(versions): explain the current selection for every role` (cfce3a6)
- `Merge pull request #123 from c5xlabs/feat/winter-98-first-run-selection` (439bf3e)
- `feat(dispatch)!: acquire missing selections and save the first default on ordinary dispatch` (65999b1)
- `Merge pull request #122 from c5xlabs/feat/winter-97-use-default` (39db8e6)
- ``feat(manage): add `winter use` to set or clear one user default`` (35dfaf8)
- `Merge pull request #120 from c5xlabs/feat/winter-96-run-exact-release` (db33b23)
- ``feat(dispatch): add `winter run` to launch an exact release whatever is selected`` (40e6368)
- `Merge pull request #121 from c5xlabs/feat/winter-94-list-versions` (166611d)
- ``feat(manage): add `winter list` to report local and published versions`` (aff6cdf)
- `Merge pull request #118 from c5xlabs/feat/winter-93-which-route` (ad06ea3)
- ``test(manage): use a creatable cache home name for `which` on macOS`` (ff17e7b)
- ``feat(manage): add `winter which` to print the executable dispatch would run`` (79931e3)
- `Merge pull request #117 from c5xlabs/feat/winter-89-checked-cache-entries` (c3b2d18)
- `fix(cache): retry a lock creation that races another on macOS` (1c2cc93)
- `test(cache): report why a concurrent install finished early` (5d13ab9)
- `fix(cache): keep unsafe cache paths out of install writes and remedies` (99042ee)
- `docs(cache): announce the refusal of unsafe cache entries` (b2af84d)
- `feat(dispatch)!: run only a held, checked cache entry` (2775918)
- `feat(cache)!: refuse unsafe or unusable entries at install` (249ceb6)
- `Merge pull request #116 from c5xlabs/feat/cache-entry-retirement` (c1b870e)
- `test(cache): use physical root for staging sweep` (7fed5d8)
- `fix(cache): refuse nonregular installer locks` (eaedc4e)
- `fix(cache): preserve retirement and installer safety` (59ba553)
- `docs(context): route code ownership questions` (6ebb18b)
- `feat(cache): detach and reclaim retired entries` (1c463f2)
- `Merge pull request #115 from c5xlabs/feat/winter-87-release-catalog` (18bf86f)
- `Merge pull request #114 from c5xlabs/feat/winter-92-commit-default-edit` (ac6780b)
- `Merge pull request #111 from c5xlabs/feat/winter-88-cache-inspect-hold` (f4ce672)
- `fix(install): parse relative pagination targets and Link extensions` (c0f768c)
- `fix(install): respect quoted delimiters in release pagination` (6018058)
- `fix(install): validate pagination link parameters before advancing` (59b8528)
- `fix(install): exclude incomplete Fleet tags from both catalogs` (d165d9f)
- `feat(install): enumerate eligible GitHub releases by role and target` (f37b35d)
- `fix(platform): keep the winner when a lost first run cannot hold it` (cd117b9)
- `feat(platform): commit a default against the observed selection` (be2fb1d)
- `feat(platform): inspect and hold version cache entries` (d9ebc12)
- `Merge pull request #113 from c5xlabs/feat/winter-91-user-default-publication` (bf9e97b)
- `feat(platform): publish one user default atomically` (4a2f22b)
- `Merge pull request #112 from c5xlabs/feat/versions-offline-launcher-access` (7464495)
- `docs(platform): tighten offline flag help and change note wording` (40f77e1)
- `feat(platform)!: enforce offline release access at the launcher boundary` (3581a97)
- `Merge pull request #109 from c5xlabs/feat/versions-release-process-fixtures` (1d02137)
- `Merge pull request #110 from c5xlabs/feat/winter-90-resolve-and-ensure-ready` (889423a)
- `feat(platform): resolve version requests and acquire one guarded release` (259e7ec)
- `Merge pull request #108 from c5xlabs/feat/winter-85-version-ports` (046e1f4)
- `fix(platform): strengthen version port contracts and coverage` (70321d4)
- `feat(platform): define version discovery and coordination ports` (9120c45)
- `test(test-harness): parse release routes once and pin page headers` (38a4e10)
- `test(test-harness): copy the recorder into modern cache entries` (d711711)
- `test(test-harness): build online launches from one fixture` (507d64b)
- `test(test-harness): serve release collection pages and classify requests` (0c047db)
- `Merge pull request #107 from c5xlabs/feat/component-selection-view` (d4f82ee)
- `feat(platform): add shared selection observation` (2b76811)
- `docs(winter-cli): present Winter as a platform of agentic tools` (36de81b)
- `Merge pull request #106 from c5xlabs/merge/release-0.2.0` (19215c0)
- `Merge master into release/0.2.0` (d5445c9)
- `Merge pull request #105 from c5xlabs/docs/deprecate-linked-version-cache` (1b77efc)
- `docs(versions): deprecate symlinks below the version cache root` (d57d65f)

</details>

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
