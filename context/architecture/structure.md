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
- `legacy.rs` has three private production children, each holding one adapter's effects. `legacy/venv.rs` owns the
  legacy venv lease and sync stamp on the filesystem. `legacy/uv.rs` owns the uv synchronizer: the `PATH` lookup, the
  child process and the termination signals it forwards. `legacy/bootstrap.rs` owns the write of an absent workspace
  configuration.

## Dispatch ownership

Each step of a dispatch has one owner. A route's rules are the doc comments on the items named here.

| Step               | Owner                                                      | Owns                                                                                                                          |
| ------------------ | ---------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| Classification     | `cli.rs::classify`                                         | The `Route` (`Foundation`, `Modern` or `Legacy`) and `Classification.verbose`, from tokens alone                              |
| Version selection  | `dispatch.rs::resolve`, reading through `selection.rs`     | The `Selection` of a `Role` and the `SelectionSource` file that supplied it; `selection.rs` reads every file that selects one |
| Version cache      | `dispatch.rs::prepare`                                     | The cached release's directory, the validation of its `component.toml`, and `WINTER_INVOKED_AS`                               |
| Legacy selection   | `legacy.rs::select`                                        | The `LegacySelection`: the target workspace, the selected source and the original working directory                           |
| Legacy setup       | `legacy.rs::prepare_launch`, behind the `LegacySetup` port | The order of lease, synchronization and bootstrap write, and the legacy CLI's environment                                     |
| Process descriptor | `process.rs::ExecRequest`                                  | The executable, arguments, working directory, whole environment and descriptors of a replacement                              |
| Composition root   | `crates/cli/src/main.rs`                                   | `Host`, the one bundle of host effects, and which of them each route's function (`modern`, `legacy`) uses                     |
| Rendering and exit | `cli.rs` and `capture.rs` reply functions, `main.rs`       | See [Errors and replies](#errors-and-replies)                                                                                 |

- **Target and selected source.** The target workspace comes from the original working directory and alone grants
  permission and receives the bootstrap write. `--winter=PATH` changes only `LegacySelection.selected_cli`, the
  `tools/winter-cli` that supplies the Python implementation, its dependency inputs and its venv. The legacy process
  runs in the target's `cli_dir`.
- **Shared execution and exclusive setup.** `legacy/venv.rs` makes each lease state a type that the next operation
  consumes. A launch holds the lease shared and hands it to Python in `ExecRequest.inherited_fds`; only the exclusive
  holder synchronizes. Each change of mode releases the lease and observes the venv again. A venv another launch made
  warm before the exclusive lease was taken is not synchronized a second time. A lease another launch holds, or a venv
  that is not warm when the shared lease is retaken, is `LegacyError::Busy`: the launcher neither waits nor retries.
- **Process descriptor.** Only `dispatch.rs::prepare`, `legacy.rs::prepare_launch` and `sample.rs::run_sample` build an
  `ExecRequest`, and only a `Process` consumes one. Modern and sample requests keep the working directory and hand over
  no descriptor; the legacy request sets the working directory and hands over the shared lease.

## Seams

A route's inputs and effects are injected through these seams. `main.rs` fills `Host` with the host adapters; a test
fills the same seam with a double.

| Seam                           | Port                                                                       | Host adapter                                    |
| ------------------------------ | -------------------------------------------------------------------------- | ----------------------------------------------- |
| Working directory, environment | `Host.cwd` and `Host.environment`, captured into `DispatchEnv`/`LegacyEnv` | `std::env`, read in `main` only                 |
| Launch instant                 | The `launched` argument of `run`, rendered into `LegacyEnv.launch_time`    | `SystemTime::now()` at entry to `main`          |
| Selection files and manifests  | `ConfigFiles`                                                              | `HostFiles`                                     |
| Legacy source lookups          | `LegacyFiles`, private; extends `ConfigFiles` and changes nothing          | `HostFiles`                                     |
| Dependency synchronizer        | `Synchronizer`, private                                                    | `legacy/uv.rs::UvSynchronizer`                  |
| Legacy setup as a whole        | `LegacySetup`                                                              | `HostLegacySetup`, which composes the two above |
| Process replacement            | `Process`                                                                  | `UnixProcess`, wrapped by `main.rs::Announcing` |
| Launcher diagnostics           | `Host.diagnostics`                                                         | `main.rs::Inherited` over descriptor 2          |

The private ports are injected inside the platform: `prepare_launch` takes them as parameters, and `HostLegacySetup`
passes the host ones. `venv.rs` and `bootstrap.rs` have no port; tests run them against a temporary directory.
`Announcing` wraps the process port on the modern and legacy routes only. Three host effects are not injected:
`terminate_by_signal`, the record `note_closed_standard_streams` takes at load, and `HostLegacySetup` pointing the
synchronizer's output at the launcher's stderr.

## Write boundaries

- **Foundation.** A control or a usage error uses no member of `Host`. The sample handoff uses the environment snapshot
  and the process port, and writes nothing.
- **Modern.** `resolve` and `prepare` hold only a `ConfigFiles`, whose one method reads. A modern dispatch writes
  nothing before the replacement.
- **Legacy.** Selection holds only a `LegacyFiles`, so a refused selection has written nothing. Every write belongs to
  one `legacy/` child: `venv.rs` creates the lease file beside the venv, with its parent directories, and removes and
  publishes the sync stamp inside the venv through a temporary file there; `uv.rs` runs `uv sync --project`, which
  writes the venv, the selected source's `uv.lock` and uv's own cache; `bootstrap.rs` creates an empty
  `.winter/config.toml` and its directory under the working directory, for `init` only and only when absent.

No route writes a `.winterrc`, a cached release or a user default. The one file the launcher creates that selection also
reads is `init`'s empty `.winter/config.toml`. For the paths a run of the checkout CLI touches, see
[the route table](../tooling/development.md#checkout-cli).

## Errors and replies

Each error is a `thiserror` type defined in one platform module, and `cli.rs` or `capture.rs` turns it into a `Reply`.
`main.rs` chooses the renderer and writes the bytes. The only text it formats itself is the verbose line and the
diagnostic for a reply it could not write to stdout.

| Error           | Raised in                          | Rendered by              | Stderr prefix                                                                            |
| --------------- | ---------------------------------- | ------------------------ | ---------------------------------------------------------------------------------------- |
| `UsageError`    | `cli.rs`                           | `usage_reply`            | clap's own rendering                                                                     |
| `CaptureError`  | `main.rs`, `capture.rs::xdg_homes` | `capture_failure_reply`  | `winter: cannot run <group>:` or `winter: cannot run legacy workspace:`                  |
| `DispatchError` | `dispatch.rs`, `selection.rs`      | `dispatch_failure_reply` | `winter: cannot run <group>:`, with the version and its source file once one is selected |
| `LegacyError`   | `legacy.rs` and its children       | `legacy_failure_reply`   | `winter: cannot run legacy workspace:`                                                   |
| `LaunchError`   | `sample.rs`                        | `launch_failure_reply`   | `winter: development sample handoff failed:`                                             |

The exit code of each variant is in its renderer. One outcome bypasses the renderers: a verbose line that cannot be
written exits 1 with nothing more (`main.rs::unwritten`). A `LegacyError::Sync` whose synchronizer was signalled is
rendered like any other, and the launcher then ends by that signal, provided the reply was written.

## Wiring and configurations

- `winter-platform` is declared once, in `[workspace.dependencies]`.
- The `dev-sample` feature chains from `winter-cli` and `winter-test-harness` to `winter-platform`.
- Production builds omit the feature and contain no sample. Development builds enable it. The driver builds both under
  `target/verification/<configuration>`.

## Conventions

- `cli.rs::command` builds the clap `Command`. The component groups, legacy forwarding and `init` appear in it as help
  text only: a registered subcommand would take precedence over a legacy command name.
- `cli.rs::classify` is the one parser. It discards argv[0] and routes native tokens to a `Route` (`Foundation`,
  `Modern` for a component group, or `Legacy`), leaving each route's tail unread; the raw `sample` tail never reaches
  clap.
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
