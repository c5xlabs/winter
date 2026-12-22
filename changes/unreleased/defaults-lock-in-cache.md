---
kind: changed
---

`winter use` and other edits to user defaults now keep the lock file in the cache. If the cache is read-only or at or
below the configuration directory, Winter can lock the configuration directory alone. Winter ignores any old
`config.toml.lock` beside your configuration.
