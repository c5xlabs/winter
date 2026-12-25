#!/usr/bin/env python3
"""Report the selected fixture command for the mixed-parent example tests."""

import sys

args = sys.argv[1:]
print("thing list" if args[:2] == ["thing", "list"] else args[0])
