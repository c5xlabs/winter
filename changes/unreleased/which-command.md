---
kind: added
---

`winter which <role>` prints the absolute path of the executable that `winter <role>` would run, exactly as dispatch
names it, followed by a line feed. It reads only the effective selection and the cache, and never installs, fetches or
runs anything. A role that is unselected, not cached, or whose selection or cache entry is invalid or unreadable exits 1
with `winter: cannot locate <role>` on stderr and nothing on stdout.
