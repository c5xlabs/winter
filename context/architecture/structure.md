# Structure

## Packages

The workspace has exactly four members. `crates/test-harness/src/architecture.rs` enforces the allowed edges, and `cargo
dev architecture` runs it.

| Package               | Target                                                 | Responsibility                                                                                                                                           | May depend on     |
| --------------------- | ------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| `winter-platform`     | library                                                | Commands, replies, version resolution, cached-component preparation, process, configuration-file, legacy-lookup and legacy-setup ports, launch contracts | nothing           |
| `winter-cli`          | binary `winter`                                        | Process entry point: streams and exit codes                                                                                                              | `winter-platform` |
| `winter-test-harness` | library, `winter-dev` driver, `winter-process-fixture` | Shared fixtures, the architecture checker, the driver                                                                                                    | `winter-platform` |
| `winter-dev-sample`   | binary                                                 | Development-only sample executable                                                                                                                       | nothing           |

Every declared edge counts, whatever its kind, `optional` flag, rename or target condition.

## `winter-platform` modules

- `lib.rs` is the facade. It re-exports each public item explicitly; it has no glob exports.
- `cli.rs`, `process.rs`, `dispatch.rs`, `selection.rs`, `legacy.rs`, `exec_image.rs` and `sample.rs` are private
  modules. Only `sample.rs` is limited to the `dev-sample` feature.
- `exec_image.rs` owns the argument and environment image for a direct `execve`, which the process adapter and the uv
  synchronizer share.
- `legacy.rs` has three private children, each holding one adapter's effects. `legacy/venv.rs` owns the legacy venv
  lease and sync stamp on the filesystem. `legacy/uv.rs` owns the uv synchronizer: the `PATH` lookup, the child process
  and the termination signals it forwards. `legacy/bootstrap.rs` owns the write of an absent workspace configuration.

## Wiring and configurations

- `winter-platform` is declared once, in `[workspace.dependencies]`.
- The `dev-sample` feature chains from `winter-cli` and `winter-test-harness` to `winter-platform`.
- Production builds omit the feature and contain no sample. Development builds enable it. The driver builds both under
  `target/verification/<configuration>`.

## Conventions

- `cli.rs::command` builds the clap `Command`. `parse` returns a `Request`, discards argv[0], and never passes the raw
  `sample` tail to clap.
- `cli.rs::classify` routes native tokens to a `Route` (foundation, component or legacy) and leaves each route's tail
  unread. The executable calls `parse`, not `classify`.
- The platform returns `Reply`, `UsageError`, `LaunchError` or `LegacyError` values and never writes a stream. For
  legacy setup it points the synchronizer child's two output streams at the launcher's stderr; the platform itself
  writes nothing there.
- `crates/cli/src/main.rs` alone writes stdout and stderr and maps exit codes: 0 for success, 1 on a stream failure, 2
  on a usage error.
- `CliIdentity.version` comes from `winter-cli`'s `CARGO_PKG_VERSION`. It never comes from platform metadata, argv[0] or
  the working directory.

## Shared rules realized here

`wctx:concept-dependency-graph`, `wctx:internal-visibility`, and the clean-architecture composition root (the CLI crate
wires the platform to the process).

To change any of this, follow [changes.md](./changes.md).
