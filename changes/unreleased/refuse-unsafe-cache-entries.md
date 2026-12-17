---
kind: changed
breaking: true
---

`winter install` and `winter workspace`, `hub` or `runner` now refuse a cached release reached through a symlink below
the cache home, on the way to its directory, `component.toml` or executable. They also refuse one whose `component.toml`
or executable is missing or unusable, and `winter install` never overwrites such an entry.

## Upgrade

Move the outermost link, or the bad entry, aside without deleting anything it points to, then run `winter install <role>
<version>` for that exact release.
