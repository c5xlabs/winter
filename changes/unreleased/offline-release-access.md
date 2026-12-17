---
kind: changed
breaking: true
---

`winter --offline <command>`, or `WINTER_OFFLINE=1`, keeps `winter install` and component dispatch from contacting any
release source: a cached release still installs and runs, and a missing one fails naming the `winter install <role>
<version>` to run online. Without the flag, any `WINTER_OFFLINE` value other than empty, `0` or `1` now stops `winter
install` and `winter workspace`, `hub` or `runner` with exit 2 and `winter: invalid WINTER_OFFLINE; use 0 or 1`.

## Upgrade

Scripts that need cached-only dispatch or install pass `--offline` before the command or export `WINTER_OFFLINE=1`.
Unset `WINTER_OFFLINE` or set it to `0` wherever it holds another value. A legacy command line carrying `--offline`
among the leading `-v`, `--verbose` and `--offline` options now runs without it; pass that option after the legacy
command name instead.
