---
kind: added
---

`winter use <role> <version>` and `winter use <role> latest` install the release if needed and save its exact version as
your user default for that role; `winter use <role> --clear` removes it. Only your user configuration changes, and
Winter names any workspace pin or `.winterrc` that still selects another version; a cached exact version can be set
offline.
