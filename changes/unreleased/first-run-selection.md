---
kind: changed
breaking: true
---

`winter workspace`, `winter hub` and `winter runner` now fetch and verify a selected release that is missing from the
cache before running it. With no selection at all, the first invocation installs the latest stable release, saves it as
your user default, says so on stderr with `winter: saved <role> <version> as your default`, and later invocations run
that release offline without checking for newer ones.

## Upgrade

Scripts that relied on dispatch never contacting a release source or writing your configuration must pass `--offline`
before the command or export `WINTER_OFFLINE=1`: a missing selected release then fails naming the exact `winter install
<role> <version>` to run, and a role with no selection fails naming `winter use <role> <version>` instead of saving a
default.
