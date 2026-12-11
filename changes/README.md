# Change notes

A change a user would notice carries a change note, committed in the same pull request. `cargo dev notes check`, part of
`cargo dev check`, validates every file here. Anyone landing a change reads [the format](#format) and
[when a note is owed](#when-a-note-is-owed); `cargo dev notes cut` belongs to the release procedure in
`context/tooling/releasing.md`.

## When a note is owed

Every pull request runs `cargo dev notes owed <base> <head>` over its commits:

- A `feat`, `fix`, or `perf` commit owes at least one note added in the range, unless it carries the trailer
  `Change-Note: none`. Git reads it only from the message's last paragraph, and only when that paragraph holds nothing
  but `Key: value` lines, so put a line such as `Closes #N` in an earlier paragraph.
- A commit marked breaking, by `type!:` or a `BREAKING CHANGE:` footer, owes an added note with `breaking: true`.
  `Change-Note: none` does not waive it. The footer opens its own paragraph or follows other footer lines.
- Changing a [released note](#released-notes) beyond its body fails.

"Added" means an id that the merge base of `<base>` and `<head>` does not have and `<head>` does. One note satisfies
every commit of the range that owes one.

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
