# Verifiability matrix

Run every command from the checkout root after `./scripts/bootstrap-dev.sh`.

## Launcher help examples

`cargo dev test unit --configuration production --filter help_example` walks the launcher command tree and uses the
shared checker's `example_invocations` via Python 3 for the final `Examples:` section, including optional prompts and
active continuations. It passes the original argv to `classify` and checks the route against the advertising command,
including the target role and forwarded arguments for tool help. Cases cover quoting, conflicting choices and valid
commands on the wrong route. This checks shell word splitting without shell expansion, dispatch or validation of
forwarded arguments by the tool.

Without a configured parser, the shared CLI style checker cannot establish that example argv parses. It compares usage
statically and never invokes the CLI with example operands. `winter:cli-style` verifies neither a `.winterrc` nor a
`.winter/config.toml` ancestor allows a probe to start. Use a temporary root outside both trees. The
[isolation settings](../tooling/development.md) redirect known services and proxies. Only the separate network namespace
run proves network independence; normal CI does not block a program that ignores those settings.

## Commands

| ID                            | Command                                                                  | Scope                                                                                                                  |
| ----------------------------- | ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------- |
| `winter:check`                | `cargo dev check`                                                        | Every gate below, notices and generated-workflow freshness, build, the CLI style check, tests.                         |
| `winter:format-check`         | `cargo dev format`                                                       | rustfmt, dprint (Markdown, JSON, TOML, workflow YAML, scripts).                                                        |
| `winter:lint`                 | `cargo dev lint`                                                         | Clippy (both configurations), rumdl, actionlint, per-script `bash -n`.                                                 |
| `winter:architecture`         | `cargo dev architecture`                                                 | Dependency allowlist and its self-tests.                                                                               |
| `winter:notes-check`          | `cargo dev notes check`                                                  | Change notes and released `CHANGELOG.md` sections.                                                                     |
| `winter:notes-cut`            | `cargo dev notes cut X.Y.Z`                                              | Move unreleased notes into `changes/X.Y.Z/` and write the release's section; release step, not part of `winter:check`. |
| `winter:notes-owed`           | `cargo dev notes owed origin/master HEAD`                                | Change notes the branch's commits owe; not part of `winter:check`.                                                     |
| `winter:build`                | `cargo dev build --configuration production`                             | Build the production CLI.                                                                                              |
| `winter:launcher-examples`    | `cargo dev test unit --configuration production --filter help_example`   | Original-argv classification and routing; see Launcher help examples above.                                            |
| `winter:cli-style`            | `cargo dev test unit --configuration production --filter conformance`    | `scripts/cli-conformance.py` against its fixture CLI; `winter:check` also runs it on the launcher, nothing skipped.    |
| `winter:release-scripts-test` | `cargo dev test unit --configuration production --filter release::tests` | The `scripts/release-*.sh` checks against fixture repositories, archives and stubs.                                    |
| `winter:unit-test`            | `cargo dev test unit --configuration production`                         | Unit and library doctests.                                                                                             |
| `winter:component-test`       | `cargo dev test component --configuration production`                    | In-process facade.                                                                                                     |
| `winter:service-test`         | `cargo dev test service --configuration production`                      | Built executable and isolated runtime.                                                                                 |
| `winter:sample-test`          | `cargo dev test service --configuration development`                     | Built development CLI and sample.                                                                                      |

Code gated by `dev-sample` is also run in the matching tier with `--configuration development`. `winter:check` runs both
configurations. To run one dispatch subject alone, see [Dispatch tests](../standards/testing.md#dispatch-tests).

## Manual testing

Steps are in [exercises.md](./exercises.md).

### `winter:manual`

Production artifact selection, isolation, wrapper behavior, dispatch, installation and version management. Setup:
bootstrapped checkout with Python 3. Success: help and version print, production `sample` exits 2, cached and legacy
stand-ins are dispatched or refused as described, the target probe and uncached refusal run with `--offline` and name
the online install, an invalid `WINTER_OFFLINE` exits 2, no decoy marker appears, and a fork's and the official stand-in
release each install from a loopback source and run from their own cache home. Role-only install follows the selection
without a request, offline explicit latest is refused without one, and online explicit latest fetches the highest stable
release into the official cache and names the selection that still picks another version. Offline and online exact
installs sweep only matching removal staging without following a link to an outside-cache decoy; offline makes no
request and online fetches the absent entry. See [the production exercise](./exercises.md#production-terminal-exercise)
and [the install exercise](./exercises.md#install-exercise). The [uninstall exercise](./exercises.md#uninstall-exercise)
additionally checks protected selections, offline removal, idempotence and preservation of a sibling target and
selection files. In the install exercise, an offline `run` from the reported rehearsal home runs only the fork or
refuses a miss without fetching. In fresh homes, installation leaves no selection; first online use saves the stable
default. Verify offline reuse and refusals, inventory and executable path, a one-off with unchanged default, check
without installation, update, switch back and protected removal.

### `winter:manual-cache-upgrade`

Use the bootstrapped checkout, Python 3 and a disposable cache in the
[cache upgrade exercise](./exercises.md#cache-upgrade-exercise). Success: a linked entry fails dispatch with exit 126
and exact install without a request, both naming it, and after the link is moved aside the recreated and reinstalled
entries install and dispatch.

### `winter:manual-sample`

The development sample handoff. Setup: bootstrapped checkout, interactive shell. Success: the JSON line, exit codes and
process ancestry match. See [the sample exercise](./exercises.md#development-sample-exercise).

### `winter:manual-gates`

The gates on the final tree. Setup: bootstrapped checkout. Success: `cargo dev check` exits 0, and each injected failure
names the right operation. See [the gate exercise](./exercises.md#gate-exercise).

### `winter:manual-ci`

Setup: pushed branch and `gh`. Success: both Linux jobs pass on pull requests and `master` pushes, with `notes-owed` on
pull requests only. Only `release/**` pushes and manual runs add both Macs. Mac-only faults can reach `master`; verify
all four jobs before each release tag. See [the CI exercise](./exercises.md#ci-exercise).

### `winter:manual-release-rehearsal`

The whole release workflow, on real runners, before a real tag. Setup: a public fork with Actions enabled, a separate
clone of it, and `gh`. Success: a candidate and its promotion publish verified releases, and a mismatched tag and a
`dev-sample` build publish nothing. Run it after changing the release workflows, scripts or `dist-workspace.toml`. See
[the rehearsal](./exercises.md#release-rehearsal-wintermanual-release-rehearsal).

### `winter:manual-context-eval`

Cold-agent discovery and behavior of this context. Setup: fresh foreground agents. Success: each scenario is reported
reached and behaved. See [the evaluation](./exercises.md#cold-agent-context-evaluation).

### `winter:manual-context-references`

Every route in this context. Setup: none. Success: every leaf is reached and nothing refers to an extension. See
[the references exercise](./exercises.md#context-references-exercise-wintermanual-context-references).

## Tools

| ID             | Command                       | Purpose                                               |
| -------------- | ----------------------------- | ----------------------------------------------------- |
| `tool:cli`     | `./scripts/winter-cli --help` | Run this checkout's CLI from any directory.           |
| `tool:sample`  | `cargo dev sample -- inspect` | Development-only demonstration of the sample handoff. |
| `tool:notices` | `cargo dev notices`           | Rewrite `THIRD-PARTY-NOTICES.md`.                     |
