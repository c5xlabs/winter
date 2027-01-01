---
kind: changed
---

`winter use` and other edits to user defaults normally keep the lock file in the cache. If the resolved `winter/` cache
directory is read-only or lies at or below the configuration directory, Winter can lock the configuration directory
alone. Winter ignores any old `config.toml.lock` beside your configuration.
