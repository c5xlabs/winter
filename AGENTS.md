# winter

The Winter platform CLI launcher: a Rust workspace whose public executable is `winter`.

- Run this checkout through `./scripts/winter-cli` or `cargo dev …`, never through an installed `winter`, which is the
  separate workspace tool.
- Run `cargo dev check` before pushing.
- Read [context/index.md](./context/index.md) before implementing, reviewing code, or reviewing architecture.

| Task                                                                        | Read                                                               |
| --------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| Understand, implement, plan, set up, verify, or review code or architecture | [context/index.md](./context/index.md)                             |
| Run this checkout's CLI, its sample or its tests                            | [context/tooling/development.md](./context/tooling/development.md) |
| Cut, promote, or diagnose a release                                         | [context/tooling/releasing.md](./context/tooling/releasing.md)     |
| Land a change                                                               | [CONTRIBUTING.md](./CONTRIBUTING.md)                               |
| Write a change note, or tell whether one is owed                            | [changes/README.md](./changes/README.md)                           |
