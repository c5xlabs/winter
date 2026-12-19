---
kind: added
---

`winter update [<role>]` installs each newer stable release and moves your user default to it, skipping roles without a
default; `--check` only reports what is available. Only your user configuration changes, and Winter names any workspace
pin or `.winterrc` that still selects another version.
