---
kind: added
---

`winter run <role> <version> -- [<args>...]` runs exactly that release of `workspace`, `hub` or `runner` with every
argument after `--` unchanged, whatever version is selected, and saves no selection. A release that is not cached is
fetched from the official repository first, or, offline, refused with exit 127 and the `winter install` command that
fetches it.
