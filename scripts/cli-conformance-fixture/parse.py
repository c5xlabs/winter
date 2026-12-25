#!/usr/bin/env python3
"""Report the selected fixture command for the example tests."""

import sys

args = sys.argv[1:]
if args[:1] == ["--is-group"]:
    sys.exit(0 if args[1:] in ([], ["thing"]) else 1)
if args[:1] == ["copy"] and args[1:] not in (
    ["--dry-run", "one", "two"], ["one", "two"], ["one", "two\\"], ['$`\\q"\\', ""], ["a # b", "hash#tag"], ["a #  b", "hash#tag"],
):
    sys.exit(f"unexpected copy arguments: {args!r}")
print("thing list" if args[:2] == ["thing", "list"] else args[0])
