# Structure

## Packages

The workspace has exactly four members. `crates/test-harness/src/architecture.rs` enforces the allowed edges, and `cargo
dev architecture` runs it.

| Package               | Target                                                 | Responsibility                                                                                                                                                                                                                                        | May depend on     |
| --------------------- | ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| `winter-platform`     | library                                                | Commands, replies, version resolution, cached-component preparation, component installation and its cache adapter, the user-defaults adapter, capture derivation, process, configuration-file, legacy-lookup and legacy-setup ports, launch contracts | nothing           |
| `winter`              | binary `winter`                                        | Composition root: routing, host-input capture per route, the build-time target, streams and exit codes                                                                                                                                                | `winter-platform` |
| `winter-test-harness` | library, `winter-dev` driver, `winter-process-fixture` | Shared fixtures, the architecture checker, the driver                                                                                                                                                                                                 | `winter-platform` |
| `winter-dev-sample`   | binary                                                 | Development-only sample executable                                                                                                                                                                                                                    | nothing           |

Every declared edge counts, whatever its kind, `optional` flag, rename or target condition.

## `winter-platform` modules

- `lib.rs` is the facade. It re-exports each public item explicitly; it has no glob exports.
- The implementation modules are private. Only `sample.rs` is limited to the `dev-sample` feature.
- `capture.rs` derives the release access and the XDG directories from an environment snapshot the caller passes in, and
  renders the reply for an invalid offline setting and for an input that cannot be captured. It reads nothing from the
  process.
- `versions.rs` owns release ordering and discovery, and the separate catalog, cache observation, retirement and user
  defaults ports. Entry, removal and defaults guards encapsulate adapter-owned handles; publication distinguishes a
  committed warning from a rejected write. It also owns `resolve_wanted`, the exact version a request names, and
  `ensure_ready`, the one flow that fetches a release only when its entry is absent and then holds it, and
  `install_resolved`, which observes one role's effective selection, resolves an install that names no exact version and
  hands the release to `run_install`, and `commit_default`, which saves or removes a user default, locking in the order
  entry `SH` → cache sentinel `EX` → configuration directory `EX`. It owns `prepare_launch`, which modern dispatch
  takes: it holds the selected release through `ensure_ready`, fetching only that exact release, or, online with no
  selection at all, names the latest stable release and saves it through `commit_default` before building the handoff
  from the held entry. `prepare_dispatch`, which `which` takes, holds the selected release through `CacheView` alone, so
  it can fetch nothing. It owns `list_local`, which reads every role through one `ViewFiles` and inspects each version
  once, and `list_available`, which reads the catalog and the cache only, and `use_default`, which observes both
  selections of one role, resolves `latest` through the catalog alone and hands the observed default to
  `commit_default`, and `current`, which resolves only the effective selection of every role through one `ViewFiles` and
  inspects only the selected entries. `update_defaults` observes every requested role through one `ViewFiles` before its
  first discovery and compares each initial default with the latest stable release. Under `check` it stops there;
  otherwise it hands the default to `commit_default` with a strictly newer release, or rereads it before reporting the
  role up to date. The catalog's host adapter is `install/github/catalog.rs` on `GitHubReleases`. The user defaults port
  has one host adapter: the private child `versions/defaults.rs::HostUserDefaults` owns the `winter/` directory, the
  lock, the reread, the key edit and the publishing rename, and a private commit seam for the file sync, the rename and
  the parent sync. `selection.rs` judges what it reads and writes.
- `install.rs` holds the install contract, `InstallTarget` among it, and `run_install`, which installs one exact release
  or walks the selected roles through one `ViewFiles` and resolves no version. It performs no effect itself: the version
  cache and the release source arrive as ports. Its one private child, `install/cache.rs`, is `HostVersionCache`, the
  adapter of the version-cache port. It owns every filesystem, `flock` and source call of an install: the entry
  judgement (the shared entry check of `install/cache/view.rs`, applied to an existing entry and to the staged one
  before it is published), the lock, the staging sweep, the download, the extraction, the manifest rewrite and the
  publishing rename, and a private durability seam for the staged sync, the rename and the parent sync. Its child
  `install/cache/view.rs` implements `CacheView` on the same adapter: enumeration, inspection and a shared-locked hold,
  read by directory descriptor without following links or creating anything. Its retirement adapter owns exclusive
  removal guards, detachment and cleanup of retired entries; it coordinates with installation through the target lock
  and with cache holds through the entry-directory lock. The release source's host adapter is
  `install/github.rs::GitHubReleases`: HTTPS fetching from release hosts, the role table, redirects, proxy and the
  release lookup. It is the only code that names `ureq`, `rustls` or `rustls-native-certs`. `install.rs::OfflineSource`
  is the source of an offline install: it refuses every request with `SourceError::Offline` before any connection.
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

Trace a version command from `cli.rs` and `capture.rs` through `main.rs` to `versions.rs`. Selection reads go through
`selection.rs`; catalog discovery and exact downloads are separate ports even when both use `GitHubReleases`.
`HostVersionCache` publishes and retires entries; `HostUserDefaults` edits the user file. Neither launches a process.
For ordinary and one-off execution, `dispatch.rs::prepare` builds the request and `main.rs` holds the entry through
`replace_selected`. See [changing version management](./changes.md#changing-version-management).

Each step of a dispatch has one owner. A route's rules are the doc comments on the items named here.

| Step               | Owner                                                                | Owns                                                                                                                                      |
| ------------------ | -------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Classification     | `cli.rs::classify`                                                   | The `Route` (`Foundation`, `Modern` or `Legacy`), `Classification.verbose` and `.offline`, from tokens alone                              |
| Release access     | `capture.rs::release_access`                                         | `ReleaseAccess` from the leading `--offline` and `WINTER_OFFLINE` in the snapshot, for dispatch, install and management commands          |
| Version selection  | `dispatch.rs::resolve`, reading through `selection.rs`               | The `Selection` of a `Role` and the `SelectionSource` file that supplied it; `selection.rs` reads every file that selects one             |
| Version cache      | `versions.rs::prepare_launch` and `dispatch.rs::prepare`             | The acquisition and hold of the selected entry, the first default, and the executable it must name; the release's `WINTER_INVOKED_AS`     |
| Install            | `install.rs`, `versions.rs::install_resolved`, `install/cache.rs`    | Which releases a request installs, resolving a version it does not name; the entry judgement, fetch, unpacking and publication            |
| Legacy selection   | `legacy.rs::select`                                                  | The `LegacySelection`: the target workspace, the selected source and the original working directory                                       |
| Legacy setup       | `legacy.rs::prepare_launch`, behind the `LegacySetup` port           | The order of lease, synchronization and bootstrap write, and the legacy CLI's environment                                                 |
| Process descriptor | `process.rs::ExecRequest`                                            | The executable, arguments, working directory, whole environment and descriptors of a replacement                                          |
| Management         | `versions.rs::which`, through `prepare_dispatch`                     | `which`: the executable dispatch would run, from the effective selection and a hold dropped before it returns                             |
| Management         | `versions.rs::list_local` and `list_available`                       | `list`: the local inventory from one observation, or the published releases of one role annotated by inspection                           |
| Management         | `versions.rs::current`                                               | `current`: each role's effective selection from one observation and one inspection of its selected entry                                  |
| Management         | `versions.rs::use_default`, through `commit_default`                 | `use`: one role's exact user default saved after its entry is held, or that default cleared                                               |
| Management         | `versions.rs::update_defaults`, through `commit_default`             | `update`: each initial default moved to a newer stable release, or compared with it under `--check`                                       |
| One-off launch     | `versions.rs::prepare_run`, through `ensure_ready`                   | `run`: the handoff of the exact release named on the command line, `SelectionSource::Argument`, acquired without any selection read       |
| Composition root   | `crates/cli/src/main.rs`                                             | `Host`, the one bundle of host effects, and which of them each route's function (`install`, `manage`, `one_off`, `modern`, `legacy`) uses |
| Rendering and exit | `cli.rs` and `capture.rs` reply functions, `main.rs`                 | See [Errors and replies](#errors-and-replies)                                                                                             |
| Management         | `versions.rs` removal flow and `HostVersionCache` retirement adapter | `uninstall`: protect effective selection and user default under the defaults lock, then retire the requested target entry                 |

- **Target and selected source.** The target workspace and its permission come from the original working directory;
  `--winter=PATH` changes only `LegacySelection.selected_cli`, which implementation runs. `legacy.rs` owns the rule.
- **Shared execution and exclusive setup.** Python runs under a shared lease and a stale venv is synchronized only under
  an exclusive one, so no venv is synchronized while another legacy command runs from it. A lease request that conflicts
  with another launch's lease is `LegacyError::Busy`, as is a venv that changed while the exclusive lease was traded
  back for a shared one; the launcher neither waits nor retries. `legacy/venv.rs` owns the lease states and the checks
  between them.
- **Process descriptor.** Only `dispatch.rs::prepare`, `legacy.rs::prepare_launch` and `sample.rs::run_sample` build an
  `ExecRequest`, and only a `Process` consumes one. Modern and sample requests keep the working directory and hand over
  no descriptor; the legacy request sets the working directory to the target's `cli_dir` and hands over the shared
  lease.

## Seams

A route's inputs and effects are injected through these seams. `crates/cli/src/main.rs` alone reads `std::env` and fills
`Host` with the host adapters; a test fills the same seam with a double. `main.rs` captures the working directory and
one environment snapshot only for a route that needs them, and only component dispatch, install and management commands
derive release access and XDG directories, access first. Install captures the working directory unless an exact release
is named. Controls, usage errors, legacy and sample never read `WINTER_OFFLINE`; every route loses the leading
`--offline` in classification, and none adds an offline variable to the environment it hands over.

| Seam                           | Port                                                                                                                                                                    | Host adapter                                    |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------- |
| Working directory, environment | `Host.cwd` and `Host.environment`, captured into `DispatchEnv`/`LegacyEnv`                                                                                              | `std::env`                                      |
| Launch instant                 | The `launched` argument of `run`, rendered into `LegacyEnv.launch_time`                                                                                                 | `SystemTime::now()` at entry to `main`          |
| Selection files and manifests  | `ConfigFiles`                                                                                                                                                           | `HostFiles`                                     |
| Version cache                  | `Host.cache`, a `VersionCache`; its adapter reads manifests through `ConfigFiles` and has a private durability port                                                     | `install/cache.rs::HostVersionCache`            |
| Version cache, read side       | `Host.view`, a `CacheView`, which dispatch holds its entry through; the same object as `Host.cache`                                                                     | `install/cache.rs::HostVersionCache`            |
| Legacy source lookups          | `LegacyFiles`, private; extends `ConfigFiles` and changes nothing                                                                                                       | `HostFiles`                                     |
| Dependency synchronizer        | `Synchronizer`, private                                                                                                                                                 | `legacy/uv.rs::UvSynchronizer`                  |
| Legacy setup as a whole        | `LegacySetup`                                                                                                                                                           | `HostLegacySetup`, which composes the two above |
| Release source and catalog     | `Host.releases`, building one client, both `ReleaseSource` and `ReleaseCatalog`, from the snapshot and any `ReleaseFork`; only online routes that may fetch or discover | `install/github.rs::GitHubReleases`             |
| Process replacement            | `Process`                                                                                                                                                               | `UnixProcess`, wrapped by `main.rs::Announcing` |
| User defaults                  | `Host.defaults`, a `UserDefaults`; its adapter has a private commit port. Only `use`, `update` and a first dispatch write through it                                    | `versions/defaults.rs::HostUserDefaults`        |
| Launcher diagnostics           | `Host.diagnostics`                                                                                                                                                      | `main.rs::Inherited` over descriptor 2          |
| Version cache retirement       | Retirement port, with target and entry removal guards                                                                                                                   | `install/cache.rs::HostVersionCache`            |

The private ports are injected inside the platform: `prepare_launch` takes them as parameters, and `HostLegacySetup`
passes the host ones. `venv.rs` and `bootstrap.rs` have no port; tests run them against a temporary directory.
`Announcing` wraps the process port for ordinary modern dispatch, `run` and legacy dispatch. Three host effects are not
injected: `terminate_by_signal`, the record `note_closed_standard_streams` takes at load, and `HostLegacySetup` pointing
the synchronizer's output at the launcher's stderr. Two reads of `std::env` outside `main.rs` are not injected either:
`rustls-native-certs` reads `SSL_CERT_FILE` and `SSL_CERT_DIR` when `GitHubReleases` loads the host's roots, and
`ureq`'s `Config::default()` reads the proxy variables, a result `GitHubReleases` always replaces with the proxy of its
snapshot.

## Write boundaries

- **Foundation.** A control or a usage error uses no member of `Host`. The sample handoff uses the environment snapshot
  and the process port, and writes nothing. The install request reads selections through `Host.files` and writes only
  through `Host.cache`, within the Install boundary. `which` reads through `Host.files` and holds through `Host.view`
  only, and writes, installs and runs nothing. `list` reads through `Host.files` and inspects through `Host.view` only;
  `list --available` reads no selection and, online, the catalog of a client built without a fork. Neither holds,
  writes, installs, requests an asset or runs anything. `current` reads only effective selections through `Host.files`
  and inspects only their entries through `Host.view`; it holds, writes, installs and runs nothing and builds no release
  client. `use` writes only the requested role's key of the user configuration, through `Host.defaults`, and, for a set
  version that is absent and online, its cache entry through `Host.cache`, within the Install boundary; its client is
  built without a fork, so a repository override changes nothing. It never writes a pin or `.winterrc`, removes no
  entry, and a clear uses the defaults guard but accesses neither release entries nor a release client. `update` writes,
  for each role with a strictly newer stable release, the same key and cache entry as an online `use` set, through the
  same ports and a client built without a fork; an up-to-date role takes no lock and writes nothing, and `update
  --check` reads selections and the catalog only. `run` reads no selection: it inspects and holds through `Host.view`,
  installs an absent release only through `Host.cache` from the official source, within the Install boundary, and then
  replaces the process as a modern dispatch does. It saves no default and renders no install row.
- **Uninstall.** It reads both the effective selection and user default under the defaults lock and refuses a protected
  version even when absent. It may create persistent locks in the cache and missing cache and configuration directories,
  sweep matching abandoned removal staging, and detach and clean only the requested target entry. Taking the defaults
  lock also sweeps abandoned regular `.config.toml.tmp-<pid>` files, even if the version is protected. It never edits
  selections, installs, runs a component or contacts a release source.
- **Modern.** `resolve` and `prepare` hold only a `ConfigFiles`, whose one method reads, and `prepare` is given the held
  entry's own. Offline, `prepare_launch` reaches no release client and writes nothing: a missing selected release is
  refused, and no selection is refused rather than guessed. Online, it writes only two things. A selected release that
  is absent is installed through `Host.cache` from the official source, within the Install boundary, and no catalog is
  read. With no selection at all, the latest stable release from the official catalog is installed the same way when
  absent and then saved as the role's user default through `Host.defaults`, under the lock order of `commit_default`; a
  competing first run that saved first is launched instead, with nothing written. A repository override never changes
  either write. The guard taken on the entry is held across the replacement, which closes its descriptor; the
  configuration lock is released before any notice is written. A failed save stops the launch and leaves the verified
  release cached; a saved default is never rolled back, whatever the notice, the replacement or the component then do.
- **Legacy.** Selection holds only a `LegacyFiles`, so a refused selection has written nothing. Every write belongs to
  one `legacy/` child:
  - `venv.rs` creates the lease file beside the venv, with its parent directories, and removes and publishes the sync
    stamp inside the venv through a temporary file there.
  - `uv.rs` runs `uv sync --project` with the inherited environment, which writes whatever `uv sync` writes: the venv,
    the selected source's `uv.lock`, uv's cache, and any managed Python installation or build environment it needs.
  - `bootstrap.rs` creates an empty `.winter/config.toml` and its directory under the working directory, for `init` only
    and only when absent.
- **Install and retirement.** `HostVersionCache` alone writes or retires a cached release, and only under the cache home
  it is given. A release is fetched under `<target>.lock`, which stays, into a `.staging-<target>-<digits>` directory
  that only a lock holder creates and that a later lock holder can sweep when the parent and lock are safely pinned. The
  lock and the directories above it are made and opened by descriptor, following no link below the cache home. The one
  rename of the staged entry publishes it, and an entry judged anything but absent is never rewritten or removed by
  install. Retirement detaches an entry by rename under the exclusive entry-directory lock, and retains the target lock
  through cleanup; a post-rename sync failure is a committed warning, not a rejected removal. Install also sweeps
  matching abandoned removal staging under the target lock, without following links outside the staging tree. The
  adapter never runs a component.
- **User defaults.** `HostUserDefaults` creates `winter/` under the configuration home, including the home itself and
  any missing ancestors above it. Normally it also creates the cache directory and locks
  `winter/defaults-<device>-<inode>.lock` in the cache, keyed by the opened configuration directory so aliases share a
  sentinel. It checks the resolved parent before each cache directory creation and the resolved cache directory before
  opening the sentinel, since creating a missing component can make a later `..` traversable. If a cache write would
  land in the configuration tree, it stops cache setup and uses the configuration directory itself as the sentinel.
  Permission denial or a read-only filesystem during sentinel setup also leaves the directory as the sole guard. Unsafe
  paths and lock acquisition failures still fail the edit. Every writer locks the configuration directory so edits on
  one host serialize even with different or recreated caches. Coordination covers launchers on one host using the same
  view of the configuration directory; network-shared directories and overlapping mount views are not covered. Both
  locks share one wait budget and cover the sweep, reread and publication. The adapter ignores old `config.toml.lock`
  files. Only a lock holder writes `.config.toml.tmp-<pid>` beside `config.toml`, where the next holder can sweep it.
  `config.toml` changes only by one rename.

No route writes a `.winterrc` or a pin, only `use`, `update` and a first modern dispatch write a user default, and no
legacy route writes a cached release. The one file the launcher creates that selection also reads is `init`'s empty
`.winter/config.toml`. For the paths a run of the checkout CLI touches, see
[the route table](../tooling/development.md#checkout-cli).

## Errors and replies

The platform never writes a stream. Each error a route returns is a `thiserror` type defined in one platform module, and
`cli.rs` or `capture.rs` turns it into a `Reply`; `selection.rs`'s `VersionError` is not one, since `Search` folds it
into `DispatchError::InvalidConfig`. `main.rs` chooses the renderer and alone writes stdout and stderr. The only text it
formats itself is the verbose line and the diagnostic for a reply it could not write to stdout.

| Error                                                | Raised in                                    | Rendered by                                                             | Stderr prefix                                                                                        |
| ---------------------------------------------------- | -------------------------------------------- | ----------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `UsageError`                                         | `cli.rs`                                     | `usage_reply`                                                           | clap's own rendering                                                                                 |
| `InvalidOffline`                                     | `capture.rs::release_access`                 | `invalid_offline_reply`, exit 2                                         | `winter: invalid WINTER_OFFLINE; use 0 or 1`                                                         |
| `CaptureError`                                       | `main.rs`, `capture.rs::xdg_homes`           | `capture_failure_reply`                                                 | `winter: cannot run <group>:` or `winter: cannot run legacy workspace:`                              |
| `DispatchError`                                      | `dispatch.rs`, `selection.rs`, `versions.rs` | `dispatch_failure_reply`                                                | `winter: cannot run <group>:`, with the version and its source file once one is selected             |
| `LaunchFailure`                                      | `versions.rs::prepare_launch`                | `group_failure_reply`, exit 126 unless a `DispatchError` decides it     | `winter: cannot run <group> [<version>]:`, naming the listing for no stable release                  |
| `LegacyError`                                        | `legacy.rs` and its children                 | `legacy_failure_reply`                                                  | `winter: cannot run legacy workspace:`                                                               |
| `LaunchError`                                        | `sample.rs`                                  | `launch_failure_reply`                                                  | `winter: development sample handoff failed:`                                                         |
| `InstallError`, or `InstallFailure`                  | `install.rs`, `versions.rs`, `selection.rs`  | `install_reply`, led by the source line of `rehearsal_reply` for a fork | `winter: cannot install <role> <version>:`, without the version when none was resolved               |
| Install `CaptureError`                               | `main.rs`, `capture.rs::xdg_homes`           | `install_capture_failure_reply`                                         | `winter: cannot install:`                                                                            |
| `InvalidReleaseRepo`                                 | `install.rs`                                 | `invalid_release_repo_reply`                                            | `winter: cannot install <role> <version>:`                                                           |
| Management `DispatchError`                           | `versions.rs::which` and what it calls       | `manage_failure_reply`, exit 1                                          | `winter: cannot locate <role>:`, with the version and its source file once one is selected           |
| Management `CaptureError`                            | `main.rs`, `capture.rs::xdg_homes`           | `manage_capture_failure_reply`                                          | `winter: cannot <action> [<role>]:`, the action being `locate`, `list`, `inspect`, `use` or `update` |
| `ListError`, an invalid listed entry                 | `versions.rs::list_local`                    | `inventory_reply`, exit 1, keeping every other row                      | `winter: cannot list <role>:`, or `winter: cannot list <role> <version>:`                            |
| `AvailableError`                                     | `versions.rs::list_available`                | `available_reply`, exit 1, nothing on stdout                            | `winter: cannot list <role>:`, naming the repository and page of a catalog failure                   |
| `DispatchError` of a role, an invalid selected entry | `versions.rs::current`                       | `current_reply`, exit 1, an `invalid` row, keeping every other role     | `winter: cannot inspect <role>:`, or `winter: cannot inspect <role> <version>:`                      |
| `ChangeError`, from `use`                            | `versions.rs::use_default`                   | `use_reply`, exit 1, nothing on stdout                                  | `winter: cannot use <role> [<version>]:`, with the listing to inspect, a retry or an install         |
| `ChangeError`, from `update`                         | `versions.rs::update_defaults`               | `update_reply`, exit 1, keeping every other row                         | `winter: cannot update <role> [<version>]:`, with the same recoveries                                |

A `DispatchError::NoSelection` gains a line naming `winter use <role> <version>`, which selects an installed version.
Before a modern replacement, or before its failure, `launch_notice` renders each fetch warning, then `winter: saved
<role> <version> as your default` and any uncertain durability of that save; `main.rs` writes it once to stderr and does
not replace the process when that write fails. A `DispatchError::NotCached`, and an install failing with
`SourceError::Offline`, gain a line naming the exact `winter install <role> <version>` that fills the cache searched;
offline it says to run it without `--offline` or `WINTER_OFFLINE`. Outside a rehearsal, the command unsets the role's
release repository variable when the snapshot holds that key, whatever its value; a rehearsal's command keeps it.

The exit code of each variant is in its renderer, and `main.rs` changes it in two cases. A stream failure exits 1: a
reply it cannot write, or a verbose line it cannot write, which ends the launch with nothing more
(`main.rs::unwritten`), or the pre-replacement notice of a modern dispatch or `run`. A `LegacyError::Sync` whose
synchronizer was signalled is rendered like any other, and the launcher then ends by that signal, provided the reply was
written.

## Wiring and configurations

- `winter-platform` is declared once, in `[workspace.dependencies]`.
- The `dev-sample` feature chains from `winter` and `winter-test-harness` to `winter-platform`.
- Production builds omit the feature and contain no sample. Development builds enable it. The driver builds both under
  `target/verification/<configuration>`.

## Conventions

- `cli.rs::command` builds the clap `Command`. `install`, `which`, `list`, `use`, `current`, `update`, `run`,
  `uninstall`, `help` and `context` are its registered subcommands, names no legacy command has; `which`, `list`, `use`,
  `current` and `update` are a `Request::Manage` and `run` a `Request::Run`, whose parser reads only the tokens before
  the first `--`. The component groups appear in its help template as text only, because a registered subcommand would
  be parsed by clap instead of passed on unread; its version and help groups read each summary from the registered
  command. Legacy forwarding and `init` are described by the `legacy` guide of `winter context`, not by help.
- `cli.rs::classify` is the one parser. It discards argv[0] and leaves each route's tail unread; the raw `sample` tail
  never reaches clap.
- `crates/cli/build.rs` exports the compile target, which `main.rs` injects into dispatch. It also adds the ad-hoc
  codesign link argument when the target is `x86_64-apple-darwin`.
- `CliIdentity.version` comes from `winter`'s `CARGO_PKG_VERSION`. It never comes from platform metadata, argv[0] or the
  working directory.

## Composition root

The CLI crate wires the platform to the process.

To change any of this, follow [changes.md](./changes.md).
