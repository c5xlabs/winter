# Testing

This file owns where each test lives. For the tier rules, see `wctx:test-tiers` and `wctx:tests-follow-the-subject`. For
process fixtures, see `winter-context:/standards/testing/process-fixtures.md`.

| Tier      | Location                                        | Subject                                                                                                                                                                            |
| --------- | ----------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Unit      | Inline `#[cfg(test)] mod tests` beside the code | Package internals, binary units and doctests                                                                                                                                       |
| Component | `crates/test-harness/tests/component.rs`        | The platform facade in process, with controlled port doubles (`Process`, `ConfigFiles`, `VersionCache`, `ReleaseSource`) and stub synchronizer executables; never launches the CLI |
| Service   | `crates/test-harness/tests/service.rs`          | Built executables through `RuntimeFixture`, `invoke` and `start`; run only through the driver                                                                                      |

- Shared fixtures live in the `winter-test-harness` library and are never copied between suites.
- Overlapping or held launches use the harness's `start` handle, and a venv lease is held only by a launched process: a
  lock taken in the test process is copied into other tests' forks.
- The component suite's gate keeps a test that takes a lock in the test process, the `version_cache` and `defaults`
  tests, apart from a test that spawns, such as a lock holder's and `legacy_launch`. The platform's unit tests share one
  gate in `test_gate.rs`.
- Production code never depends on the harness.
- Focus a run with `--filter TEXT`, for example `cargo dev test service --configuration development --filter
  executable_help_and_version`. `TEXT` matches any test whose path contains it, in every package the tier runs. A filter
  can match no tests, so report what matched.

## Dispatch tests

A dispatch test never runs an installed `winter`, the Python workspace CLI, a released component or a real `uv`, and
never reads a selection, pin or cache outside its own fixture tree. Stand-ins take their place:

| Stands in for                     | Fixture                                                                                                                                                                                                                                                        |
| --------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The host directories of a launch  | `RuntimeFixture::invocation`: `cwd`, `HOME`, the XDG directories, `TMPDIR` and `PATH` in one tree; `online_invocation` adds both release endpoints on loopback and only the named `OnlineInput`s, and `online_environment` gives the same pairs to a component |
| A cached component release        | `write_cached_component`, with a `StandIn`: `Copy` (a regular file) for a valid entry, `Link` for a deliberately linked one                                                                                                                                    |
| A legacy workspace or source tree | `write_legacy_source` and `enable_legacy`                                                                                                                                                                                                                      |
| Release archives and checksums    | `build_fixture_archive`, `FixtureArchive` and `ArchiveVariant`                                                                                                                                                                                                 |
| A lock held by another process    | `lock_holder::lock_holder_child`, the component test binary re-executed through `start`, ready on stdout, released by a gate file and bounded by its own deadline                                                                                              |
| Release HTTP and HTTPS source     | `FixtureReleaseSource`, `SourceResponse`, `Hold` and `FIXTURE_CA`; collection pages from `CollectionPage` and `ReleaseRow`; a `RecordedRequest` log with each request's `RequestKind`, repository and page                                                     |
| CONNECT proxy                     | `FixtureConnectProxy`, confined to configured loopback upstreams                                                                                                                                                                                               |
| `uv`                              | `write_stub_uv` (a script ending as `UvEnd` says) or `write_linked_uv` (the process fixture)                                                                                                                                                                   |
| The launched component or Python  | `winter-process-fixture` under the program's name, copied into a modern entry and linked as a legacy entrypoint, steered by `Control`, reporting a `Record`                                                                                                    |

- Call `assert_no_ancestor_selection` on a fixture tree before dispatching from it; the service suite's `isolated()`
  does. It fails when a `.winterrc` or `.winter/config.toml` above the tree would be read.
- A component test builds `DispatchEnv` or `LegacyEnv` itself, so nothing comes from the test process's environment.
  Selection and cache cases read an in-memory `ConfigFiles`, except the no-write case, which reads a temporary tree
  through a `HostFiles` confined to it; `legacy_launch` runs `HostLegacySetup` in a temporary tree with a stub `uv`.
- Put a decoy `winter` on the fixture `PATH` where a fallback would find it, and assert it never ran.

The dispatch cases by subject, each focused by running its tier with its filter, once in each configuration it names:

| Subject                                                                                                 | Tier                     | Location                                                           | `--filter`                               | Configuration |
| ------------------------------------------------------------------------------------------------------- | ------------------------ | ------------------------------------------------------------------ | ---------------------------------------- | ------------- |
| Routing of tokens                                                                                       | Unit                     | `cli.rs`, `tests::classification`                                  | `cli::tests::classification`             | Both          |
| The failure renderers in `cli.rs`                                                                       | Unit                     | `cli.rs`, `tests`                                                  | `failures_render`                        | Both          |
| Capture per route, the verbose line, the signalled ending                                               | Unit                     | `crates/cli/src/main.rs`, `tests`                                  | A test name, such as `captures_once`     | Both          |
| XDG fallbacks, release access from the flag and `WINTER_OFFLINE`, and the capture failure replies       | Unit                     | `capture.rs`                                                       | `capture::tests::`                       | Both          |
| Offline routing: an invalid setting, no release client, the cache home and hints per control            | Unit                     | `crates/cli/src/main.rs`, `tests`                                  | `offline`                                | Both          |
| Install tokens, usage errors and help                                                                   | Unit                     | `cli.rs`, `tests::classification`                                  | `cli::tests::classification`             | Both          |
| Install, rehearsal and invalid-override replies                                                         | Unit                     | `cli.rs`, `tests::install`                                         | `cli::tests::install::`                  | Both          |
| Install capture per form and fork wiring                                                                | Unit                     | `crates/cli/src/main.rs`, `tests`                                  | `install_route`                          | Both          |
| A facade install report rendered to its reply                                                           | Component                | `component.rs`, `install`                                          | `install::`                              | Both          |
| The built launcher installing from the fixture source                                                   | Service                  | `tests/service/install.rs`                                         | `install::`                              | Both          |
| Concurrent installs, a signal during a stalled download, a waiter after a corrupted held one            | Service                  | `tests/service/install.rs`                                         | `install::`                              | Both          |
| TLS trust through `SSL_CERT_FILE`, a refused downgrade redirect, `HTTPS_PROXY` and `NO_PROXY`           | Service                  | `tests/service/install.rs`                                         | `install::`                              | Both          |
| Offline `already-present` and dispatch, forks beside the official release, per-role forks               | Service                  | `tests/service/install.rs`                                         | `install::`                              | Both          |
| Each offline control: no proxy or source request, misses and their retry, rehearsal isolation           | Service                  | `tests/service/install.rs`, `tests/service/dispatch.rs`            | `offline`                                | Both          |
| Archive attribute records left unapplied, and no quarantine on macOS                                    | Service                  | `tests/service/install.rs`                                         | `archive_attribute_records`              | Both (macOS)  |
| Version parsing, invalid configuration, and `HostFiles` reads                                           | Unit                     | `selection.rs`                                                     | `selection::tests::`                     | Both          |
| Manifest faults, identity fields, the handoff integer, executable normalization                         | Unit                     | `dispatch.rs`                                                      | `dispatch::tests::`                      | Both          |
| The argument and environment image of an `execve`                                                       | Unit                     | `exec_image.rs`                                                    | `exec_image::tests::`                    | Both          |
| `UnixProcess` refusing a request before any effect, and the working directory                           | Unit                     | `process.rs`                                                       | `process::tests::`                       | Both          |
| Install contract: rehearsal binding, default limits, error causes                                       | Unit                     | `install.rs`                                                       | `install::tests::`                       | Both          |
| Version-cache durability seam, mode masking and path confinement                                        | Unit                     | `install/cache.rs`                                                 | `install::cache::tests::`                | Both          |
| Cache-view lock limits, descriptor flags and the exchange before the lock                               | Unit                     | `install/cache/view.rs`                                            | `install::cache::view::`                 | Both          |
| Release source request sequence, token rule, redirect validation, base and proxy inputs, timeout bounds | Unit                     | `install/github.rs`                                                | `install::github::`                      | Both          |
| Legacy selection and the order of setup effects                                                         | Unit                     | `legacy.rs`, `tests` and `tests::preparation`                      | `legacy::tests::`                        | Both          |
| Venv freshness, stamp and lease states                                                                  | Unit                     | `legacy/venv.rs`                                                   | `legacy::venv::`                         | Both          |
| Synchronizer lookup, signal forwarding and reaping                                                      | Unit                     | `legacy/uv.rs`                                                     | `legacy::uv::`                           | Both          |
| Version selection across pin, `.winterrc` and user default                                              | Component                | `component.rs`, `selection`                                        | `selection::`                            | Both          |
| Cached release, manifest faults, no fallback and no write                                               | Component                | `component.rs`, `dispatch`                                         | `dispatch::`                             | Both          |
| Install selection walk and the named form                                                               | Component                | `component.rs`, `install`                                          | `install::`                              | Both          |
| Release resolution, guarded acquisition, the default commit and the coordination port contracts         | Component                | `component.rs`, `versions`                                         | `versions::`                             | Both          |
| The version-cache adapter against a fixture `ReleaseSource`, in a temporary tree                        | Component                | `component.rs`, `version_cache`                                    | `version_cache::`                        | Both          |
| User-defaults key edit, commit seam, barriers and temporary sweep                                       | Unit                     | `versions/defaults.rs`                                             | `versions::defaults::`                   | Both          |
| The user-defaults adapter's refusals, privacy and lock, in a temporary tree                             | Component                | `component.rs`, `defaults`                                         | `defaults::`                             | Both          |
| Version-cache enumeration, inspection and holding of entries, in a temporary tree                       | Component                | `component/cache_view.rs`                                          | `cache_view::`                           | Both          |
| Release source against the fixture source and proxy: assets, bounds, lookup, fork, redirects, tunnel    | Component                | `component.rs`, `release_source`                                   | `release_source::`                       | Both          |
| Legacy setup through `HostLegacySetup` to the process port                                              | Component                | `component.rs`, `legacy_launch`                                    | `legacy_launch::`                        | Both          |
| XDG derivation and capture failures                                                                     | Component                | `component.rs`, `capture`                                          | `capture::`                              | Both          |
| The built launcher on each route, closed streams, timeouts, a signalled synchronizer                    | Service                  | `tests/service/dispatch.rs`                                        | `dispatch::`                             | Both          |
| What survives the replacement: PID, inputs, streams, exit, signals                                      | Service                  | `tests/service/handoff.rs`                                         | `handoff::`                              | Both          |
| `UnixProcess` across a real replacement                                                                 | Service                  | `tests/service/process_adapter.rs`                                 | `process_adapter::`                      | Both          |
| Overlapping launches, cancelled synchronization, what a launch writes                                   | Service                  | `tests/service/legacy_leases.rs`                                   | `legacy_leases::`                        | Both          |
| Release archive, source and proxy fixtures                                                              | Unit                     | `release_fixtures`                                                 | `release_fixtures::`                     | Both          |
| The online launch fixture: its inputs, loopback guard and ancestor guard                                | Unit                     | `online.rs`                                                        | `online::tests::`                        | Both          |
| The stand-ins themselves                                                                                | Service                  | `tests/service/stand_ins.rs`                                       | `stand_ins::`                            | Both          |
| Production rejecting `sample` and running no decoy                                                      | Service                  | `service.rs`, `production_rejects_commands_and_decoys`             | `production_rejects_commands_and_decoys` | Production    |
| The development sample: its raw tail, its handoff and the guards before it                              | Unit, Component, Service | `cli.rs` `tests::sample`, `sample.rs`, and `sample` in both suites | `sample::`                               | Development   |
| `scripts/release-check.sh` against fixture repositories with a `gh` stub                                | Unit                     | `winter-dev/release/tests.rs`                                      | `release::tests::`                       | Both          |
| `scripts/release-smoke.sh` against fixture archives with a `docker` stub                                | Unit                     | `winter-dev/release/tests/smoke.rs`                                | `release::tests::smoke::`                | Both          |
| `scripts/release-body.sh` against a recorded release body with a `gh` stub                              | Unit                     | `winter-dev/release/tests.rs`                                      | `release::tests::`                       | Both          |
| `release-formula.sh` and its fixture against a stub `brew`                                              | Unit                     | `winter-dev/release/tests/formula.rs`                              | `release::tests::`                       | Both          |
| `dist plan`, the generated and called release workflows, and the dprint exclusion                       | Unit                     | `winter-dev/release/tests.rs`                                      | `release::tests::`                       | Both          |
| The executable's macOS signature and minimum OS version                                                 | Service                  | `service.rs`, `executable_is_signed_and_targets_macos_15`          | `executable_is_signed`                   | Both (macOS)  |

The tests in `main.rs` have bare `tests::…` paths, so a module filter there matches nearly every unit test; filter them
by test name. The unit filter `dispatch::tests::` also runs the harness's own `dispatch` fixture tests.
