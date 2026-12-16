---
kind: added
---

`winter install <role> <version>` fetches a `workspace`, `hub` or `runner` release into the version cache, and bare
`winter install` fetches every selected version. To rehearse an explicitly named version from a fork, set
`WINTER_<ROLE>_RELEASE_REPO` to `owner/repo`; that release is cached apart from the official one.
