# Testing

This file owns where each test lives. For the tier rules, see `wctx:test-tiers` and `wctx:tests-follow-the-subject`. For
process fixtures, see `winter-context:/standards/testing/process-fixtures.md`.

| Tier      | Location                                        | Subject                                                                                                                                           |
| --------- | ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| Unit      | Inline `#[cfg(test)] mod tests` beside the code | Package internals, binary units and doctests                                                                                                      |
| Component | `crates/test-harness/tests/component.rs`        | The platform facade in process, with controlled port doubles (`Process`, `ConfigFiles`) and stub synchronizer executables; never launches the CLI |
| Service   | `crates/test-harness/tests/service.rs`          | Built executables through `RuntimeFixture`, `invoke` and `start`; run only through the driver                                                     |

- Shared fixtures live in the `winter-test-harness` library and are never copied between suites.
- Overlapping or held launches use the harness's `start` handle, and a venv lease is held only by a launched process: a
  lock taken in the test process is copied into other tests' forks.
- Production code never depends on the harness.
- Focus a run with `--filter TEXT`, for example `cargo dev test service --configuration development --filter
  executable_help_and_version`. A filter can match no tests, so report what matched.

## Dispatch tests

A dispatch test never runs an installed `winter`, the Python workspace CLI, a released component or a real `uv`, and
never reads a selection, pin or cache outside its own fixture tree. Stand-ins take their place:

| Stands in for                     | Fixture                                                                                              |
| --------------------------------- | ---------------------------------------------------------------------------------------------------- |
| The host directories of a launch  | `RuntimeFixture::invocation`: `cwd`, `HOME`, the XDG directories, `TMPDIR` and `PATH` in one tree    |
| A cached component release        | `write_cached_component`, with a `StandIn`                                                           |
| A legacy workspace or source tree | `write_legacy_source` and `enable_legacy`                                                            |
| `uv`                              | `write_stub_uv` (a script ending as `UvEnd` says) or `write_linked_uv` (the process fixture)         |
| The launched component or Python  | `winter-process-fixture` linked under the program's name, steered by `Control`, reporting a `Record` |

- Call `assert_no_ancestor_selection` on a fixture tree before dispatching from it; the service suite's `isolated()`
  does. It fails when a `.winterrc` or `.winter/config.toml` above the tree would be read.
- A component test builds `DispatchEnv` or `LegacyEnv` itself, so nothing comes from the test process's environment.
  Selection and cache cases read an in-memory `ConfigFiles`, except the no-write case, which reads a temporary tree
  through a `HostFiles` confined to it; `legacy_launch` runs `HostLegacySetup` in a temporary tree with a stub `uv`.
- Put a decoy `winter` on the fixture `PATH` where a fallback would find it, and assert it never ran.

The dispatch cases by subject:

| Subject                                                               | Tier      | Location                                                         |
| --------------------------------------------------------------------- | --------- | ---------------------------------------------------------------- |
| Routing of tokens                                                     | Unit      | `cli.rs`, `tests::classification`                                |
| Capture per route, the verbose line, the signalled ending             | Unit      | `crates/cli/src/main.rs`                                         |
| Legacy selection and the order of setup effects                       | Unit      | `legacy.rs`, `tests` and `tests::preparation`                    |
| Venv freshness, stamp and lease states                                | Unit      | `legacy/venv.rs`                                                 |
| Synchronizer lookup, signal forwarding and reaping                    | Unit      | `legacy/uv.rs`                                                   |
| Version selection across pin, `.winterrc` and user default            | Component | `component.rs`, `selection`                                      |
| Cached release, manifest faults, no fallback and no write             | Component | `component.rs`, `dispatch`                                       |
| Legacy setup through `HostLegacySetup` to the process port            | Component | `component.rs`, `legacy_launch`                                  |
| XDG derivation and capture failures                                   | Component | `component.rs`, `capture`                                        |
| The built launcher on each route, closed streams, timeouts            | Service   | `tests/service/dispatch.rs`                                      |
| What survives the replacement: PID, inputs, streams, exit, signals    | Service   | `tests/service/handoff.rs`                                       |
| `UnixProcess` across a real replacement                               | Service   | `tests/service/process_adapter.rs`                               |
| Overlapping launches, cancelled synchronization, what a launch writes | Service   | `tests/service/legacy_leases.rs`                                 |
| The stand-ins themselves                                              | Service   | `tests/service/stand_ins.rs`                                     |
| Production rejecting `sample`; the development sample handoff         | Service   | `service.rs`: `production_rejects_commands_and_decoys`, `sample` |

The commands are in [the matrix](../verification/matrix.md#focused-dispatch-runs). A subject without a row there runs
with its tier and a `--filter` on its module or test name.
