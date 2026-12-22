---
kind: changed
---

`winter use` and other edits to user defaults now keep the lock file in the cache. If the cache is at or below the
configuration directory, Winter locks that directory without creating a lock file. Winter ignores any old
`config.toml.lock` beside your configuration.
