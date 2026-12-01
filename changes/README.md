# Change notes

A change a user would notice carries a change note, committed in the same pull request. `cargo dev notes check`, part of
`cargo dev check`, validates every file here.

## Where a note goes

Write a new note as `unreleased/<id>.md`, creating the directory if it is absent. It exists only while it holds a note.
A note a release has carried is in that release's `<X.Y.Z>/` directory, and each such directory has a `## X.Y.Z` section
in `CHANGELOG.md`. `cargo dev notes cut X.Y.Z` moves the unreleased notes there and writes that section. No other file
belongs under `changes/`.

The `<id>` is the file name without `.md`. It matches `^[a-z0-9]+(-[a-z0-9]+)*$`, is at most 60 characters, and is
unique across all of `changes/`.

## Format

```markdown
---
kind: changed # required: added | changed | deprecated | removed | fixed | security
breaking: true # optional, default false; true only on changed or removed
---

`winter --version` prints the full prerelease version, including its `-rc.N` suffix.

## Upgrade

Scripts that compare the version string to `X.Y.Z` must accept a prerelease suffix.
```

- The frontmatter holds `kind` and optionally `breaking`, one unquoted value per line, and no other field.
- The body is one to three sentences on what is now true for the user, naming the command, flag, or file they would
  recognise.
- `## Upgrade` says what the user must do. It is required when `breaking: true` or `kind: removed`, and is the only
  heading allowed.
- A note is copied into `CHANGELOG.md` beside the others, so the body does not open with a list, links use full URLs
  written inline with no reference definitions, and code blocks are fenced.

## Released notes

A released note's id, directory, and frontmatter never change, and it is never deleted. Its body may be corrected.
