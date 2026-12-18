---
kind: added
---

`winter current` shows, for each role, the version that would run from the current directory, the pin, `.winterrc` or
user default file that selected it, and whether it is installed or missing; a role with no selection says that its first
online run resolves the latest stable release. An invalid selection or cache entry is reported as `invalid` with its
reason and exits 1 without hiding the other roles. It works offline and never installs, runs or saves anything.
