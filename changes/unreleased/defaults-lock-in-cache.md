---
kind: changed
---

`winter use` and other edits to user defaults now keep the lock file in the cache. If the cache and configuration
directories coincide, Winter locks the directory without creating a lock file. Winter ignores any old `config.toml.lock`
beside your configuration.
