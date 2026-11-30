# Structure

## Packages

The workspace has exactly four members. `crates/test-harness/src/architecture.rs` enforces the allowed edges, and `cargo
dev architecture` runs it.

| Package               | Target                                                 | Responsibility                                                                                                                                                               | May depend on     |
| --------------------- | ------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| `winter-platform`     | library                                                | Commands, replies, version resolution, cached-component preparation, capture derivation, process, configuration-file, legacy-lookup and legacy-setup ports, launch contracts | nothing           |
| `winter-cli`          | binary `winter`                                        | Composition root: routing, host-input capture per route, the build-time target, streams and exit codes                                                                       | `winter-platform` |
| `winter-test-harness` | library, `winter-dev` driver, `winter-process-fixture` | Shared fixtures, the architecture checker, the driver                                                                                                                        | `winter-platform` |
| `winter-dev-sample`   | binary                                                 | Development-only sample executable                                                                                                                                           | nothing           |

Every declared edge counts, whatever its kind, `optional` flag, rename or target condition.

## `winter-platform` modules

- `lib.rs` is the facade. It re-exports each public item explicitly; it has no glob exports.
- `capture.rs`, `cli.rs`, `process.rs`, `dispatch.rs`, `selection.rs`, `legacy.rs`, `exec_image.rs` and `sample.rs` are
  private modules. Only `sample.rs` is limited to the `dev-sample` feature.
- `capture.rs` derives the XDG directories from an environment snapshot the caller passes in and renders the reply for
  an input that cannot be captured. It reads nothing from the process.
- `process.rs` also owns ending the launcher by a signal and the record of the standard streams closed at entry, which a
  replacement closes again. `main.rs` takes that record from a load-time initializer, before the Rust runtime reopens
  them, and fails its own writes to them.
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

- `cli.rs::command` builds the clap `Command`. The component groups, legacy forwarding and `init` appear in it as help
  text only: a registered subcommand would take precedence over a legacy command name.
- `cli.rs::classify` is the one parser. It discards argv[0] and routes native tokens to a `Route` (foundation, component
  or legacy), leaving each route's tail unread; the raw `sample` tail never reaches clap.
- The platform returns `Reply`, `UsageError`, `LaunchError`, `LegacyError` or `CaptureError` values and never writes a
  stream. For legacy setup it points the synchronizer child's two output streams at the launcher's stderr; the platform
  itself writes nothing there.
- `crates/cli/src/main.rs` alone reads `std::env` and wires the host adapters. It takes the wall-clock launch instant at
  entry, and captures the working directory and one environment snapshot only for the route that needs them. A
  foundation control or usage error captures nothing; only component dispatch derives XDG directories.
- `crates/cli/build.rs` exports the compile target, which `main.rs` injects into dispatch.
- `crates/cli/src/main.rs` alone writes stdout and stderr, including the one verbose line before a replacement. Exit
  codes come from the platform's replies; `main.rs` adds 1 for a stream failure, and ends by the signal of a signalled
  synchronizer once its reply is written.
- `CliIdentity.version` comes from `winter-cli`'s `CARGO_PKG_VERSION`. It never comes from platform metadata, argv[0] or
  the working directory.

## Shared rules realized here

`wctx:concept-dependency-graph`, `wctx:internal-visibility`, and the clean-architecture composition root (the CLI crate
wires the platform to the process).

To change any of this, follow [changes.md](./changes.md).
