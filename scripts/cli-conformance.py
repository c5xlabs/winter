#!/usr/bin/env python3
"""Check a command-line interface against the Winter command-line style.

usage: cli-conformance.py [--skip ASSERTION]... [--no-descend NAME]... [--timeout SECONDS] [--example-parser PATH] [--gate-group] -- COMMAND...

COMMAND is one CLI, such as target/debug/winter, with any leading arguments it needs. The
check finds the command tree from the help the CLI prints, so it needs nothing from its source.
It prints one '<command path>: <assertion>: <what is wrong>' line per failure on stdout and
exits 1 when there is any, 0 when there is none, and 2 for a mistake in its own arguments.

Options:
  --example-parser PATH  Validate each example without dispatch; on success the parser must print
                         the selected command path, space-separated without the program name
  --gate-group       Keep probes in the dedicated parent gate group; a timeout ends the group
  --skip ASSERTION   Skip a standard assertion; see compatibility modes below; repeatable
  --timeout SECONDS  How long one run may take before it is killed; 20 when not given
  --no-descend NAME  Check a root command's listing, but not its help: for a command that hands
                     its arguments to another executable, as the launcher's tools do; repeatable
  -h, --help         Print this help

The checker probes help, guides and diagnostics. Only confirmed command-only nodes get bare
and misspelled-child probes. With --example-parser, the parser must confirm each pure group
with --is-group PATH... (exit 0). Ambiguous groups require parser evidence or the check fails.
With --skip bare-help, a bare group must
print matching help on stderr and exit 2 instead of printing on stdout and exiting 0.
With --skip topic-exit, an unknown topic must exit 1 instead of 2.

Examples must be single invocations without shell expansion. Only --example-parser receives
example arguments. Without it, checks are static: usage, advertised options and operands.
The checker never sends an example to the command, even with an added help flag.

Every run has a new empty home and working directory, only PATH inherited,
the service-address and proxy variables on a reserved non-listening loopback port, and a
time limit. -h runs with COLUMNS=60 and --help with COLUMNS=1000, so help that depends on the
terminal width differs and fails.

Assertions:
"""

import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile

ASSERTIONS = {
    "help-forms": "-h, --help and 'help <command>' print the same text on stdout with code 0",
    "help-parts": "The parts of help are the ones listed, in order, as plain text",
    "root-variables": "Root help names no environment variable outside an [env: ...] note",
    "command-groups": "Every command is under one heading, a group of more than ten has "
    "headings, and Help: is last",
    "summaries": "Every summary has no final period or markup, fits 80 columns, and is its "
    "command's first line",
    "option-text": "Every argument and option is described, no line passes 100 columns, and "
    "no description spells out a default or a variable",
    "examples": "Required examples are present and match usage or the configured parser",
    "common-options": "The common options have their fixed descriptions and nothing else "
    "uses their names",
    "context": "'context', 'context topics' and every topic print; variables and exit-codes "
    "are among them",
    "errors": "A misspelled command, option and topic give the error form and a tip: "
    "line; commands and options exit 2",
    "topic-exit": "A misspelled topic exits 2",
    "bare-help": "A bare CLI and a bare group print their help on stdout with code 0",
}

ADDRESS_VARIABLES = (
    "WH_URL",
    "WR_URL",
    "WR_HUB_URL",
    "WINTER_HUB_URL",
    "WINTER_RELEASE_API_URL",
    "WINTER_RELEASE_DOWNLOAD_URL",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
)
TIMEOUT = 20
MAX_COLUMNS = 100
LISTING_COLUMNS = 80

# Headings of a command's own parts; any other heading lists commands.
PART_HEADINGS = {"Arguments": 4, "Options": 5, "Target options": 6, "Examples": 7}
RANK = {"summary": 0, "description": 1, "usage": 2, "commands": 3, "pointer": 8}

FIXED_OPTIONS = {
    "help": ("h", {"Print help"}),
    "version": ("V", {"Print version"}),
    "json": (None, {"Print the result as one JSON document", "Print each event as one line of JSON",
                    "Print the result as JSON after any event lines"}),
    "dry-run": (None, {"Report what would change, and change nothing"}),
    "yes": (None, {"Skip the confirmation prompt"}),
}
FIXED_SHORTS = {"h": "help", "V": "version", "v": "verbose"}

NOTE = re.compile(r"\s*\[(?:env|default|possible values|aliases): [^\]]*\]\s*$")
NOTE_LINE = re.compile(r"\[(?:env|default|possible values|aliases): ")
PLACEHOLDER = re.compile(r"<[^>]*>|\[[A-Z][A-Z0-9_]*\]")
VARIABLE = re.compile(r"\$[A-Za-z_]|\b[A-Z][A-Z0-9]*_[A-Z0-9_]*[A-Z0-9]\b")
DEFAULT = re.compile(
    r"\([Dd]efault\b|\b[Dd]efaults? is\b|(?<![Tt]he )\b[Dd]efaults? to\b|\b[Dd]efault:|\b[Bb]y default\b"
)
COMMAND_SLOT = re.compile(r"[<\[](?:SUB)?COMMAND[>\]]")
# A value with a syntax of its own needs an example.
SYNTAX_VALUE = re.compile(r"<[^>]*(?:[=./|:]|PATTERN|GLOB|REGEX|EXPR|QUERY|FILTER|SPEC)[^>]*>")
POST_KILL_WAIT = 2
MARKUP = re.compile(r"`|\*\*\S[^*]*\*\*|__\S[^_]*__|\[[^\]]*\]\(|</?[a-z]+>|^#+ |^\s*[-*] ")
HEADING = re.compile(r"[A-Z][^:]*:")
NOTE_RANK = {"env": 0, "default": 1, "possible values": 2, "aliases": 3}
# The options of the common-options table: a command's own options come before them.
COMMON = {"help", "version", "verbose", "json", "dry-run", "yes", "force", "limit", "since", "until"}
ROOT_POINTER = re.compile(r"Run '(.+) <COMMAND> --help' for a command's details\.")
GUIDE_POINTER = re.compile(r"For guidance, run '(.+) context (\S+)'\.")
COMMAND_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]*")
MAX_DEPTH = 8


class Unrunnable(Exception):
    pass


class Usage(Exception):
    pass


def parse_arguments(argv):
    skip, no_descend = set(), set()
    options = {"timeout": TIMEOUT, "example_parser": None, "gate_group": False}
    args = list(argv)
    while args:
        arg = args.pop(0)
        if arg in ("-h", "--help"):
            print(__doc__.rstrip("\n"))
            for name, text in ASSERTIONS.items():
                print(f"  {name:<15}  {text}")
            sys.exit(0)
        if arg == "--":
            if not args:
                raise Usage("no COMMAND after '--'")
            return skip, no_descend, args, options
        if arg == "--gate-group":
            if os.getpgrp() != os.getppid():
                raise Usage("--gate-group requires the parent to lead the process group")
            options["gate_group"] = True
            continue
        if arg == "--example-parser":
            if not args:
                raise Usage("--example-parser needs a path")
            options["example_parser"] = os.path.abspath(args.pop(0))
            continue
        if arg == "--timeout":
            if not args:
                raise Usage("'--timeout' needs a value")
            value = args.pop(0)
            try:
                options["timeout"] = float(value)
            except ValueError:
                raise Usage(f"invalid value '{value}' for '--timeout'; give seconds") from None
            if options["timeout"] <= 0:
                raise Usage(f"invalid value '{value}' for '--timeout'; give seconds")
            continue
        if arg in ("--skip", "--no-descend"):
            if not args:
                raise Usage(f"'{arg}' needs a value")
            value = args.pop(0)
            if arg == "--skip":
                if value not in ASSERTIONS:
                    raise Usage(f"unknown assertion '{value}'; one of: {', '.join(ASSERTIONS)}")
                skip.add(value)
            else:
                no_descend.add(value)
            continue
        raise Usage(f"unexpected argument '{arg}'; the CLI follows '--'")
    raise Usage("no '-- COMMAND'")


class Result:
    def __init__(self, code, out, err):
        self.code, self.out, self.err = code, out, err

    def describe(self):
        if self.code is None:
            return "timed out"
        first = (self.err.strip().splitlines() or [""])[0]
        return f"exit {self.code}" + (f" ({first})" if first else "")


class Runner:
    def __init__(self, command, port, timeout=TIMEOUT, gate_group=False):
        self.gate_group = gate_group
        self.timeout = timeout
        # Runs start in an empty directory, so each relative path among its words is resolved first.
        self.command = [
            os.path.abspath(word) if os.sep in word and os.path.exists(word) else word
            for word in command
        ]
        self.base = {"PATH": os.environ.get("PATH", os.defpath)}
        for key in ADDRESS_VARIABLES:
            self.base[key] = f"http://127.0.0.1:{port}"
        self.corpus = set()

    def run(self, args, columns=1000):
        with tempfile.TemporaryDirectory(prefix="cli-conformance-") as made:
            # Resolved, so PWD and HOME name the directories as the run itself sees them.
            scratch = os.path.realpath(made)
            # Launcher pins and Workspace configuration are discovered upward from cwd.
            for parent in Path(scratch).parents:
                for config in (parent / ".winterrc", parent / ".winter" / "config.toml"):
                    try:
                        config.lstat()
                    except FileNotFoundError:
                        continue
                    except OSError as error:
                        raise Unrunnable(f"cannot inspect {config}: {error}") from error
                    raise Unrunnable(f"unsafe scratch directory below {config}; set TMPDIR outside the configured tree")
            home = os.path.join(scratch, "home")
            cwd = os.path.join(scratch, "cwd")
            os.mkdir(home)
            os.mkdir(cwd)
            env = dict(self.base, HOME=home, PWD=cwd, COLUMNS=str(columns), TMPDIR=scratch)
            try:
                process = subprocess.Popen(
                    self.command + list(args),
                    cwd=cwd,
                    env=env,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    start_new_session=not self.gate_group,
                )
            except OSError as error:
                raise Unrunnable(f"cannot run '{self.command[0]}': {error.strerror or error}")
            try:
                stdout, stderr = process.communicate(timeout=self.timeout)
            except subprocess.TimeoutExpired:
                if self.gate_group:
                    # The caller dedicated this group to the check. Kill the whole
                    # step, including uncooperative descendants, just as on cancellation.
                    print(f"error: CLI probe timed out: {process.args!r}", file=sys.stderr, flush=True)
                    os.killpg(os.getpgrp(), signal.SIGKILL)
                # The whole session, so nothing it started outlives the run.
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    process.communicate(timeout=POST_KILL_WAIT)
                except subprocess.TimeoutExpired:
                    # Something outside its session still holds the pipes: abandon them.
                    for stream in (process.stdout, process.stderr):
                        stream.close()
                return Result(None, "", "")
        out = stdout.decode("utf-8", "replace")
        err = stderr.decode("utf-8", "replace")
        self.corpus.update(re.findall(r"[A-Za-z0-9][A-Za-z0-9_/-]*", out + "\n" + err))
        return Result(process.returncode, out, err)


class Row:
    def __init__(self, name, text, line):
        self.name, self.text, self.line = name, text, line
        self.lines = [line]


class Help:
    """Printed help split into its parts."""

    def __init__(self, text):
        self.text = text
        self.lines = text.rstrip("\n").split("\n")
        blocks, current = [], []
        for line in self.lines:
            if line.strip():
                current.append(line)
            elif current:
                blocks.append(current)
                current = []
        if current:
            blocks.append(current)
        # An indented block continues the part before it.
        merged = []
        for block in blocks:
            if merged and block[0].startswith(" ") and HEADING.fullmatch(merged[-1][0]):
                # A paragraph break consumes a pending backslash-newline. Never
                # join an example to an argument in a later paragraph.
                if merged[-1][0] == "Examples:":
                    merged[-1].append("")
                merged[-1].extend(block)
            elif block[0].startswith(" "):
                # Indented rows with no heading of their own.
                merged.append([None, *block])
            else:
                merged.append(block)
        self.parts = []
        usage_lists_commands = any(
            COMMAND_SLOT.search(line)
            for block in merged if block[0] and block[0].startswith("Usage:")
            for line in block
        )
        seen_part = False
        for index, block in enumerate(merged):
            first = block[0]
            if first is None:
                if not seen_part and usage_lists_commands:
                    self.parts.append(("commands", None, block))
                else:
                    self.parts.append(("unknown", "an indented block with no heading", block))
            elif index == 0:
                self.parts.append(("summary", None, block))
            elif first.startswith("Usage:"):
                self.parts.append(("usage", None, block))
            elif HEADING.fullmatch(first) and len(block) > 1:
                name = first[:-1]
                if name in PART_HEADINGS:
                    seen_part = True
                    kind = "part"
                elif not seen_part and (name == "Commands" or usage_lists_commands):
                    # A command listing comes before the command's own parts.
                    kind = "commands"
                else:
                    kind = "unknown"
                self.parts.append((kind, name, block))
            elif index == len(merged) - 1 and len(block) == 1 and (
                ROOT_POINTER.fullmatch(first) or GUIDE_POINTER.fullmatch(first)
            ):
                self.parts.append(("pointer", None, block))
            else:
                self.parts.append(("description", None, block))

    def variable(self, text):
        """The first environment variable `text` names, apart from this help's value names."""
        names = set(re.findall(r"[<\[]([A-Z][A-Z0-9_]*)", self.text))
        for found in VARIABLE.finditer(PLACEHOLDER.sub("", text)):
            if found.group(0).lstrip("$") not in names:
                return found.group(0)
        return None

    @property
    def summary(self):
        return self.lines[0] if self.lines else ""

    def usage_forms(self):
        return [line.removeprefix("Usage:").strip()
                for _, block in self.headings("usage") for line in block]

    def action_forms(self):
        """Each usage alternative describes its own operands, if any."""
        forms = self.usage_forms()
        if not self.command_rows():
            return forms
        return [form for form in forms if not COMMAND_SLOT.search(form)]

    def requires_child(self, command):
        # Only a required child in the first positional slot proves the probe is safe.
        # An operand, even an optional one, could consume a misspelled child as data.
        forms = self.usage_forms()
        child = re.compile(re.escape(command) + r"\s+(?:\[OPTIONS\]\s+)?<(?:SUB)?COMMAND>(?:\s|$)")
        return bool(forms) and all(child.match(form) for form in forms)

    def program(self):
        """The words of the usage line before its first option or placeholder: a CLI may be
        named by more than one word, as 'winter hub' is."""
        words = []
        for word in next(iter(self.usage_forms()), "").split():
            if word.startswith(("[", "<", "-")) or word == "--":
                break
            words.append(word)
        return " ".join(words)

    def headings(self, kind):
        return [(name, block) for k, name, block in self.parts if k == kind]

    def rows(self, heading):
        for kind, name, block in self.parts:
            if name == heading:
                return parse_rows(block)
        return []

    def command_rows(self):
        return [(name, parse_rows(block)) for name, block in self.headings("commands")]


def parse_rows(block):
    rows = []
    for line in block[1:]:
        stripped = line.strip()
        indent = len(line) - len(stripped)
        # A row's text starts at its description column; a line indented that far continues it.
        column = len(rows[-1].lines[0]) - len(rows[-1].text) if rows and rows[-1].text else None
        continues = indent > 6 and (
            not stripped.startswith(("-", "<", "["))
            or NOTE_LINE.match(stripped)
            or (column is not None and indent >= column)
        )
        if rows and continues:
            rows[-1].text = f"{rows[-1].text} {stripped}".strip()
            rows[-1].lines.append(line)
            continue
        pieces = re.split(r"\s{2,}", stripped, maxsplit=1)
        rows.append(Row(pieces[0], pieces[1] if len(pieces) > 1 else "", line))
    return rows


class UsageLine:
    """What a command's usage line shows: its positionals apart from its options' values."""

    def __init__(self, usage, program):
        rest = usage[len(program) :] if usage.startswith(program) else usage
        self.positionals, self.values, self.lower = [], [], []
        self.repeated = False
        self.variadic = False
        previous = ""
        for token in rest.split():
            option_value = bool(re.fullmatch(r"[\[(]*--?[A-Za-z0-9][\w-]*", previous)) or bool(
                re.match(r"[\[(]*--?[A-Za-z0-9][\w-]*=", token)
            )
            for name in re.findall(r"[<\[]\s*([A-Za-z][\w-]*)", token) or re.findall(
                r"^[\[(]*([A-Z][A-Z0-9_]+)\b", token
            ):
                if name == "OPTIONS":
                    continue
                if not name[0].isupper():
                    self.lower.append(name)
                (self.values if option_value else self.positionals).append(name.upper())
                if "..." in token:
                    self.repeated = True
                    self.variadic |= not option_value
            previous = token


def example_words(text):
    """Split one simple invocation without expansion. None means an active line continuation."""
    words = []
    word = None  # An empty quoted word is different from whitespace between words.
    quote = None
    chars = iter(enumerate(text))
    for index, char in chars:
        if not quote:
            if char in " \t":
                if word is not None:
                    words.append(word)
                    word = None
                continue
            if char == "#" and word is None:
                break
            if char in "|&;()<>":
                raise ValueError("expected a single invocation without shell operators")
        if word is None:
            word = ""
        if char == quote:
            quote = None
        elif not quote and char in "'\"":
            quote = char
        elif quote != "'" and char == "\\":
            escaped = next(chars, None)
            if escaped is None:
                return None
            _, literal = escaped
            # Inside double quotes a backslash is retained before ordinary characters.
            if quote and literal not in '$`"\\':
                word += "\\"
            word += literal
        elif quote != "'" and (char == "`" or text.startswith("$(", index)):
            raise ValueError("command substitution is not allowed")
        elif quote != "'" and char in "$!":
            # Interactive Bash can expand history even inside double quotes.
            raise ValueError("use single quotes for literal dollars and bangs; shell expansion is not allowed")
        elif not quote and char in "*?[~{}":
            raise ValueError("quote or escape shell expansion characters")
        else:
            word += char
    if quote:
        raise ValueError("unterminated quote")
    if word is not None:
        words.append(word)
    return words


def example_invocations(lines):
    """Yield logical command lines, their original argv, and any lexical error."""
    pending = None
    for line in lines:
        # An active backslash removes only the newline, not the next line's indentation.
        text = pending + line if pending is not None else line.lstrip().removeprefix("$ ")
        pending = None
        try:
            words = example_words(text)
        except ValueError as error:
            yield text, None, f"'{text}' is not a command line: {error}"
            continue
        if words is None:
            pending = text[:-1]
        elif words:
            yield text, words, None
    if pending is not None:
        yield pending, None, "unfinished example continuation"


def example_error(help_, args, value_options, needs_dry_run):
    """Help can short-circuit required arguments. Check the printed usage without acting."""
    operands = 0
    flags = set()
    words = iter(args)
    for word in words:
        if word == "--":
            operands += len(list(words))
            break
        if not word.startswith("-") or word == "-":
            operands += 1
            continue
        flags.add(word.split("=", 1)[0])
        if word in value_options and next(words, None) in (None, "--"):
            return f"missing value for '{word}'"

    if needs_dry_run and "--dry-run" not in flags:
        return "has --dry-run, but its first example is not the dry run"

    # Select the usage form before counting operands. A generic variadic form
    # cannot absorb extra operands once a switch selects a narrower alternative.
    forms = []
    selectors = set()
    for form in help_.usage_forms():
        if COMMAND_SLOT.search(form) and help_.command_rows():
            continue
        required = re.findall(r"<[^>]+>|\S+", re.sub(r"\[[^]]*\]", "", form))
        switches = {word for word in required if word.startswith("--") and word != "--"}
        selectors.update(switches)
        forms.append((form, required, switches))

    advertised = {option for section in ("Options", "Target options") for row in help_.rows(section)
                  for option in re.findall(r"--?[A-Za-z0-9][A-Za-z0-9-]*", row.name)}
    unknown = flags - advertised - selectors - value_options
    if unknown:
        return f"unknown option '{min(unknown)}'"
    selected = flags & selectors
    excess = False
    for form, required, switches in forms:
        if switches != selected:
            continue
        minimum = 0
        for previous, word in zip(required, required[1:]):
            if not word.startswith("<") or previous in value_options:
                continue
            # A flag can satisfy a choice such as <VERSION | latest | --clear>.
            if not flags.intersection(word.strip("<>").split(" | ")):
                minimum += 1
        if operands < minimum:
            continue
        line = UsageLine(form, help_.program())
        if line.variadic or operands <= len(line.positionals):
            return None
        excess = True
    return "too many operands" if excess else "missing required arguments or options"


def without_notes(text):
    while True:
        stripped = NOTE.sub("", text)
        if stripped == text:
            return text.strip()
        text = stripped


def misspellings(name):
    """Close misspellings of `name`: adjacent letters swapped, then one doubled."""
    body = name.lstrip("-")
    prefix = name[: len(name) - len(body)]
    for i in range(1, len(body) - 1):
        if body[i] != body[i + 1]:
            yield prefix + body[:i] + body[i + 1] + body[i] + body[i + 2 :]
    for i in range(1, len(body)):
        yield prefix + body[:i] + body[i] + body[i:]


class Check:
    def __init__(self, command, skip, no_descend, port, timeout=TIMEOUT, example_parser=None, gate_group=False):
        self.runner = Runner(command, port, timeout, gate_group)
        self.parser = Runner([example_parser], port, timeout, gate_group) if example_parser else None
        # Groups whose listed commands each printed help: only these are run bare or probed
        # with a misspelled command.
        self.confirmed = set()
        self.skip = skip
        self.no_descend = no_descend
        self.failures = []
        self.program = os.path.basename(command[-1])
        self.helps = {}
        self.texts = {}
        self.value_options = set()

    def stop(self, path, what):
        """A failure no --skip hides: part of the tree went unchecked."""
        line = f"{self.display(path)}: help-forms: {what}"
        if line not in self.failures:
            self.failures.append(line)

    def fail(self, path, assertion, what):
        if assertion in self.skip:
            return
        line = f"{self.display(path)}: {assertion}: {what}"
        if line not in self.failures:
            self.failures.append(line)

    def display(self, path):
        return " ".join([self.program, *path])

    def run(self):
        root = self.walk([])
        if root is None:
            # Nothing can be checked without root help, whatever is skipped.
            self.failures.append(f"{self.display([])}: help-forms: no root help, so nothing was checked")
            return
        for path in sorted(self.confirmed, key=len):
            self.bare(list(path), self.helps[path])
        if any(name == "context" for _, rows in root.command_rows() for name in (r.name for r in rows)):
            topics = self.context(root)
        else:
            self.fail([], "context", "root help lists no 'context' command")
            topics = []
        self.errors(topics)

    # Each level: its three help forms, its parts, then its commands.
    def walk(self, path):
        short = self.runner.run([*path, "-h"], columns=60)
        long = self.runner.run([*path, "--help"])
        named = self.runner.run(["help", *path])
        forms = (("-h", short), ("--help", long), ("help " + " ".join(path) if path else "help", named))
        for form, result in forms:
            if result.code != 0 or not result.out.strip():
                self.fail(path, "help-forms", f"'{form}' printed no help: {result.describe()}")
            elif result.err:
                self.fail(path, "help-forms", f"{form!r} printed on stderr")
        if long.code != 0 or not long.out.strip():
            if path:
                self.stop(path, "no help, so it and its commands were not checked")
            return None
        for form, result in (forms[0], forms[2]):
            if result.code == 0 and result.out != long.out:
                self.fail(path, "help-forms", f"'{form}' prints other text than '--help'")
        if not path:
            self.program = Help(long.out).program() or self.program
            for row in Help(long.out).rows("Options"):
                if re.search(r"[<=]", row.name):
                    self.value_options.update(re.findall(r"--?[A-Za-z0-9][A-Za-z0-9-]*", row.name))
        help_ = Help(long.out)
        if long.out in self.texts:
            # The same help as another command: a CLI that ignores what it is given.
            earlier = self.display(self.texts[long.out])
            self.stop(path, f"prints the same help as '{earlier}', so it is not walked")
            return None
        self.texts[long.out] = path
        self.helps[tuple(path)] = help_
        self.inspect(path, help_)
        if help_.command_rows() and len(path) >= MAX_DEPTH:
            self.fail(path, "command-groups", f"nests deeper than {MAX_DEPTH} levels, so it is not walked")
            return help_
        confirmed = bool(help_.command_rows())
        for _, rows in help_.command_rows():
            for row in rows:
                name = row.name.split(",")[0].strip()
                if not COMMAND_NAME.fullmatch(name):
                    self.fail(path, "command-groups", f"'{row.name}' is not a command name")
                    confirmed = False
                    continue
                child = [*path, name]
                if not path and name in self.no_descend or tuple(child) in self.helps:
                    continue
                sub = self.walk(child)
                if sub is None:
                    confirmed = False
                    continue
                if sub.summary != row.text:
                    self.fail(
                        child,
                        "summaries",
                        f"listed as '{row.text}' but its help opens with '{sub.summary}'",
                    )
        if confirmed and help_.usage_forms() and not help_.action_forms():
            if self.parser:
                if self.parser.run(["--is-group", *path]).code == 0:
                    self.confirmed.add(tuple(path))
                else:
                    self.stop(path, "parser did not confirm a non-runnable group")
            elif help_.requires_child(self.display(path)):
                self.confirmed.add(tuple(path))
            else:
                self.stop(path, "cannot safely probe this group without --example-parser evidence")
        return help_

    def bare(self, path, help_):
        result = self.runner.run(path)
        if "bare-help" in self.skip:
            if result.code != 2 or result.out or result.err != help_.text:
                self.stop(path, "run bare, expected matching help on stderr, empty stdout and exit 2")
        elif result.code != 0:
            self.fail(path, "bare-help", f"run bare, it gives {result.describe()}")
        elif result.err:
            self.fail(path, "bare-help", "run bare, it prints on stderr")
        elif result.out != help_.text:
            self.fail(path, "bare-help", "run bare, it does not print its help on stdout")

    def inspect(self, path, help_):
        self.parts(path, help_)
        self.text(path, help_)
        self.options(path, help_)
        if help_.command_rows():
            self.groups(path, help_)
        if path and (not help_.command_rows() or help_.action_forms()):
            self.examples(path, help_)
        if not path:
            # A note may wrap across lines.
            found = help_.variable(re.sub(r"\[env:[^\]]*\]", "", help_.text))
            if found:
                self.fail(path, "root-variables", f"names '{found}' outside an [env: ...] note")

    def parts(self, path, help_):
        if "\x1b" in help_.text:
            self.fail(path, "help-parts", "help holds terminal escape sequences")
        level = "root" if not path else "group" if help_.command_rows() and not help_.action_forms() else "command"
        kinds = []
        for kind, name, block in help_.parts:
            if kind == "unknown":
                label = f"'{name}:'" if block[0] is not None else name
                self.fail(path, "help-parts", f"{label} is not a part of help")
                continue
            if kind == "description" and any(MARKUP.search(line) for line in block):
                self.fail(path, "help-parts", "a description paragraph has markup")
            if kind == "summary" and len(block) > 1:
                self.fail(path, "help-parts", "the summary is more than one line")
            rank = PART_HEADINGS[name] if kind == "part" else RANK[kind]
            if kinds and rank < kinds[-1][0]:
                label = f"'{name}:'" if name else kind
                self.fail(path, "help-parts", f"{label} comes after {kinds[-1][1]}")
            kinds.append((rank, f"'{name}:'" if name else kind))
        present = [kind if kind != "part" else name for kind, name, _ in help_.parts if kind != "unknown"]
        for part in ("usage", "Options"):
            if part not in present:
                self.fail(path, "help-parts", f"has no {'Usage:' if part == 'usage' else 'Options:'}")
        for part in present:
            if part in ("usage", "Options", "Arguments", "Target options", "Examples", "pointer") and present.count(part) > 1:
                self.fail(path, "help-parts", f"has more than one {part}")
        descriptions = present.count("description")
        if level == "root":
            if any(UsageLine(form, self.program).positionals for form in help_.action_forms()):
                self.fail(path, "help-parts", "root action takes operands")
            if descriptions:
                self.fail(path, "help-parts", "root help has a paragraph outside its parts")
            pointer = help_.lines[-1] if help_.lines else ""
            expected = f"Run '{help_.program()} <COMMAND> --help' for a command's details."
            if "pointer" not in present or pointer != expected:
                self.fail(path, "help-parts", f"root help does not end with \"{expected}\"")
            for part in ("Arguments", "Target options", "Examples"):
                if part in present:
                    self.fail(path, "help-parts", f"root help has '{part}:'")
        elif level == "group":
            if descriptions > 1:
                self.fail(path, "help-parts", "a group's description is more than a paragraph")
            for part in ("Arguments", "Target options", "Examples", "pointer"):
                if part in present:
                    self.fail(path, "help-parts", f"a group's help has {part}")
        else:
            if "pointer" in present:
                match = GUIDE_POINTER.fullmatch(help_.lines[-1])
                if not match or match.group(1) != self.program:
                    self.fail(path, "help-parts", "the pointer line names no guide of this CLI")

    def text(self, path, help_):
        for number, line in enumerate(help_.lines, 1):
            if len(line) > MAX_COLUMNS:
                self.fail(path, "option-text", f"line {number} is {len(line)} columns, over {MAX_COLUMNS}")
        self.summary(path, "its own summary", help_.summary)
        described = set()
        for heading in ("Arguments", "Options", "Target options"):
            for row in help_.rows(heading):
                if heading == "Arguments":
                    # An option's value name describes no positional.
                    described.update(re.findall(r"[A-Z][A-Z0-9_]*", row.name))
                text = without_notes(row.text)
                if not text:
                    self.fail(path, "option-text", f"'{row.name}' has no description")
                    continue
                if not text[0].isupper():
                    self.fail(path, "option-text", f"the description of '{row.name}' starts in lower case")
                if text.endswith("."):
                    self.fail(path, "option-text", f"the description of '{row.name}' ends with a period")
                if DEFAULT.search(text):
                    self.fail(path, "option-text", f"the description of '{row.name}' spells out a default")
                found = help_.variable(text)
                if found:
                    self.fail(path, "option-text", f"the description of '{row.name}' names '{found}'")
                if MARKUP.search(text):
                    self.fail(path, "option-text", f"the description of '{row.name}' has markup")
                kinds = [NOTE_RANK[k] for k in re.findall(r"\[(env|default|possible values|aliases): ", row.text)]
                if kinds != sorted(kinds):
                    self.fail(path, "option-text", f"the notes of '{row.name}' are not in the order env, default, possible values")
                for value in re.findall(r"<([^<>]*)>", row.name):
                    if not value[:1].isupper():
                        self.fail(path, "option-text", f"the value name '<{value}>' of '{row.name}' is not in capitals")
        if not path or (help_.command_rows() and not help_.action_forms()):
            return
        for form in help_.action_forms():
            line = UsageLine(form, self.program)
            for name in line.lower:
                self.fail(path, "option-text", f"the value name '<{name}>' in its usage is not in capitals")
            for name in line.positionals:
                if name not in described:
                    self.fail(path, "option-text", f"'{name}' in its usage is not described under 'Arguments:'")

    def summary(self, path, what, text):
        if not text:
            self.fail(path, "summaries", f"{what} is empty")
            return
        if text.endswith("."):
            self.fail(path, "summaries", f"{what} ends with a period")
        if MARKUP.search(text):
            self.fail(path, "summaries", f"{what} has markup")
        if not text[0].isupper():
            self.fail(path, "summaries", f"{what} does not start with a capital")

    def options(self, path, help_):
        own = help_.rows("Options")
        rows = own + help_.rows("Target options")
        longs = []
        common_seen = None
        for index, row in enumerate(rows):
            short = re.match(r"-([A-Za-z0-9])\b", row.name)
            long = re.search(r"--([a-z0-9][a-z0-9-]*)", row.name)
            short, long = (short.group(1) if short else None), (long.group(1) if long else None)
            if index < len(own):
                longs.append(long)
                if long in COMMON or short in FIXED_SHORTS:
                    common_seen = common_seen or row.name
                elif common_seen:
                    self.fail(path, "common-options", f"'{row.name}' comes after the common option '{common_seen}'")
            text = without_notes(row.text)
            if long in FIXED_OPTIONS:
                want_short, texts = FIXED_OPTIONS[long]
                if text not in texts:
                    self.fail(path, "common-options", f"'--{long}' is described '{text}', not '{sorted(texts)[0]}'")
                if short != want_short:
                    want = f"'-{want_short}'" if want_short else "no short form"
                    actual = f"'-{short}'" if short else "no short form"
                    self.fail(path, "common-options", f"'--{long}' takes {actual}, not {want}")
            if short in FIXED_SHORTS and long != FIXED_SHORTS[short]:
                self.fail(path, "common-options", f"'-{short}' belongs to '--{FIXED_SHORTS[short]}', not '{row.name}'")
        if "help" not in longs:
            self.fail(path, "common-options", "has no '-h, --help' under 'Options:'")
            return
        after = longs[longs.index("help") + 1 :]
        if path and after:
            self.fail(path, "common-options", "'-h, --help' is not the last option")
        if not path and after != ["version"]:
            self.fail(path, "common-options", "root options do not end with '-h, --help' then '-V, --version'")
        if path and "version" in longs:
            self.fail(path, "common-options", "'--version' belongs to the root only")

    def groups(self, path, help_):
        groups = help_.command_rows()
        seen = {}
        for heading, rows in groups:
            for row in rows:
                if heading is None:
                    self.fail(path, "command-groups", f"'{row.name}' is under no heading")
                if row.name in seen:
                    self.fail(path, "command-groups", f"'{row.name}' is under both '{seen[row.name]}:' and '{heading}:'")
                seen[row.name] = heading
                self.summary([*path, row.name], "its listed summary", row.text)
                widest = max(len(line) for line in row.lines)
                if widest > LISTING_COLUMNS:
                    self.fail([*path, row.name], "summaries", f"its listing line is {widest} columns, over {LISTING_COLUMNS}")
                if len(row.lines) > 1:
                    self.fail([*path, row.name], "summaries", "its listed summary wraps onto another line")
        names = [heading for heading, _ in groups if heading is not None] or [None]
        if path:
            if len(seen) > 10 and names == ["Commands"]:
                self.fail(path, "command-groups", f"lists {len(seen)} commands under 'Commands:' without headings")
            if len(seen) <= 10 and names != ["Commands"]:
                self.fail(path, "command-groups", f"lists {len(seen)} commands under headings, not 'Commands:'")
        if (not path or "Help" in names) and names[-1] != "Help":
            self.fail(path, "command-groups", "'Help:' is not the last heading")
        if not path:
            helps = dict(groups).get("Help", [])
            for name in ("help", "context"):
                if name not in [row.name for row in helps]:
                    self.fail(path, "command-groups", f"'{name}' is not under 'Help:'")

    def examples(self, path, help_):
        arguments = help_.rows("Arguments")
        forms = help_.action_forms()
        reasons = []
        lines = [UsageLine(form, self.program) for form in forms]
        options = help_.rows("Options") + help_.rows("Target options")
        if len(arguments) >= 2 or any(len(line.positionals) >= 2 for line in lines):
            reasons.append("takes two or more arguments")
        if any(line.repeated for line in lines) or any("..." in row.name for row in arguments + options):
            reasons.append("takes a repeated argument or option")
        if SYNTAX_VALUE.search(" ".join(forms) + " " + " ".join(row.name for row in arguments + options)):
            reasons.append("takes a value with a syntax of its own")
        examples = []
        program = self.program.split()
        for kind, name, block in help_.parts:
            if name != "Examples":
                continue
            for text, words, error in example_invocations(block[1:]):
                if error:
                    self.fail(path, "examples", error)
                    # Count a malformed example in its original position.
                    examples.append((text, None))
                elif words[:len(program)] != program:
                    self.fail(path, "examples", f"'{text}' is not a command line of {self.program}")
                else:
                    examples.append((text, words[len(program):]))
        longs = {long for row in options for long in re.findall(r"--[a-z0-9][a-z0-9-]*", row.name)}
        if "--dry-run" in longs:
            reasons.append("has --dry-run and must show the dry run first")
        if path and help_.command_rows() and forms:
            reasons.append("has a runnable form alongside subcommands")
        if reasons and not examples:
            self.fail(path, "examples", f"has no example, but {reasons[0]}")
        value_options = set(self.value_options)
        for row in options:
            if re.search(r"[<=]", row.name):
                value_options.update(re.findall(r"--?[A-Za-z0-9][A-Za-z0-9-]*", row.name))
        if len(examples) > 3:
            self.fail(path, "examples", f"has {len(examples)} examples, more than three")
        for index, (example, words) in enumerate(examples):
            if words is None:
                continue
            # Global options may come before the command.
            start = 0
            while start < len(words) and words[start].startswith("-") and words[start] != "--":
                start += 2 if words[start] in self.value_options else 1
            if words[start : start + len(path)] != path:
                self.fail(path, "examples", f"'{example}' is not an example of this command")
                continue
            command = words[start : start + 2]
            if command[:1] == ["help"]:
                command = command[1:]
            if command[:1] and command[0] in self.no_descend:
                continue
            if self.parser:
                parsed = self.parser.run(words)
                if parsed.code != 0:
                    self.fail(path, "examples", f"'{example}' does not parse: {parsed.describe()}")
                    continue
                selected = parsed.out.strip()
                if selected != " ".join(path):
                    self.fail(path, "examples", f"'{example}' selects '{selected}', not '{' '.join(path)}'")
                    continue
            problem = example_error(help_, words[start + len(path) :], value_options,
                                    index == 0 and "--dry-run" in longs)
            if problem:
                self.fail(path, "examples", f"{problem}: '{example}'")
                continue

    def context(self, root):
        program = self.program
        overview = self.runner.run(["context"])
        if overview.code != 0 or not overview.out.strip():
            self.fail(["context"], "context", f"'context' printed nothing: {overview.describe()}")
        listing = self.runner.run(["context", "topics"])
        if listing.code != 0 or not listing.out.strip():
            self.fail(["context", "topics"], "context", f"printed no topics: {listing.describe()}")
            return []
        topics = []
        for line in listing.out.strip().splitlines():
            pieces = re.split(r"\s{2,}", line.strip(), maxsplit=1)
            prefix = f"{program} context "
            if len(pieces) < 2 or not pieces[0].startswith(prefix) or not pieces[1].strip():
                self.fail(["context", "topics"], "context", f"'{line}' is not a command and when to read it")
                continue
            topics.append(pieces[0][len(prefix) :].strip())
        for pointed, help_ in self.helps.items():
            match = GUIDE_POINTER.fullmatch(help_.lines[-1]) if help_.lines else None
            if match and match.group(2) not in topics:
                self.fail(list(pointed), "context", f"points to the guide '{match.group(2)}', which 'context topics' does not list")
        for required in ("variables", "exit-codes"):
            if required not in topics:
                self.fail(["context", "topics"], "context", f"lists no '{required}' guide")
        commands = {row.name for _, rows in root.command_rows() for row in rows}
        for topic in topics:
            guide = self.runner.run(["context", topic])
            if guide.code != 0 or not guide.out.startswith("# "):
                self.fail(["context", topic], "context", f"does not print a guide opening with its title: {guide.describe()}")
            if topic in commands or "/" in topic:
                continue
            asked = self.runner.run(["help", topic])
            if f"{program} context {topic}" not in asked.out + asked.err:
                self.fail(["help", topic], "context", f"does not name '{program} context {topic}'")
        return topics

    def errors(self, topics):
        # Frozen first, so one probe's output never changes the next one's name.
        self.known = set(self.runner.corpus).union(topics)
        for path, help_ in list(self.helps.items()):
            path = list(path)
            if tuple(path) in self.confirmed:
                rows = [row.name.split(",")[0].strip() for _, rows in help_.command_rows() for row in rows]
                self.error(path, "command", [name for name in rows if name not in self.no_descend])
            options = ["--help"]
            for row in help_.rows("Options") + help_.rows("Target options"):
                options.extend(re.findall(r"--[a-z0-9][a-z0-9-]*", row.name))
            self.error(path, "option", options)
        if topics:
            self.error(["context"], "topic", topics)

    def error(self, path, what, names):
        for name in dict.fromkeys(names):
            if len(name.lstrip("-")) < 3:
                continue
            bad = next((word for word in misspellings(name)
                        if word != name and word.lstrip("-") not in self.known), None)
            if bad is not None:
                break
        else:
            self.fail(path, "errors", f"no safe {what} misspelling; typo coverage missing")
            return
        # Guard commands that could act if they ignore the typo. The read-only help
        # command accepts a help flag only by itself: a guard would invalidate the correction.
        guard = ["--help"] if what == "option" and path != ["help"] else []
        result = self.runner.run([*path, bad, *guard])
        where = f"misspelled {what} '{bad}'"
        if what == "topic" and "topic-exit" in self.skip:
            if result.code != 1:
                self.failures.append(f"{self.display(path)}: topic-exit: {where} gives {result.describe()}, not exit 1")
        elif result.code != 2:
            assertion = "topic-exit" if what == "topic" else "errors"
            self.fail(path, assertion, f"{where} gives {result.describe()}, not exit 2")
        if result.out:
            self.fail(path, "errors", f"{where} prints on stdout")
        lines = result.err.removesuffix("\n").split("\n")
        if not lines[0].startswith("error: ") or f"'{bad}'" not in lines[0]:
            self.fail(path, "errors", f"{where}: the first line is not \"error: ...'{bad}'...\"")
        tips = [i for i, line in enumerate(lines) if line.startswith("tip:")]
        if not tips or f"'{name}'" not in lines[tips[0]]:
            self.fail(path, "errors", f"{where}: no 'tip:' line suggests '{name}'")
        if len(tips) > 1:
            self.fail(path, "errors", f"{where}: more than one tip line")
        elif tips and len(re.findall(r"'[^']+'", lines[tips[0]])) > 3:
            self.fail(path, "errors", f"{where}: more than three suggestions")
        usage = [i for i, line in enumerate(lines) if line.startswith("Usage: ")]
        if tips != [1] or usage != [2] or len(lines) < 4:
            self.fail(path, "errors", f"{where}: expected error, tip, one Usage: block and help pointer in order")
        else:
            page = self.helps.get(tuple(path))
            forms = page.usage_forms() if page else []
            shown = [lines[2][7:], *(line[7:] for line in lines[3:-1])]
            if (any(not line.startswith("       ") for line in lines[3:-1])
                    or not any(forms[i:i + len(shown)] == shown for i in range(len(forms)))):
                self.fail(path, "errors", f"{where}: usage does not match this command")
        pointer = f"For help, run '{self.display(path)} --help'."
        if lines[-1] != pointer:
            self.fail(path, "errors", f"{where}: does not end with {pointer!r}")


def main(argv):
    try:
        skip, no_descend, command, options = parse_arguments(argv)
    except Usage as error:
        print(f"error: {error}", file=sys.stderr)
        print("Usage: cli-conformance.py [--skip ASSERTION]... [--no-descend NAME]... -- COMMAND...", file=sys.stderr)
        print("For help, run 'cli-conformance.py --help'.", file=sys.stderr)
        return 2
    try:
        # Keep the address unavailable to listeners through every CLI and parser probe.
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as reserved:
            reserved.bind(("127.0.0.1", 0))
            check = Check(command, skip, no_descend, reserved.getsockname()[1], **options)
            check.run()
    except Unrunnable as error:
        print(f"error: {error}", file=sys.stderr)
        print("For help, run 'cli-conformance.py --help'.", file=sys.stderr)
        return 2
    for line in check.failures:
        print(line)
    return 1 if check.failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
