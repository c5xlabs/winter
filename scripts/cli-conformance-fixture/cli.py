#!/usr/bin/env python3
"""A small CLI that prints canned help, for testing scripts/cli-conformance.py.

usage: cli.py [--marker FILE] VARIANT [ARG]...

VARIANT 'pass' follows the command-line style. Each 'pass-…' variant follows it too, in a
form the check must accept; every other variant breaks one assertion of the check. The CLI
acts on nothing: a command that would act prints 'acted', appends its arguments to the file
named by --marker, if supplied, and exits 0.
"""

import difflib
import os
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

PROGRAM = "fake"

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


def add_big_group():
    """A group of eleven commands under headings, listed at the root."""
    names = [f"cmd{chr(ord('a') + i)}" for i in range(11)]
    rows = lambda chosen: "".join(f"  {n}  Run {n}\n" for n in chosen)
    TREE[("big",)] = {
        "help": "Run many commands\n\nUsage: fake big <COMMAND>\n\nReading:\n" + rows(names[:6])
        + "\nChanging:\n" + rows(names[6:9]) + "\nHelp:\n" + rows(names[9:])
        + "\nOptions:\n  -h, --help  Print help\n",
        "commands": names,
        "options": [],
    }
    for n in names:
        TREE[("big", n)] = {
            "help": f"Run {n}\n\nUsage: fake big {n}\n\nOptions:\n  -h, --help  Print help\n",
            "arity": 0,
            "options": [],
        }
    TREE[()]["commands"].insert(0, "big")
    TREE[()]["help"] = TREE[()]["help"].replace(
        "Things:\n", "Things:\n  big      Run many commands\n"
    )


def variant(name):
    """Applies the variant's departure from the style to TREE and TOPICS."""
    behaviour = {"short-help": None, "errors": "shared", "bare-group": "help", "loop": False, "broken-help": None, "isolation": False, "sleep": False, "error-stream": "stderr"}
    edit = lambda path, old, new: TREE[path].__setitem__("help", TREE[path]["help"].replace(old, new))
    if name == "pass":
        pass
    elif name in ("pass-option-action", "pass-zero-action", "missing-option-action", "missing-zero-action"):
        action = "fake thing [OPTIONS]" if name.endswith("option-action") else "fake thing"
        TREE[("thing",)]["bare-acts"] = True
        edit(("thing",), "Usage: fake thing <COMMAND>", f"Usage: {action}\n       fake thing <COMMAND>")
        TREE[("thing",)]["acts"] = True
        if name.startswith("pass-"):
            TREE[("thing",)]["help"] += "\nExamples:\n  fake thing\n"
    elif name == "pass-same-slots":
        edit(("copy",), "<FROM>", "<FILE>")
        edit(("copy",), "<TO>", "<FILE>")
    elif name in ("pass-action-group", "pass-group-action", "wrong-child", "action-group-no-example"):
        edit(("thing",), "Usage: fake thing <COMMAND>", "Usage: fake thing <PATTERNS>...\n       fake thing <COMMAND>")
        edit(("thing",), "Options:", "Arguments:\n  <PATTERNS>...  The things to manage\n\nOptions:")
        TREE[("thing",)]["acts"] = True
        if name == "pass-group-action":
            edit(("thing",), "<PATTERNS>...\n       fake thing <COMMAND>", "<COMMAND>\n       fake thing <PATTERNS>...")
        if name == "wrong-child":
            TREE[("thing",)]["help"] += "\nExamples:\n  fake thing list\n"
        if name.startswith("pass-"):
            TREE[("thing",)]["help"] += "\nExamples:\n  fake thing one\n"
    elif name == "pass-target-options":
        edit(("thing", "list"), "  -h, --help  Print help\n", "  -h, --help  Print help\n\nTarget options:\n      --at <PLACE>  The place to list\n")
        TREE[("thing", "list")]["options"].append("--at")
    elif name == "pass-wrapped-note":
        edit(("thing", "list"), "      --json  Print the result as one JSON document\n",
             "      --json  Print the result as one JSON document\n              [env: FAKE_JSON]\n")
    elif name in ("grouped-action-first", "grouped-child-first"):
        add_big_group()
        forms = ["fake big [OPTIONS]", "fake big <COMMAND>"]
        if name == "grouped-child-first":
            forms.reverse()
        edit(("big",), "fake big <COMMAND>", "\n       ".join(forms))
        TREE[("big",)]["help"] += "\nExamples:\n  fake big\n"
        TREE[("big",)]["bare-acts"] = True
        TREE[("big",)]["acts"] = True
        # Only a walk through the last custom heading can spot this mismatch.
        edit(("big", "cmdk"), "Run cmdk", "Changed summary")
    elif name == "pass-many-commands":
        add_big_group()
    elif name in ("comment-backslash", "comment-only-backslash", "escaped-backslash"):
        first = {
            "comment-backslash": "fake copy one two # note \\",
            "comment-only-backslash": "# note \\",
            "escaped-backslash": "fake copy one two\\\\",
        }[name]
        edit(("copy",), "  fake copy one two\n", f"  {first}\n  fake copy missing\n")
    elif name in ("expand-history", "pass-history", "expand-variable", "expand-glob", "expand-tilde", "expand-brace", "pass-dollar"):
        operand = {"expand-history": '"beta!z9a327"', "pass-history": "'beta!z9a327'",
                   "expand-variable": '"$PATTERNS"', "expand-glob": "beta/*", "expand-tilde": "~/file",
                   "expand-brace": "{a,b}", "pass-dollar": r"\$PATTERNS"}[name]
        edit(("copy",), "fake copy one two", f"fake copy {operand} two")
    elif name == "pass-shell-literals":
        edit(("copy",), "  fake copy one two\n",
             r'  fake copy "\$\`\q\"\\" ""' + "\n" + r"  fake copy 'a # b' hash\#tag" + "\n")
    elif name == "pass-quoted-continuation":
        edit(("copy",), "  fake copy one two\n", '  fake copy "a #\\\n  b" hash#tag\n')
    elif name in ("blank-continuation", "spaces-continuation", "pass-adjacent-preview"):
        gap = {"blank-continuation": "\n", "spaces-continuation": "   \n", "pass-adjacent-preview": ""}[name]
        edit(("copy",), "fake copy --dry-run one two", "fake copy one two \\\n" + gap + "    --dry-run")
    elif name == "pass-example-continuation":
        edit(("copy",), "  fake copy one two\n", "  fake copy one \\\n    two  # copies one to two\n")
    elif name == "pass-root-placeholder":
        edit((), "  -v, --verbose  Report", "      --config <CONFIG_FILE>  Read settings from CONFIG_FILE\n  -v, --verbose  Report")
        TREE[()]["options"].append("--config")
    elif name == "leaf-heading":
        edit(("copy",), "  -h, --help     Print help\n", "  -h, --help     Print help\n\nNotes:\n  two  Copies twice\n")
        edit(("thing", "list"), "  -h, --help  Print help\n", "  -h, --help  Print help\n\nNotes:\n  more  Lists more\n")
    elif name == "root-section":
        edit((), "  -V, --version  Print version\n", "  -V, --version  Print version\n\nExit codes:\n  0  Success\n")
    elif name == "alias-row":
        edit((), "  copy     Copy a thing to another place", "  copy, cp Copy a thing somewhere")
        edit((), "  copy, cp Copy", "  copy, cp  Copy")
    elif name == "underscore-row":
        TREE[("copy_it",)] = {"help": "Copy it.\n\nUsage: fake copy_it\n\nOptions:\n  -h, --help  Print help\n", "arity": 0, "options": []}
        TREE[()]["commands"].append("copy_it")
        edit((), "  copy     Copy a thing to another place\n", "  copy     Copy a thing to another place\n  copy_it  Copy it.\n")
    elif name == "example-program":
        edit(("copy",), "  fake copy one two\n", "  copy one two\n")
    elif name == "wrapped-summary":
        edit((), "  copy     Copy a thing to another place\n", "  copy     Copy a thing to another place\n           and then some\n")
    elif name == "markdown":
        edit(("copy",), "Copies nothing that already exists", "Copies **nothing** that already exists")
        edit(("copy",), "  <FROM>  The thing to copy", "  <FROM>  The `thing` to copy")
    elif name == "json-short":
        edit(("thing", "list"), "      --json  Print", "  -j, --json  Print")
    elif name == "pass-two-words":
        global PROGRAM
        PROGRAM = "winter fake"
        for node in TREE.values():
            node["help"] = node["help"].replace("fake ", "winter fake ").replace("'fake ", "'winter fake ")
    elif name == "pass-global-option-example":
        edit(("copy",), "  fake copy one two\n", "  fake -v copy one two\n")
    elif name == "pass-wrapped-description":
        edit(("thing", "get"), "  <NAME>  The thing to print\n", "  <NAME>  The thing to print, by its name as\n          <KIND>/<ID> or alone\n")
    elif name == "pass-remainder":
        edit(("copy",), "<FROM> <TO>", "<FROM> <TO>...")
        TREE[("copy",)]["remainder"] = True
    elif name in ("pass-leading-target", "pass-optional-target"):
        target = "<TARGET>" if name == "pass-leading-target" else "[TARGET]"
        edit(("thing",), "fake thing <COMMAND>", f"fake thing {target} <COMMAND>")
        TREE[("thing",)].update({"acts": True, "bare-acts": True})
    elif name in ("collision-fallback", "collision-exhausted"):
        prose = "tihng thnig thign thhing thiing thinng thingg tihngs thnigs thigns thinsg thhings thiings thinngs thinggs thingss"
        if name == "collision-exhausted":
            prose += " hlep hepl heelp hellp helpp"
        TOPICS["things"] = ("Working with things", "# Things\n\n" + prose + "\n")
        behaviour["errors"] = name
    elif name in ("four-tips", "two-tip-lines"):
        behaviour["errors"] = name
    elif name == "extra-required":
        edit(("copy",), "<FROM> <TO>", "<FROM> <TO> <SECOND>")
        edit(("copy",), "Arguments:\n", "Arguments:\n  <SECOND>  Another operand\n")
    elif name == "missing-shorts":
        edit((), "-h, --help", "    --help")
        edit((), "-V, --version", "    --version")
    elif name in ("internal-detail", "double-usage", "false-continuation"):
        behaviour["errors"] = name
    elif name == "wrong-error-node":
        behaviour["errors"] = "root"
    elif name == "example-role-value":
        edit(("copy",), "  fake copy one two\n", "  fake copy thing two --no-such-flag\n")
    elif name == "listed-help-fails":
        behaviour["broken-help"] = ("thing", "get")
    elif name == "orphan-row":
        TREE[("stray",)] = {"help": "Do a stray thing.\n\nUsage: fake stray\n\nOptions:\n  -h, --help  Print help\n", "arity": 0, "options": []}
        TREE[()]["commands"].append("stray")
        edit((), "<COMMAND>\n\n", "<COMMAND>\n\n  stray    Do a stray thing.\n\n")
    elif name == "lowercase-args":
        edit(("copy",), "<FROM> <TO>", "<from> <to>")
        edit(("copy",), "Arguments:\n  <FROM>  The thing to copy\n  <TO>    Where to copy it\n\n", "")
        edit(("copy",), "\nExamples:\n  fake copy --dry-run one two\n  fake copy one two\n", "")
    elif name == "bare-caps-args":
        edit(("copy",), "<FROM> <TO>", "FROM TO")
        edit(("copy",), "Arguments:\n  <FROM>  The thing to copy\n  <TO>    Where to copy it\n\n", "")
        edit(("copy",), "\nExamples:\n  fake copy --dry-run one two\n  fake copy one two\n", "")
    elif name == "common-first":
        edit(("thing", "list"), "  -h, --help  Print help\n", "      --all   List hidden things too\n  -h, --help  Print help\n")
        TREE[("thing", "list")]["options"].append("--all")
    elif name == "note-order":
        edit(("thing", "list"), "one JSON document\n", "one JSON document [default: x] [env: FAKE_ALL]\n")
    elif name == "no-version":
        edit((), "  -V, --version  Print version\n", "")
    elif name == "pass-global-value-option":
        edit((), "  -v, --verbose  Report", "      --at <PLACE>   Act at PLACE\n  -v, --verbose  Report")
        TREE[()]["options"].append("--at")
        edit(("copy",), "  fake copy one two\n", "  fake --at here copy one two\n")
    elif name == "pass-heading-punctuation":
        edit((), "Things:\n", "Day-to-day work:\n")
    elif name == "pass-markup-lookalike":
        edit(("thing", "get"), "  <NAME>  The thing to print\n", "  <NAME>  The thing to print, such as out/**; set the default to it later\n")
    elif name == "isolation":
        behaviour["isolation"] = True
    elif name == "exec-leaf":
        # A leaf that runs whatever it is given, with a command slot and text after its usage.
        TREE[("exec",)] = {
            "help": "Run a program\n\nUsage: fake exec <COMMAND>\n\nCommands:\n  Any program on PATH, with its arguments.\n\n"
            "Arguments:\n  <COMMAND>  The program to run\n\nOptions:\n  -h, --help  Print help\n",
            "arity": 99, "options": [], "acts": True,
        }
        TREE[()]["commands"].append("exec")
        edit((), "  copy     Copy a thing to another place\n", "  copy     Copy a thing to another place\n  exec     Run a program\n")
    elif name == "sleep":
        behaviour["sleep"] = True
    elif name == "subcommand-slot":
        edit(("thing",), "Usage: fake thing <COMMAND>\n\nCommands:", "Usage: fake thing <SUBCOMMAND>\n\nReading:")
        edit(("thing", "list"), "List every thing\n", "List every thing.\n")
    elif name == "root-action-operand":
        edit((), "Usage: fake [OPTIONS] <COMMAND>", "Usage: fake <FILE>\n       fake [OPTIONS] <COMMAND>")
        TREE[()]["acts"] = True
        TREE[()]["bare-acts"] = True
    elif name in ("pass-bare-first", "pass-bare-last"):
        forms = ["fake", "fake [OPTIONS] <COMMAND>"]
        if name == "pass-bare-last":
            forms.reverse()
        edit((), "Usage: fake [OPTIONS] <COMMAND>", "Usage: " + "\n       ".join(forms))
        TREE[()]["bare-acts"] = True
        TREE[()]["acts"] = True
    elif name in ("later-operands", "pass-later-operands"):
        edit(("thing",), "fake thing <COMMAND>",
             "fake thing [OPTIONS]\n       fake thing <FROM> <TO>\n       fake thing <COMMAND>")
        TREE[("thing",)]["acts"] = True
        TREE[("thing",)]["bare-acts"] = True
        if name == "pass-later-operands":
            edit(("thing",), "Options:", "Arguments:\n  <FROM>  Source\n  <TO>    Destination\n\nOptions:")
            TREE[("thing",)]["help"] += "\nExamples:\n  fake thing one two\n"
    elif name == "pass-root-preview":
        edit((), "Usage: fake [OPTIONS] <COMMAND>", "Usage: fake [OPTIONS]\n       fake [OPTIONS] <COMMAND>")
        edit((), "Options:\n", "Options:\n      --dry-run    Report what would change, and change nothing\n")
        TREE[()].update({"acts": True, "bare-acts": True})
    elif name in ("help-noise", "bare-noise", "legacy"):
        behaviour["bare-group"] = name
    elif name == "pass-optional-child":
        TREE[("thing",)]["bare-acts"] = True
        edit(("thing",), "Usage: fake thing <COMMAND>", "Usage: fake thing [COMMAND]")
        TREE[("thing",)]["acts"] = True
    elif name in ("optional-broken", "optional-legacy"):
        edit((), "Usage: fake [OPTIONS] <COMMAND>", "Usage: fake [OPTIONS] [COMMAND]")
        behaviour["bare-group"] = name
        if name == "optional-broken":
            behaviour["error-stream"] = "stdout"
    elif name == "pass-optional-command":
        edit((), "Usage: fake [OPTIONS] <COMMAND>", "Usage: fake [OPTIONS] [COMMAND]")
    elif name == "default-is":
        edit(("thing", "get"), "  <NAME>  The thing to print\n", "  <NAME>  The thing to print; the default is all\n")
    elif name == "pattern-value":
        edit(("thing", "list"), "  -h, --help  Print help", "  -h, --help  Print help")
        edit(("thing", "list"), "      --json  Print", "      --match <PATTERN>  List the things matching PATTERN\n      --json  Print")
        TREE[("thing", "list")]["options"].append("--match")
    elif name == "repeated-option":
        edit(("thing", "list"), "      --json  Print", "      --tag <TAG>...  List the things with TAG\n      --json  Print")
        TREE[("thing", "list")]["options"].append("--tag")
    elif name in ("pass-selected-form", "extra-in-selected-form", "missing-selector"):
        edit(("copy",), "Usage: fake copy [OPTIONS] <FROM> <TO>",
             "Usage: fake copy [OPTIONS] <FROM>... <TO>\n       fake copy --standalone [OPTIONS] <TO>")
        edit(("copy",), "      --dry-run  Report", "      --standalone  Copy without a source\n      --dry-run  Report")
        TREE[("copy",)]["options"].append("--standalone")
        args = {"pass-selected-form": "--standalone two", "extra-in-selected-form": "--standalone one two",
                "missing-selector": "two"}
        edit(("copy",), "  fake copy one two\n", f"  fake copy {args[name]}\n")
    elif name == "extra-after-separator":
        TREE[("context",)]["help"] += "\nExamples:\n  fake context things -- unexpected\n"
    elif name in ("dry-run-operand", "dry-run-comment"):
        suffix = "-- --dry-run" if name == "dry-run-operand" else "# --dry-run"
        edit(("copy",), "fake copy --dry-run one two", f"fake copy one two {suffix}")
    elif name in ("dry-run-absent", "dry-run-comments", "pass-dry-run-only"):
        path = ("thing", "list")
        edit(path, "Options:\n", "Options:\n      --dry-run  Report what would change, and change nothing\n")
        TREE[path]["options"].append("--dry-run")
        if name != "dry-run-absent":
            example = "# no example" if name == "dry-run-comments" else "fake thing list --dry-run"
            TREE[path]["help"] += f"\nExamples:\n  {example}\n"
    elif name in ("dry-run-pipeline", "pass-quoted-operator", "dry-run-redirection", "dry-run-substitution"):
        replacement = {
            "dry-run-pipeline": "one | cat --dry-run",
            "pass-quoted-operator": "'one | two' three --dry-run",
            "dry-run-redirection": "one two>file --dry-run",
            "dry-run-substitution": 'one "$(echo two)" --dry-run',
        }[name]
        edit(("copy",), "fake copy --dry-run one two", f"fake copy {replacement}")
    elif name == "dry-run-second":
        edit(("copy",), "  fake copy --dry-run one two\n  fake copy one two\n", "  fake copy one two\n  fake copy --dry-run one two\n")
    elif name == "pass-option-value-not-argument":
        edit(("thing", "get"), "Usage: fake thing get <NAME>", "Usage: fake thing get --in <PLACE> <NAME>")
        edit(("thing", "get"), "  -h, --help  Print help", "      --in <PLACE>  The place to look in\n  -h, --help  Print help")
        TREE[("thing", "get")]["options"].append("--in")
    elif name == "hidden-positional":
        edit(("thing", "get"), "Usage: fake thing get <NAME>", "Usage: fake thing get [--as <NAME>] <NAME>")
        edit(("thing", "get"), "Arguments:\n  <NAME>  The thing to print\n\n", "")
        edit(("thing", "get"), "  -h, --help  Print help", "      --as <NAME>  The name to print it as\n  -h, --help  Print help")
        TREE[("thing", "get")]["options"].append("--as")
    elif name == "pass-wrapped-root-env":
        edit((), "  -v, --verbose  Report what fake does on stderr\n", "  -v, --verbose  Report what fake does on stderr [env:\n                 FAKE_VERBOSE]\n")
    elif name == "missing-topic":
        edit(("thing", "get"), "fake context things", "fake context nothing")
    elif name in ("SCOPE.NAME", "PLUGIN/ACTION", "DUR|TS"):
        edit(("thing", "get"), "<NAME>", f"<{name}>")
    elif name == "missing-operand":
        edit(("copy",), "<FROM>", "<FROM>...")
        edit(("copy",), "fake copy --dry-run one two", "fake copy one --dry-run")
    elif name in ("missing-option-value", "separator-option-value"):
        edit(("copy",), "      --dry-run  Report", "      --to <DIR>  Copy into DIR\n      --dry-run  Report")
        TREE[("copy",)]["options"].append("--to")
        suffix = " --" if name == "separator-option-value" else ""
        edit(("copy",), "  fake copy one two\n", f"  fake copy one two --to{suffix}\n")
    elif name == "long-line":
        edit(("copy",), "Copies nothing that already exists at the destination.", "Copies nothing that already exists at the destination, " + "and so on " * 6 + "here.")
    elif name == "lower-description":
        edit(("copy",), "  <TO>    Where to copy it", "  <TO>    where to copy it")
    elif name == "period-description":
        edit(("copy",), "  <TO>    Where to copy it", "  <TO>    Where to copy it.")
    elif name == "group-examples":
        edit(("thing",), "  -h, --help  Print help\n", "  -h, --help  Print help\n\nExamples:\n  fake thing list\n")
    elif name == "duplicate-row":
        edit(("thing",), "  get   Print one thing\n", "  get   Print one thing\n  list  List every thing\n")
    elif name == "help-not-under-help":
        edit((), "Help:\n  help     Show the help of a command\n  context  Read built-in guides by topic\n",
             "Help:\n  context  Read built-in guides by topic\n\nOther:\n  help     Show the help of a command\n")
    elif name == "four-examples":
        edit(("copy",), "  fake copy one two\n", "  fake copy one two\n  fake copy a b\n  fake copy c d\n")
    elif name == "foreign-example":
        edit(("copy",), "  fake copy one two\n", "  fake thing list\n")
    elif name == "version-in-leaf":
        edit(("copy",), "  -h, --help     Print help\n", "  -h, --help     Print help\n  -V, --version  Print version\n")
    elif name == "escape":
        edit(("copy",), "Copy a thing to another place\n\nCopies", "Copy a thing to another place\n\n\x1b[1mCopies\x1b[0m")
    elif name == "error-on-stdout":
        behaviour["error-stream"] = "stdout"
    elif name == "loop":
        behaviour["loop"] = True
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
    elif name in ("topic-exit", "topic-without-tip", "topic-success", "topic-interrupted"):
        behaviour["topic"] = name
    elif name == "errors":
        behaviour["errors"] = "clap"
    elif name == "bare-help":
        behaviour["bare-group"] = "error"
    else:
        sys.exit(f"cli.py: unknown variant '{name}'")
    return behaviour


def fail(behaviour, path, message, tips=()):
    if behaviour["errors"] == "collision-fallback" and message.startswith(("unknown command", "unknown topic")):
        tips = []
    if behaviour["errors"] == "collision-exhausted" and message.startswith("unknown option"):
        tips = []
    if behaviour["errors"] == "four-tips":
        tips = [*tips, "another", "extra", "last"]
    if behaviour["errors"] == "root":
        path = ()
    usage = next(line for line in TREE[path]["help"].splitlines() if line.startswith("Usage:"))
    if behaviour["errors"] == "double-usage":
        usage += "\nUsage: bogus"
    if behaviour["errors"] == "false-continuation":
        usage += "\n       internal detail"
    if behaviour["errors"] == "internal-detail":
        message += "\ninternal detail"
    if behaviour["error-stream"] == "stdout":
        sys.stdout.write(f"error: {message}\n")
        sys.exit(2)
    if behaviour["errors"] == "clap":
        sys.stderr.write(f"error: {message}\n\n{usage}\n\nFor more information, try '--help'.\n")
    else:
        sys.stderr.write(f"error: {message}\n")
        if tips and not (behaviour.get("topic") == "topic-without-tip" and message.startswith("unknown topic")):
            sys.stderr.write("tip: did you mean " + " or ".join(f"'{tip}'" for tip in tips) + "?\n")
        if behaviour["errors"] == "two-tip-lines":
            sys.stderr.write("tip: try again\n")
        sys.stderr.write(f"{usage}\nFor help, run '{' '.join((PROGRAM,) + path)} --help'.\n")
    if message.startswith("unknown topic") and behaviour.get("topic") in ("topic-success", "topic-interrupted"):
        sys.exit(0 if behaviour["topic"] == "topic-success" else 130)
    sys.exit(1 if behaviour.get("topic") and message.startswith("unknown topic") else 2)


def isolation_leaks():
    """What of the caller's environment reached this run."""
    leaks = []
    home = os.environ.get("HOME", "")
    if not os.path.isdir(home) or os.listdir(home):
        leaks.append(f"HOME {home!r} is not an empty directory")
    if os.listdir(os.getcwd()):
        leaks.append("the working directory is not empty")
    if os.environ.get("PWD", os.getcwd()) != os.getcwd() or "OLDPWD" in os.environ:
        leaks.append("PWD or OLDPWD names another directory")
    for key, value in os.environ.items():
        if key.startswith(("WINTER_", "WH_", "WR_", "BLIZZARD_")) and not value.startswith("http://127.0.0.1:"):
            leaks.append(f"{key} is inherited")
    if not os.environ.get("WH_URL", "").startswith("http://127.0.0.1:"):
        leaks.append("WH_URL is not on loopback")
    else:
        import errno
        import socket
        address = ("127.0.0.1", int(os.environ["WH_URL"].rsplit(":", 1)[1]))
        with socket.socket() as probe:
            result = probe.connect_ex(address)
            if result == 0:
                leaks.append("service port accepts connections")
            elif result != errno.ECONNREFUSED:
                leaks.append(f"service connect_ex returned {result} ({os.strerror(result)})")
        with socket.socket() as probe:
            try:
                probe.bind(address)
            except OSError as error:
                if error.errno != errno.EADDRINUSE:
                    raise
            else:
                leaks.append("service port is unreserved")
    for key in ("GH_TOKEN", "SSH_AUTH_SOCK", "UNRELATED_SECRET", "CONFORMANCE_FIXTURE_MARKER"):
        if key in os.environ:
            leaks.append(f"{key} is inherited")
    return leaks


def close(word, names):
    return difflib.get_close_matches(word, names, n=3, cutoff=0.6)


def print_help(behaviour, path, short=False):
    if behaviour["broken-help"] == path:
        sys.stderr.write("cli.py: help is broken here\n")
        sys.exit(1)
    text = TREE[path]["help"]
    if short and behaviour["short-help"] == path:
        text += "\nShort help says a little more.\n"
    sys.stdout.write(text)
    sys.exit(0)


def resolve(behaviour, args):
    """Walks the tree; returns the command path, its positional values and its help flag."""
    path, values, help_flag = (), [], None
    skip_value = False
    for arg in args:
        node = TREE[path]
        if values and node.get("remainder"):
            # A remainder consumes even --help as data after the first operand.
            values.append(arg)
            continue
        if arg in ("-h", "--help"):
            help_flag = arg
            continue
        if skip_value:
            skip_value = False
            continue
        if arg.startswith("-"):
            skip_value = arg == "--at"
            options = node["options"] + ["--help", "-h"] + (["--version", "-V"] if not path else [])
            if arg not in options:
                fail(behaviour, path, f"unknown option '{arg}'", close(arg, options))
            continue
        if "commands" in node:
            if arg not in node["commands"] and node.get("acts"):
                values.append(arg)
                continue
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
    marker = None
    if argv[:1] == ["--marker"]:
        marker, argv = argv[1], argv[2:]
    if not argv:
        sys.exit("usage: cli.py [--marker FILE] VARIANT [ARG]...")
    behaviour = variant(argv[0])
    args = argv[1:]
    if behaviour["loop"]:
        print_help(behaviour, ())
    if behaviour["sleep"]:
        import subprocess, time
        # A descendant in a session of its own that keeps the pipes open.
        subprocess.Popen(["sleep", "30"], start_new_session=True)
        time.sleep(30)
    if behaviour["isolation"]:
        leaks = isolation_leaks()
        if leaks:
            sys.stderr.write("cli.py: not isolated: " + "; ".join(leaks) + "\n")
            sys.exit(3)
    if args[:1] == ["help"]:
        rest = args[1:]
        unknown = [arg for arg in rest if arg.startswith("-") and arg not in ("-h", "--help")]
        if unknown:
            tips = close(unknown[0], ["--help"]) if len(rest) == 1 else []
            fail(behaviour, ("help",), f"unknown option '{unknown[0]}'", tips)
        if any(arg in ("-h", "--help") for arg in rest) or rest == ["help"]:
            print_help(behaviour, ("help",))
        if rest and rest[0] in TOPICS:
            fail(behaviour, ("help",), f"'{rest[0]}' is a guide; run '{PROGRAM} context {rest[0]}'")
        path, _, _ = resolve(behaviour, rest)
        print_help(behaviour, path)
    if args[:1] == ["context"]:
        rest = args[1:]
        if rest in (["-h"], ["--help"]):
            print_help(behaviour, ("context",), short=rest == ["-h"])
        if not rest:
            sys.stdout.write(f"# Guides\n\nRun '{PROGRAM} context topics' to list them.\n")
        elif rest == ["topics"]:
            for topic, (when, _) in TOPICS.items():
                sys.stdout.write(f"{PROGRAM + ' context ' + topic:<31}  {when}\n")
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
        if behaviour["bare-group"] == "help-noise":
            print("error: unexpected", file=sys.stderr)
        print_help(behaviour, path, short=help_flag == "-h")
    if TREE[path].get("bare-acts") or (TREE[path].get("acts") and values):
        acted(args, marker)
    if "commands" in TREE[path]:
        if behaviour["bare-group"] == "bare-noise":
            print("error: unexpected", file=sys.stderr)
        if behaviour["bare-group"] in ("optional-legacy", "legacy"):
            sys.stderr.write(TREE[path]["help"])
            sys.exit(2)
        if not path and behaviour["bare-group"] == "optional-broken":
            sys.exit(1)
        if path and behaviour["bare-group"] == "error":
            fail(behaviour, path, "a command is required")
        print_help(behaviour, path)
    acted(args, marker)


def acted(args, marker):
    if marker:
        with open(marker, "a") as file:
            file.write(" ".join(args) + "\n")
    sys.stdout.write("acted\n")
    sys.exit(0)


if __name__ == "__main__":
    main(sys.argv[1:])
