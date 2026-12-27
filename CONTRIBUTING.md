# Contributing

## Read first

- [context/index.md](./context/index.md): planning, writing, or reviewing a change
- [context/tooling/development.md](./context/tooling/development.md): setting up a checkout, or running its commands
- [changes/README.md](./changes/README.md): landing a change a user would notice, which may owe a change note

## Delivery

- **Landing**: pull request, with bypass. The fleet and everyone else open a pull request; maintainers may also push to
  `master` directly, which keeps small fixes quick.
- **History**: merge commits for the fleet's pull requests, which keep the exact commits its checks ran on. A
  maintainer's own changes land as merge commits or rebased. GitHub does not protect `master`.
- **Required checks**: none enforced by GitHub. Wait for both Linux checks and `notes-owed` on every pull request. Only
  pushes to `master` (Linux) and `release/**` (Linux and macOS) trigger `check`. Manual runs include both Macs. Mac-only
  faults can reach `master`, so [check both Macs before tagging](./context/tooling/releasing.md#before-each-tag). Before
  pushing to `master` directly, run `cargo dev check` and `cargo dev notes owed origin/master HEAD`.

## Commit messages

Conventional Commits with a scope: the crate changed, such as `platform` or `test-harness`, or the area, such as
`install`, `release`, or `context`.

## Checks

A change passes the verification methods in [context/verification/matrix.md](./context/verification/matrix.md) before it
lands.
