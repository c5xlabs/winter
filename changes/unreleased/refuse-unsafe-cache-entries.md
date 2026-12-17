---
kind: changed
breaking: true
---

`winter install` and `winter workspace`, `hub` or `runner` now refuse a symlink anywhere below the cache home, including
in `<cache_home>/winter/versions`. They also refuse a cached release whose `component.toml` or component executable is
missing or unusable, and `winter install` never overwrites such an entry.

## Upgrade

Move the outermost link, or the bad entry, aside without changing its destination, then run `winter install <role>
<version>` for that exact release.
