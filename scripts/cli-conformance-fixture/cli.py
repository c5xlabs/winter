#!/usr/bin/env python3
"""A small CLI that prints canned help, for testing scripts/cli-conformance.py.

usage: cli.py VARIANT [ARG]...

VARIANT 'pass' follows the command-line style; every other variant breaks one assertion of
the check, as VARIANTS below says. The CLI acts on nothing: a command that would act prints
'acted' and exits 0.
"""

import difflib
import sys

ROOT = """Try the conformance check on a small CLI

Usage: fake [OPTIONS] <COMMAND>

Things:
  thing    Manage things one at a time
  copy     Copy a thing to another place

Help:
  help     Show the help of a command
  context  Read built-in guides by topic

Options:
  -v, --verbose  Report what fake does on stderr
  -h, --help     Print help
  -V, --version  Print version

Run 'fake <COMMAND> --help' for a command's details.
"""

THING = """Manage things one at a time

Usage: fake thing <COMMAND>

Commands:
  list  List every thing
  get   Print one thing

Options:
  -h, --help  Print help
"""

THING_LIST = """List every thing

Usage: fake thing list [OPTIONS]

Options:
      --json  Print the result as one JSON document
  -h, --help  Print help
"""

THING_GET = """Print one thing

Usage: fake thing get <NAME>

Arguments:
  <NAME>  The thing to print

Options:
  -h, --help  Print help

For guidance, run 'fake context things'.
"""

COPY = """Copy a thing to another place

Copies nothing that already exists at the destination.

Usage: fake copy [OPTIONS] <FROM> <TO>

Arguments:
  <FROM>  The thing to copy
  <TO>    Where to copy it

Options:
      --dry-run  Report what would change, and change nothing
  -h, --help     Print help

Examples:
  fake copy --dry-run one two
  fake copy one two
"""

HELP = """Show the help of a command

Usage: fake help [COMMAND]...

Arguments:
  [COMMAND]...  The command whose help to print

Options:
  -h, --help  Print help

Examples:
  fake help thing get
"""

CONTEXT = """Read built-in guides by topic

Usage: fake context [TOPIC]

Arguments:
  [TOPIC]  The guide to print, or topics to list every guide

Options:
  -h, --help  Print help
"""

TOPICS = {
    "things": ("Working with things", "# Things\n\nA thing is a thing.\n"),
    "variables": ("Setting a variable fake reads", "# Variables\n\nNone.\n"),
    "exit-codes": ("Telling what an exit code means", "# Exit codes\n\n0, 1 and 2.\n"),
}

# Each command path: its help, its subcommands or arity, and its options.
TREE = {
    (): {"help": ROOT, "commands": ["thing", "copy", "help", "context"], "options": ["--verbose", "-v"]},
    ("thing",): {"help": THING, "commands": ["list", "get"], "options": []},
    ("thing", "list"): {"help": THING_LIST, "arity": 0, "options": ["--json"]},
    ("thing", "get"): {"help": THING_GET, "arity": 1, "options": []},
    ("copy",): {"help": COPY, "arity": 2, "options": ["--dry-run"]},
    ("help",): {"help": HELP, "arity": 99, "options": []},
    ("context",): {"help": CONTEXT, "arity": 1, "options": []},
}


def variant(name):
    """Applies the variant's departure from the style to TREE and TOPICS."""
    behaviour = {"short-help": None, "errors": "shared", "bare-group": "help"}
    edit = lambda path, old, new: TREE[path].__setitem__("help", TREE[path]["help"].replace(old, new))
    if name == "pass":
        pass
    elif name == "help-forms":
        behaviour["short-help"] = ("thing", "list")
    elif name == "help-parts":
        edit(("copy",), "Copies nothing that already exists at the destination.\n\n", "")
        edit(("copy",), "\nExamples:", "\nCopies nothing that already exists at the destination.\n\nExamples:")
    elif name == "root-variables":
        edit((), "Report what fake does on stderr", "Report what fake does on stderr, as FAKE_DEBUG does")
    elif name == "command-groups":
        text = TREE[()]["help"]
        things = "Things:\n  thing    Manage things one at a time\n  copy     Copy a thing to another place\n\n"
        helps = "Help:\n  help     Show the help of a command\n  context  Read built-in guides by topic\n\n"
        TREE[()]["help"] = text.replace(things + helps, helps + things)
    elif name == "summaries":
        edit(("thing",), "List every thing\n", "List every thing.\n")
        edit(("thing", "list"), "List every thing\n", "List every thing.\n")
    elif name == "option-text":
        edit(("thing", "get"), "  <NAME>  The thing to print", "  <NAME>")
    elif name == "examples":
        edit(("copy",), "\nExamples:\n  fake copy --dry-run one two\n  fake copy one two\n", "")
    elif name == "examples-parse":
        edit(("copy",), "  fake copy one two\n", "  fake copy one two three\n")
    elif name == "common-options":
        edit(("thing", "get"), "  -h, --help  Print help", "  -h, --help  Show this help")
    elif name == "context":
        del TOPICS["exit-codes"]
    elif name == "errors":
        behaviour["errors"] = "clap"
    elif name == "bare-help":
        behaviour["bare-group"] = "error"
    else:
        sys.exit(f"cli.py: unknown variant '{name}'")
    return behaviour


def fail(behaviour, path, message, tips=()):
    usage = next(line for line in TREE[path]["help"].splitlines() if line.startswith("Usage:"))
    if behaviour["errors"] == "clap":
        sys.stderr.write(f"error: {message}\n\n{usage}\n\nFor more information, try '--help'.\n")
    else:
        sys.stderr.write(f"error: {message}\n")
        if tips:
            sys.stderr.write("tip: did you mean " + " or ".join(f"'{tip}'" for tip in tips) + "?\n")
        sys.stderr.write(f"{usage}\nFor help, run '{' '.join(('fake',) + path)} --help'.\n")
    sys.exit(2)


def close(word, names):
    return difflib.get_close_matches(word, names, n=3, cutoff=0.6)


def print_help(behaviour, path, short=False):
    text = TREE[path]["help"]
    if short and behaviour["short-help"] == path:
        text += "\nShort help says a little more.\n"
    sys.stdout.write(text)
    sys.exit(0)


def resolve(behaviour, args):
    """Walks the tree; returns the command path, its positional values and its help flag."""
    path, values, help_flag = (), [], None
    for arg in args:
        node = TREE[path]
        if arg in ("-h", "--help"):
            help_flag = arg
            continue
        if arg.startswith("-"):
            options = node["options"] + ["--help", "-h"] + (["--version", "-V"] if not path else [])
            if arg not in options:
                fail(behaviour, path, f"unknown option '{arg}'", close(arg, options))
            continue
        if "commands" in node:
            if arg not in node["commands"]:
                fail(behaviour, path, f"unknown command '{arg}'", close(arg, node["commands"]))
            path += (arg,)
            if path in (("help",), ("context",)):
                return path, None, None
            continue
        values.append(arg)
        if len(values) > node["arity"]:
            fail(behaviour, path, f"unexpected argument '{arg}'")
    return path, values, help_flag


def main(argv):
    if not argv:
        sys.exit("usage: cli.py VARIANT [ARG]...")
    behaviour = variant(argv[0])
    args = argv[1:]
    if args[:1] == ["help"]:
        rest = args[1:]
        if any(arg in ("-h", "--help") for arg in rest) or rest == ["help"]:
            print_help(behaviour, ("help",))
        if rest and rest[0] in TOPICS:
            fail(behaviour, ("help",), f"'{rest[0]}' is a guide; run 'fake context {rest[0]}'")
        path, _, _ = resolve(behaviour, rest)
        print_help(behaviour, path)
    if args[:1] == ["context"]:
        rest = args[1:]
        if rest in (["-h"], ["--help"]):
            print_help(behaviour, ("context",), short=rest == ["-h"])
        if not rest:
            sys.stdout.write("# Guides\n\nRun 'fake context topics' to list them.\n")
        elif rest == ["topics"]:
            for topic, (when, _) in TOPICS.items():
                sys.stdout.write(f"{'fake context ' + topic:<24}  {when}\n")
        elif rest[0].startswith("-"):
            fail(behaviour, ("context",), f"unknown option '{rest[0]}'", close(rest[0], ["--help"]))
        elif rest[0] in TOPICS:
            sys.stdout.write(TOPICS[rest[0]][1])
        else:
            fail(behaviour, ("context",), f"unknown topic '{rest[0]}'", close(rest[0], list(TOPICS)))
        sys.exit(0)
    if args in (["-V"], ["--version"]):
        sys.stdout.write("fake 1.0.0\n")
        sys.exit(0)
    path, values, help_flag = resolve(behaviour, args)
    if help_flag:
        print_help(behaviour, path, short=help_flag == "-h")
    if "commands" in TREE[path]:
        if path and behaviour["bare-group"] == "error":
            fail(behaviour, path, "a command is required")
        print_help(behaviour, path)
    sys.stdout.write("acted\n")


if __name__ == "__main__":
    main(sys.argv[1:])
