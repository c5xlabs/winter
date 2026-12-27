# Development

Tier meanings are owned by [testing.md](../standards/testing.md); method IDs by [the matrix](../verification/matrix.md).

## Fresh checkout

This walkthrough needs no Python, installation, services or credentials. Python 3.11 or newer is needed for `cargo dev
check` and for the `winter:manual` exercise.

1. `./scripts/bootstrap-dev.sh` (network required).
2. `cargo dev build --configuration production`
3. `cargo dev test service --configuration production --filter executable_help_and_version`
4. `cd /tmp && "<checkout>/scripts/winter-cli" --version`, from an unrelated directory.
5. `cargo dev sample -- inspect`

## Setup and commands

Host prerequisites: rustup 1.28 or newer, a C linker toolchain (`cc`), on Linux also `gcc` (which `ring` uses for the
musl targets), Bash, curl, tar, `xz`, `jq` usable with an isolated `HOME`, `sha256sum` or `shasum`, and `python3` 3.11
or newer for the command-line style check.

Run `./scripts/bootstrap-dev.sh` explicitly once per checkout, with network access. It installs the pinned Rust
toolchain, fetches locked crates, installs tools pinned in `dev-tools.env` into `.tools/`, and warms dprint's plugin
cache. `cargo-about`, `actionlint` and `cargo-dist` (installed as `.tools/bin/dist`) are prebuilt, checksum-verified
downloads. Re-running reuses matching tools. Bootstrap also uses the rustup, Cargo and dprint caches. The commands below
use locked, offline Cargo operations; offline use requires those caches and tools to have been populated for the host
and any chosen target. Bootstrap is never implicit.

The checkout's `cargo dev` alias runs the private `winter-dev` driver. From the repository root:

```sh
cargo dev build --configuration production
cargo dev build --configuration development
cargo dev test unit --configuration production
cargo dev test component --configuration development
cargo dev test service --configuration production
cargo dev test service --configuration development --filter executable_help_and_version
cargo dev check
cargo dev format
cargo dev format --write
cargo dev lint
cargo dev architecture
cargo dev notes check
cargo dev notes cut X.Y.Z
cargo dev notes owed origin/master HEAD
cargo dev notices
cargo dev run -- --help
cargo dev sample -- inspect
./scripts/winter-cli --version
```

Build and test require an explicit `production` or `development` configuration. Test tiers are `unit`, `component` and
`service`; `--filter TEXT` passes a Cargo test-name filter to the selected tier (a filter can match no tests). Unit
tests cover package internals and library doctests; component tests exercise the platform facade in process; service
tests exercise built executables in isolated subprocess fixtures. Run both configurations and all relevant tiers when
checking a change. Development enables the test-only sample; production excludes it. `run --` builds development
artifacts and executes the checkout CLI, forwarding arguments, working directory, streams and process context. The
wrapper does the same from any working directory, selecting this checkout's pinned toolchain and manifest.

`cargo dev check` is the full local gate and is exactly what CI runs. It runs one ordered list of named operations:
`rustfmt-check`, `dprint-check`, `clippy-production`, `clippy-development`, `rumdl`, `actionlint`,
`bash-syntax-bootstrap`, `bash-syntax-release-body`, `bash-syntax-release-check`, `bash-syntax-release-smoke`,
`bash-syntax-release-verify`, `bash-syntax-release-formula`, `bash-syntax-winter-cli`, `architecture-self-test`,
`architecture-allowlist`, `notes-check`, `notices-check`, `dist-generate-check`, `build-production`,
`build-development`, `cli-conformance`, then the unit, component and service tiers in both configurations. It prints
`winter-dev: [i/N] <name>` before each operation and `ok` or `FAILED` after it with the failed operation's retained
diagnostics, keeps going after a failure, and ends with `winter-dev: failed checks: <names>` and exit 1. `format`,
`lint`, `architecture` and `notes check` run their slice of the same list. They and `check` never rewrite files; the
writers are `cargo dev format --write` (`cargo fmt --all` and `dprint fmt`), `cargo dev notes cut` and `cargo dev
notices`. Extra arguments are a usage error (exit 2); failed checks, missing prerequisites, timeouts and orchestration
failures exit 1.

Before using a pinned tool, the driver verifies it with a bounded version probe of `.tools/bin/<tool>` against
`dev-tools.env`, and checks that `cargo fmt` and `cargo clippy` exist in the pinned toolchain. A missing or mismatched
tool fails with the expected pin, what was found, and `run ./scripts/bootstrap-dev.sh (network required)`; the driver
never installs or downloads anything (`RUSTUP_AUTO_INSTALL=0`, and dprint and cargo-about run with a closed proxy; a
missing dprint plugin cache entry fails with the same guidance). actionlint runs with its shellcheck and pyflakes
integrations disabled, so unrelated tools on `PATH` cannot change the result. After bootstrap `cargo dev check` runs
offline and without services.

`cli-conformance` runs `scripts/cli-conformance.py` on the production launcher with no assertion skipped, listing
`workspace`, `hub` and `runner` with `--no-descend` because each is another executable. The script needs only Python
3.11 and reads the command tree from printed help; `scripts/cli-conformance.py --help` names its assertions and the
forms it runs. Each probe inherits only `PATH`, gets an empty home and working directory, and has a time limit. Set
`TMPDIR` outside trees containing `.winterrc` or `.winter/config.toml`; either ancestor marker stops the checker before
the first probe. Service addresses and proxies point to a loopback port held open without listening for the whole check.
Where `unshare --user --map-root-user --net` works, the whole check runs in a network namespace with no usable
interface, so a pass shows it needed no network. CI's runners offer no such namespace, so in CI, as on macOS, only that
isolation applies. Its fixture CLI, `scripts/cli-conformance-fixture/cli.py`, breaks one assertion per variant, and the
unit tier's `conformance::tests` prove each failure names the command and the assertion. See
[launcher help examples](../verification/matrix.md#launcher-help-examples) for the original-argument parser tests and
what the shared help probes cannot establish.

`notes-check` (`cargo dev notes check`) validates every file under `changes/` against
[the change note format](../../changes/README.md), and that each released directory has its `CHANGELOG.md` section. Each
failure is one `notes: <path>: <rule>` line.

`cargo dev notes cut X.Y.Z` writes a release's notes. It is not part of `check`. It moves every note in
`changes/unreleased/` into `changes/X.Y.Z/` and writes the `## X.Y.Z` section of `CHANGELOG.md` from all the notes
there, with the commits through `HEAD` since the newest `v` tag of an earlier stable version, so fetch tags first.
Running it again regenerates only that section, discarding hand edits to it; correct a note's body instead. It exits 1,
writing nothing, when `X.Y.Z` is not a stable version or the notes fail validation. It makes no commit and no tag.

`cargo dev notes owed <base> <head>` judges the commits in `<base>..<head>` by
[the owed rules](../../changes/README.md#when-a-note-is-owed). It needs the history back to their merge base, is not
part of `cargo dev check`, and prints one `notes-owed: <sha> <subject>: <rule>` line per failure and exits 1.

`cargo dev notices` writes `THIRD-PARTY-NOTICES.md`, offline, from the production dependency graph of package `winter`
(default features, the release targets), as `about.toml` and `about.hbs` select and render it. Rerun it after any
dependency change; `notices-check` fails while the committed file differs from what it would write. A version bump
refreshes `Cargo.lock` first (`cargo update --workspace --offline`). A dependency under a license `about.toml` does not
accept fails both until it is accepted there.

`dist-generate-check` runs the pinned `dist generate --check`, offline, and fails while `.github/workflows/release.yml`
differs from what `dist-workspace.toml` generates; regenerate it with `.tools/bin/dist generate` and never edit it by
hand. `dprint` excludes the file, so `cargo dev format --write` leaves it alone, while `actionlint` still lints it. The
`dist-workspace.toml` `cargo-dist-version` equals the `CARGO_DIST_VERSION` pin. `scripts/release-check.sh <tag>` is the
release workflow's plan and publish check; its fixture-repository tests are in the unit tier. `scripts/release-body.sh
<tag>` is the release workflow's post-announce job: it removes `cargo-dist`'s Homebrew install hint from the published
release body until the tap is live, and its tests, with `gh` replaced by a stub, are in the unit tier.
`scripts/release-formula.sh` is the `release-formula` publish job: it refuses to run outside CI, and its stub-`brew`
tests are in the unit tier. `scripts/release-smoke.sh <archive-dir> <target> <tag>` smoke-tests one packaged archive on
its own runner; its tests (`release::tests::smoke::`, unit tier) package fixture archives and the runner's production
build, and stub `docker` everywhere and `readelf`, `codesign` and `otool` wherever they are not native.
`scripts/release-verify.sh <tag>` is its post-announce check of the published release, and its stubbed-release tests are
in the unit tier too.

Focused `cargo dev test <tier> --configuration <c> --filter TEXT` remains the quick feedback loop: it runs one tier and
reuses the same build artifacts as the full gate.

The architecture check (`cargo dev architecture`) first runs the checker's self-tests, then applies the allowlist to the
workspace's `cargo metadata --no-deps` output: platform depends on nothing, `winter` and `winter-test-harness` on
`winter-platform` only, `winter-dev-sample` on nothing. Every declared workspace edge counts, whatever its kind (normal,
dev or build), `optional`, rename or target condition, and the workspace must have exactly these four members. Each
diagnostic names both packages and the kind, optional, target and alias of the edge. To change a boundary, edit the
allowlist in `crates/test-harness/src/architecture.rs` together with the package table in
[structure.md](../architecture/structure.md), as an architectural decision (see
[changes.md](../architecture/changes.md)).

CI (`.github/workflows/check.yml`) runs on pull requests and pushes to `master` on `ubuntu-24.04` and
`ubuntu-24.04-arm`. Pushes to `release/**` and manual runs on any branch add `macos-15` and `macos-15-intel`. Other
pushes start no run. Mac-only faults can reach `master`; the [pre-tag check](./releasing.md#before-each-tag) catches
them before release. Each matrix job has read-only permissions, bootstraps (reusing a cache of `.tools` and the dprint
plugin cache that bootstrap still verifies) and runs `cargo dev check` unchanged. On pull requests only, the
`notes-owed` job also runs `cargo dev notes owed` from the base commit to the head commit. CI has no secrets, release
triggers, publication, signing, Homebrew or installed Winter. The release workflow is separate: `release.yml` (generated
by `dist`) runs only on a pushed version tag, never on a branch push or pull request.

`winter sample [ARG...]` exists only in the development configuration. It hands everything after `sample` to the
development sample executable byte-for-byte, replacing the `winter` process (same PID, no supervising parent). The
driver injects `WINTER_DEV_SAMPLE_PATH` with the absolute sample path; do not set it by hand or use an installed
`winter`. `cargo dev sample -- ARG...` is shorthand for `cargo dev run -- sample ARG...`. Production rejects `sample` as
an unknown command and never reads that variable.

The driver uses `target/verification/production` and `target/verification/development`, separate from one another and
from ordinary Cargo targets, with warnings denied. It selects binaries from Cargo metadata and compiler-artifact JSON,
not a guessed `target/debug` path; this matters with configured targets and architectures. Cargo's build environment,
including target configuration and flags, is distinct from the cleared runtime environment of service fixtures. The
service driver supplies absolute artifact paths, expected package version and an owned process scope to its tests;
calling the service test target directly without these inputs is unsupported. See the
[test harness documentation](../../crates/test-harness/src/lib.rs) for fixture ownership and the input contract.

## Checkout CLI

`scripts/winter-cli` resolves this checkout's manifest and toolchain from any working directory. It does not rename the
public `winter` executable or its help and version identity, and needs no alias, profile or PATH change.

This checkout does not install `winter` or change an existing installation. Use `cargo dev run -- ...` or the absolute
path to `scripts/winter-cli` rather than an unqualified `winter`; an installed workspace CLI can coexist on PATH.

Commands run through `cargo dev run -- ...` or `scripts/winter-cli` act on the caller's real environment:

| Route                                   | Reads                                                                                                                                                                                  | Writes                                                                                                                                                                                                                         |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `workspace`, `hub`, `runner`            | Selections above the working directory, the XDG configuration and cache (or under `HOME`) and, online, the release source and collection                                               | Online only: a missing selected release in the cache; with no selection, the latest stable release and the user default, then as a component                                                                                   |
| Legacy commands                         | The nearest `.winter/config.toml` and the selected source tree; no `HOME` or XDG directory needed                                                                                      | When stale, the selected source's environment and its lease, which may be outside the workspace                                                                                                                                |
| `init`                                  | The working directory's `tools/winter-cli` or the selected source tree                                                                                                                 | The working directory's `.winter/config.toml` if absent, then as a legacy command                                                                                                                                              |
| `install`                               | Selections above the working directory (every form but an exact version), the XDG configuration and cache (or under `HOME`) and, online for the latest release, the release collection | The caller's version cache, including a sweep of matching abandoned staging even offline; downloads only online                                                                                                                |
| `which <role>`                          | Selections above the working directory, and the XDG configuration and cache (or under `HOME`)                                                                                          | Nothing; it takes and drops a shared lock on the selected entry                                                                                                                                                                |
| `list [<role>]`                         | Selections above the working directory, and the XDG configuration and cache (or under `HOME`)                                                                                          | Nothing                                                                                                                                                                                                                        |
| `list <role> --available`               | The working directory (captured, not searched), the XDG cache (or under `HOME`) and, online, the release collection                                                                    | Nothing                                                                                                                                                                                                                        |
| `use <role> <version\|latest\|--clear>` | Selections above the working directory, the XDG configuration and cache (or under `HOME`) and, online, the release source and collection                                               | The user configuration's `versions.<role>` and its [defaults guard](../architecture/structure.md#write-boundaries); a set version's cache entry, downloaded only online                                                        |
| `current`                               | Selections above the working directory, and the XDG configuration and cache (or under `HOME`)                                                                                          | Nothing                                                                                                                                                                                                                        |
| `update [<role>] [--check]`             | Selections above the working directory, the XDG configuration and cache (or under `HOME`) and, online, the release collection and source                                               | Without `--check`, what an online `use` set writes, for each role with a newer stable release                                                                                                                                  |
| `run <role> <version> --`               | The XDG cache (or under `HOME`); no selection, default or release override                                                                                                             | The caller's version cache when the release is absent and online, then as a component                                                                                                                                          |
| `uninstall <role> <version>`            | Selections above the working directory and the XDG configuration and cache (or under `HOME`); no release source                                                                        | The requested target cache entry and matching removal staging, entry locks and missing parents, the [defaults guard](../architecture/structure.md#write-boundaries), and abandoned configuration temporaries; never selections |

A legacy synchronization also runs `uv` from `PATH`, which has caches of its own. Exercise dispatch, install and
uninstall only inside fixture trees with an isolated `HOME`, XDG directories and `PATH`: by test through the
[dispatch tests](../standards/testing.md#dispatch-tests), or by hand as
[the production exercise](../verification/exercises.md#production-terminal-exercise) and
[the install exercise](../verification/exercises.md#install-exercise) and
[the uninstall exercise](../verification/exercises.md#uninstall-exercise) do. The code that owns each write is in
[structure.md](../architecture/structure.md#write-boundaries).

`winter --offline <command>`, or `WINTER_OFFLINE=1` for every command that inherits it, keeps dispatch and install from
contacting any release source: a cached release still installs as `already-present` and dispatches, a missing one fails
with the exact `winter install` to run online, and a component with no selection fails naming `winter use` rather than
saving a default. Offline, `winter install <role> latest`, and `winter install <role>` for a role with no selection,
fail because the latest release cannot be discovered. An unset, empty or `0` `WINTER_OFFLINE` allows access; any other
value fails with exit 2 before a lookup, unless `--offline` is given. Controls, legacy commands and `sample` ignore the
variable, and the flag is removed before any route receives its arguments.

`WINTER_RELEASE_DOWNLOAD_URL` and `WINTER_RELEASE_API_URL` replace the release asset and lookup bases. Each must be an
`https://` URL or an `http://` URL on a loopback host. Set both to a local fixture server so an install never reaches
GitHub.

A component rehearsal installs one release from a fork instead of its official repository. The fork is named per role,
as `owner/repo`:

| Role        | Variable                        |
| ----------- | ------------------------------- |
| `workspace` | `WINTER_WORKSPACE_RELEASE_REPO` |
| `hub`       | `WINTER_HUB_RELEASE_REPO`       |
| `runner`    | `WINTER_RUNNER_RELEASE_REPO`    |

Only an exact `winter install <role> <version>` of the matching role reads its variable. The no-argument form, `winter
install <role>`, `winter install <role> latest`, the other roles, selection and dispatch ignore it. The rehearsal
installs into its own cache home and reports it on stderr as `winter: <role> rehearsal from <owner>/<repo>;
XDG_CACHE_HOME=<home>`. Run the rehearsed version with `XDG_CACHE_HOME` set to that home. The home is
`$XDG_CACHE_HOME/winter/rehearsals/<owner>/<repo>`, kept apart from the official `winter/versions`, which a rehearsal
never touches. A value that is not `owner/repo` fails before any lookup.

Use `XDG_CACHE_HOME=<reported-home> winter --offline run <role> <version> -- <args>` for the trial. Return to the
original base for each explicit fork install. The path selects storage, not a source: discovery and automatic downloads
use the official repository because only literal exact install binds a fork. Without `--offline`, a miss could put an
official build in the rehearsal home. Follow the [loopback workflow](../verification/exercises.md#install-exercise) to
compare both recorders and exercise first use through rollback. For changes, start with the
[version owners](../architecture/changes.md#changing-version-management).
