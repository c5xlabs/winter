# Changing the architecture

## Adding a command

Touch these in order. Each step names the method that verifies it (see [the matrix](../verification/matrix.md)).

First check the name against `LEGACY_COMMANDS` in `cli.rs`. A registered subcommand takes that name over from the legacy
CLI, so using one changes what existing invocations run and is not routine.

1. `crates/platform/src/cli.rs`: the `Command` built in `command()`, a `Request` or `Control` variant, `classify`'s
   `select_route`, and the reply renderer. `select_route` answers a registered command with help until it maps the
   command's matches to its `Request`. Verify with `winter:unit-test`.
2. `crates/platform/src/lib.rs`: re-export, only for new public types. Verify with `winter:architecture`.
3. `crates/cli/src/main.rs`: the arm matching its `Route`. Verify with `winter:unit-test`.
4. Tests: inline unit tests in `cli.rs`; a facade case in `crates/test-harness/tests/component.rs`
   (`winter:component-test`); an executable case in `crates/test-harness/tests/service.rs` (`winter:service-test`).

Gate a development-only command behind `#[cfg(feature = "dev-sample")]`, as `sample` is, and verify it with
`winter:sample-test` too. Finish with `winter:check`, whose `cli-conformance` holds the new command's help, examples and
usage errors to the command-line style; build a usage error with `usage::usage_error` or `usage::clap_failure`, never
clap's own rendering.

## Changing dispatch

Read [Dispatch ownership](./structure.md#dispatch-ownership) first. Each row names the code that owns one kind of
change. A rule that changes what a fixture tree must contain also touches the harness fixture that writes the tree. The
tests that pin each owner, and the focused run of each, are in [Dispatch tests](../standards/testing.md#dispatch-tests).

| Change                                     | Touch                                                                                                                                                          |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A token's route                            | `cli.rs::select_route` and the root help groups of `cli.rs::command`; `dispatch.rs::Role` for a component-group token                                          |
| A legacy command name                      | `LEGACY_COMMANDS` with its length in `cli.rs`, which the `legacy` guide lists, and the name list of its `classification` test                                  |
| Which file selects a version               | `selection.rs::Search`, `dispatch.rs::resolve` and `SelectionSource`                                                                                           |
| What a cached release must declare         | `dispatch.rs::validate` and `prepare`, the shared entry check of `install/cache/view.rs` for what must be on disk, and `write_cached_component` in the harness |
| Legacy target or source selection          | `legacy.rs::select`, through `LegacyFiles` only                                                                                                                |
| Venv freshness or the lease                | `legacy/venv.rs`                                                                                                                                               |
| How the synchronizer runs or is cancelled  | `legacy/uv.rs`                                                                                                                                                 |
| A host input a route reads                 | The route's function in `main.rs` and the field of `DispatchEnv` or `LegacyEnv` that carries it                                                                |
| Offline controls or which routes read them | `cli.rs::classify_with` for the leading flag, `capture.rs::release_access`, and its call in `main.rs`                                                          |
| A failure                                  | The variant of the module's error enum, and its arm and exit code in the `cli.rs` or `capture.rs` renderer                                                     |
| What the replacement receives              | The builder of that route's `ExecRequest`, and `UnixProcess` when the replacement itself changes                                                               |

## Changing version management

- Change stable eligibility, ordering, update comparisons and removal protection in `versions.rs`. Change page decoding,
  pagination and asset matching in `install/github/catalog.rs`; keep transport policy in `install/github.rs`.
- Change selection precedence in `selection.rs`, and locked rereads, TOML edits and atomic publication in
  `versions/defaults.rs`. Keep acquisition before the default commit; only `use`, applying `update` and first online
  dispatch may save defaults.
- Change shared entry checks and holds in `install/cache/view.rs`, publication and retirement under
  [installation](#changing-installation). Preserve the hold through handoff, including for `run`, which bypasses
  selection. Follow the [route owners](./structure.md#dispatch-ownership) and
  [focused checks](../standards/testing.md#dispatch-tests).

## Changing installation

Each row names the code that owns one kind of change to `winter install`, which fetches what dispatch later runs; the
tests that pin each owner are in [Dispatch tests](../standards/testing.md#dispatch-tests).

| Change                                                     | Touch                                                                                                                                                                                                                                                                                                                          |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A role's executable or official release repository         | `install/github.rs::role_entry`, the one role table                                                                                                                                                                                                                                                                            |
| An asset, checksum or release lookup URL                   | `install/github.rs`, and `FixtureReleaseSource` in the harness, which serves the same paths and the release collection, `/repos/{owner}/{repo}/releases`                                                                                                                                                                       |
| How a fetched release becomes a cache entry                | `install/cache.rs::HostVersionCache`: the lock, staging, extraction and the publishing rename; `install/cache/view.rs`'s shared entry check, which the staged entry passes before that rename and an existing entry is judged by                                                                                               |
| How an entry is retired or abandoned removal staging swept | `install/cache.rs::HostVersionCache` and its retirement adapter; preserve the target lock, entry-directory lock and rename commit boundary                                                                                                                                                                                     |
| What an archive must declare                               | `install/cache.rs` (`admit`, `confine`, `write_manifest`), the shared entry check of `install/cache/view.rs`, `dispatch.rs::validate` when dispatch reads it too, and `build_fixture_archive` in the harness                                                                                                                   |
| A size, time or memory bound                               | A field of `install.rs::Limits` and its `DEFAULT`                                                                                                                                                                                                                                                                              |
| Which request a fork rehearses, and the variable naming it | `main.rs::install`, which alone decides what is eligible (a literal exact target); `install.rs::ReleaseFork::for_request`, `repo_variable` and `cache_home` (the rehearsal's own cache home), and `rehearsal_reply` in `cli.rs`; the harness spells the variable in `online.rs::release_repo` and the component suite's `fork` |
| Which version a role-only or `latest` install resolves to  | `versions.rs::install_resolved`; `InstallTarget` in `install.rs`, the parser in `cli.rs`, and `render_install` for its failures and the surviving-selection notice                                                                                                                                                             |
| Release access offline, or its retry hint                  | `main.rs::install`, which builds no client and chooses `OfflineSource` for an exact release and the selected walk; `versions.rs::install_resolved`, which chooses it for a role-only or `latest` install; `SourceError::Offline` and `install_hint` in `cli.rs`                                                                |
| A host input install reads                                 | `main.rs::install`, and the readers of the `host.environment` snapshot: `install/github.rs::Inputs::from_snapshot` and `ReleaseFork::for_request`; a new effect is [Adding an effect](#adding-an-effect). A variable a test sets is an `OnlineInput` in the harness's `online.rs`                                              |
| Which versions uninstall protects or its removal outcomes  | The removal flow in `versions.rs`, its route in `main.rs`, and the reply in `cli.rs`; retain the locked reread of both effective selection and default before detachment                                                                                                                                                       |

The install adapter's write of a cached release is decided under `decision:component-install/cache-write-boundary`: it
belongs to `install/cache.rs::HostVersionCache`, the owner of cached release publication and retirement. A change to
what it writes, where, or how it publishes touches that file and the
[Install write boundary](./structure.md#write-boundaries). It judges an entry through `install/cache/view.rs`'s shared
entry check, which reuses `dispatch.rs::validate` and `selection.rs::read_table` for the manifest, and never copies
them.

## Adding an effect

A new effect outside legacy setup is a port in `winter-platform`, a host adapter beside it, a field of `Host` and its
wiring in `main`; the platform function takes the port as a parameter and never constructs the adapter. A legacy setup
effect adds no `Host` field. It is a private port that `prepare_launch` takes and `HostLegacySetup` composes, as
`LegacyFiles` and `Synchronizer` are, or a portless `legacy/` child tested against a temporary directory, as `venv.rs`
and `bootstrap.rs` are.

## Routine or architectural

A command-local change inside the existing modules and facade is routine and needs no project-level decision.

These are architectural decisions:

- a new package
- a workspace dependency edge
- a facade contract other packages rely on
- stream or exit-code ownership
- taking a command name over from the legacy CLI
- executable identity
- the configuration and feature chain
- a launcher write beyond the [declared route boundaries](./structure.md#write-boundaries)

## Boundary change procedure

1. Run `winter:architecture` (`cargo dev architecture`) before the change.
2. Edit the allowlist in `crates/test-harness/src/architecture.rs` and the package table in
   [structure.md](./structure.md) in the same change.
3. Run `winter:architecture` again.

Reviewers check that the crate graph stays acyclic with an edge only where code uses one, that a crate's internals stay
private to it, and that vocabulary two crates share is defined once.

## Staying inside the boundaries

`winter:architecture` stays green, and the facade exports stay explicit.
