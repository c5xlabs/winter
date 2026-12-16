---
kind: deprecated
---

Winter still follows symlinks below `<cache_home>/winter/versions`, but a future release will refuse them. This includes
the `<role>/<version>/<target>` directories, `component.toml` and the component executable.

## Upgrade

Move the outermost link aside without changing its destination. Recreate the path with real directories and restore the
same release with a regular manifest and a regular executable with execute permission, or run `winter install <role>
<version>` for that exact release.
