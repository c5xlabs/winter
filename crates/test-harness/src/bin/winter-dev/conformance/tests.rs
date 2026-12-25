//! `scripts/cli-conformance.py` against the fixture CLI of `scripts/cli-conformance-fixture`:
//! each variant breaks one assertion, and the check names the command and the assertion.

use super::*;
use crate::tests::scratch;
use std::process::Output;

const FIXTURE: &str = "scripts/cli-conformance-fixture/cli.py";
const ISOLATION: &str = "scripts/cli-conformance-fixture/isolation.py";

/// Runs the check on the fixture's `variant`, and asserts that no form it ran acted: the
/// fixture records an acting run in the marker file.
fn conformance(options: &[&str], variant: &str) -> Output {
    let root = crate::root();
    let dir = scratch();
    let marker = dir.path().join("acted");
    let mut cmd = Command::new("python3");
    cmd.arg(root.join(SCRIPT))
        .args(options)
        .args(["--", "python3"])
        .arg(root.join(FIXTURE))
        .arg("--marker")
        .arg(&marker)
        .arg(variant)
        .current_dir(&root);
    let output = cmd.output().expect("python3 runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("Traceback"), "{variant}: {stderr}");
    if let Ok(acted) = std::fs::read_to_string(&marker) {
        panic!("{variant}: the check ran a command that acts: {acted}");
    }
    output
}

fn check_on(command: &[&str], options: &[&str]) -> Output {
    let mut cmd = Command::new("python3");
    cmd.arg(crate::root().join(SCRIPT))
        .args(options)
        .arg("--")
        .args(command);
    cmd.output().expect("python3 runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_passing_fixtures_pass() {
    for variant in [
        "pass",
        "pass-remainder",
        "pass-quoted-operator",
        "pass-option-action",
        "pass-zero-action",
        "pass-same-slots",
        "pass-action-group",
        "pass-selected-form",
        "pass-group-action",
        "pass-target-options",
        "pass-wrapped-note",
        "pass-many-commands",
        "pass-history",
        "pass-dollar",
        "pass-adjacent-preview",
        "pass-example-continuation",
        "pass-root-placeholder",
        "pass-two-words",
        "pass-global-option-example",
        "pass-wrapped-description",
        "pass-global-value-option",
        "pass-heading-punctuation",
        "pass-markup-lookalike",
        "pass-dry-run-only",
        "pass-root-preview",
        "pass-bare-first",
        "pass-bare-last",
        "pass-later-operands",
        "pass-option-value-not-argument",
        "pass-wrapped-root-env",
    ] {
        let output = conformance(&[], variant);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{variant}: {}",
            stdout(&output)
        );
        assert!(output.stdout.is_empty(), "{variant}");
    }
}

#[test]
fn parser_must_select_the_advertised_command_not_just_accept_its_prefix() {
    let options = [
        "--example-parser",
        "scripts/cli-conformance-fixture/parse.py",
    ];
    let valid = conformance(&options, "pass-action-group");
    assert_eq!(valid.status.code(), Some(0), "{}", stdout(&valid));
    let mismatch = conformance(&options, "extra-required");
    assert_eq!(mismatch.status.code(), Some(1));
    assert!(
        stdout(&mismatch).contains("fake copy: examples: missing required"),
        "{}",
        stdout(&mismatch)
    );
    let wrong = conformance(&options, "wrong-child");
    assert_eq!(wrong.status.code(), Some(1));
    assert!(
        stdout(&wrong).contains("selects 'thing list', not 'thing'"),
        "{}",
        stdout(&wrong)
    );
}

#[test]
fn parser_confirmed_optional_groups_get_bare_and_typo_probes() {
    let parser = "scripts/cli-conformance-fixture/parse.py";
    for variant in [
        "pass-optional-command",
        "pass-optional-child",
        "pass-leading-target",
        "pass-optional-target",
        "optional-broken",
    ] {
        let output = conformance(&[], variant);
        assert_eq!(output.status.code(), Some(1), "{variant}");
        assert!(
            stdout(&output).contains("cannot safely probe"),
            "{}",
            stdout(&output)
        );
    }
    let good = conformance(&["--example-parser", parser], "pass-optional-command");
    assert_eq!(good.status.code(), Some(0), "{}", stdout(&good));
    let broken = conformance(&["--example-parser", parser], "optional-broken");
    let text = stdout(&broken);
    assert_eq!(broken.status.code(), Some(1), "{text}");
    assert!(text.contains("fake: bare-help: run bare"), "{text}");
    assert!(text.contains("fake: errors: misspelled command"), "{text}");
    let legacy = conformance(
        &["--example-parser", parser, "--skip", "bare-help"],
        "optional-legacy",
    );
    assert_eq!(legacy.status.code(), Some(0), "{}", stdout(&legacy));
}

#[test]
fn shell_comments_do_not_swallow_the_next_example() {
    let options = [
        "--example-parser",
        "scripts/cli-conformance-fixture/parse.py",
    ];
    for variant in [
        "pass-shell-literals",
        "pass-example-continuation",
        "pass-quoted-continuation",
    ] {
        let output = conformance(&options, variant);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{variant}: {}",
            stdout(&output)
        );
    }
    for variant in [
        "comment-backslash",
        "comment-only-backslash",
        "escaped-backslash",
    ] {
        let output = conformance(&options, variant);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{variant}: {}",
            stdout(&output)
        );
        assert_eq!(
            stdout(&output).lines().count(),
            1,
            "{variant}: {}",
            stdout(&output)
        );
        assert!(
            stdout(&output).contains("unexpected copy arguments: ['copy', 'missing']"),
            "{variant}: {}",
            stdout(&output)
        );
    }
}

#[test]
fn departures_in_less_common_forms_fail() {
    let cases = [
        ("later-operands", "fake thing: examples: has no example"),
        ("grouped-action-first", "fake big cmdk: summaries:"),
        ("grouped-child-first", "fake big cmdk: summaries:"),
        ("leaf-heading", "fake copy: help-parts: 'Notes:'"),
        ("leaf-heading", "fake thing list: help-parts: 'Notes:'"),
        ("root-section", "fake: help-parts: 'Exit codes:'"),
        ("alias-row", "fake copy: summaries: "),
        ("underscore-row", "fake copy_it: summaries: "),
        ("example-program", "fake copy: examples: "),
        (
            "wrapped-summary",
            "fake copy: summaries: its listed summary wraps",
        ),
        ("markdown", "fake copy: help-parts: "),
        ("markdown", "fake copy: option-text: "),
        ("json-short", "fake thing list: common-options: "),
        ("loop", "fake thing: help-forms: prints the same help"),
        (
            "orphan-row",
            "fake: command-groups: 'stray' is under no heading",
        ),
        ("orphan-row", "fake stray: summaries: "),
        (
            "lowercase-args",
            "fake copy: option-text: the value name '<from>'",
        ),
        ("lowercase-args", "fake copy: examples: has no example"),
        (
            "bare-caps-args",
            "fake copy: option-text: 'FROM' in its usage is not described",
        ),
        ("bare-caps-args", "fake copy: examples: has no example"),
        (
            "common-first",
            "fake thing list: common-options: '--all' comes after",
        ),
        (
            "note-order",
            "fake thing list: option-text: the notes of '--json'",
        ),
        (
            "no-version",
            "fake: common-options: root options do not end",
        ),
        ("exec-leaf", "fake exec: command-groups: "),
        ("subcommand-slot", "fake thing: command-groups: "),
        ("subcommand-slot", "fake thing list: summaries: "),
        (
            "default-is",
            "fake thing get: option-text: the description of '<NAME>' spells out a default",
        ),
        (
            "action-group-no-example",
            "fake thing: examples: has no example",
        ),
        (
            "extra-in-selected-form",
            "fake copy: examples: too many operands",
        ),
        (
            "dry-run-absent",
            "fake thing list: examples: has no example",
        ),
        (
            "dry-run-comments",
            "fake thing list: examples: has no example",
        ),
        (
            "missing-option-action",
            "fake thing: examples: has no example",
        ),
        (
            "missing-zero-action",
            "fake thing: examples: has no example",
        ),
        ("dry-run-pipeline", "fake copy: examples: "),
        ("dry-run-redirection", "fake copy: examples: "),
        ("expand-history", "fake copy: examples: "),
        ("expand-variable", "fake copy: examples: "),
        ("expand-glob", "fake copy: examples: "),
        ("expand-tilde", "fake copy: examples: "),
        ("expand-brace", "fake copy: examples: "),
        ("dry-run-substitution", "fake copy: examples: "),
        ("blank-continuation", "fake copy: examples: has --dry-run"),
        ("spaces-continuation", "fake copy: examples: has --dry-run"),
        (
            "root-action-operand",
            "fake: help-parts: root action takes operands",
        ),
        ("missing-selector", "fake copy: examples: missing required"),
        ("missing-operand", "fake copy: examples: missing required"),
        ("missing-option-value", "fake copy: examples: missing value"),
        (
            "separator-option-value",
            "fake copy: examples: missing value",
        ),
        (
            "extra-after-separator",
            "fake context: examples: too many operands",
        ),
        ("dry-run-operand", "fake copy: examples: has --dry-run"),
        ("dry-run-comment", "fake copy: examples: has --dry-run"),
        ("SCOPE.NAME", "fake thing get: examples: has no example"),
        ("PLUGIN/ACTION", "fake thing get: examples: has no example"),
        ("DUR|TS", "fake thing get: examples: has no example"),
        ("pattern-value", "fake thing list: examples: has no example"),
        (
            "repeated-option",
            "fake thing list: examples: has no example",
        ),
        (
            "dry-run-second",
            "fake copy: examples: has --dry-run, but its first example",
        ),
        (
            "hidden-positional",
            "fake thing get: option-text: 'NAME' in its usage is not described",
        ),
        (
            "missing-topic",
            "fake thing get: context: points to the guide 'nothing'",
        ),
        ("long-line", "fake copy: option-text: line "),
        (
            "lower-description",
            "fake copy: option-text: the description of '<TO>' starts in lower case",
        ),
        (
            "period-description",
            "fake copy: option-text: the description of '<TO>' ends with a period",
        ),
        (
            "group-examples",
            "fake thing: help-parts: a group's help has Examples",
        ),
        (
            "duplicate-row",
            "fake thing: command-groups: 'list' is under both",
        ),
        (
            "help-not-under-help",
            "fake: command-groups: 'help' is not under 'Help:'",
        ),
        ("four-examples", "fake copy: examples: has 4 examples"),
        (
            "foreign-example",
            "fake copy: examples: 'fake thing list' is not an example",
        ),
        (
            "version-in-leaf",
            "fake copy: common-options: '--version' belongs to the root only",
        ),
        (
            "escape",
            "fake copy: help-parts: help holds terminal escape sequences",
        ),
        (
            "error-on-stdout",
            "fake: errors: misspelled command 'tihng' prints on stdout",
        ),
    ];
    // A CLI that repeats its help stops the walk whatever is skipped.
    let skipped = conformance(&["--skip", "help-forms"], "loop");
    assert!(
        stdout(&skipped).contains("prints the same help"),
        "{}",
        stdout(&skipped)
    );
    for (variant, want) in cases {
        let output = conformance(&[], variant);
        let text = stdout(&output);
        assert_eq!(output.status.code(), Some(1), "{variant}: {text}");
        assert!(
            text.lines().any(|line| line.starts_with(want)),
            "{variant}: no line starts with {want:?}:\n{text}"
        );
    }
}

#[test]
fn typo_probes_fall_back_or_report_missing_coverage() {
    let fallback = conformance(&[], "collision-fallback");
    let text = stdout(&fallback);
    assert!(
        text.contains("fake: errors: misspelled command 'cpoy'"),
        "{text}"
    );
    assert!(
        text.contains("fake context: errors: misspelled topic 'vraiables'"),
        "{text}"
    );
    for (variant, expected) in [
        (
            "collision-exhausted",
            "fake help: errors: no safe option misspelling; typo coverage missing",
        ),
        (
            "collision-exhausted",
            "fake: errors: misspelled option '--vrebose'",
        ),
        ("four-tips", "more than three suggestions"),
        ("two-tip-lines", "more than one tip line"),
    ] {
        let output = conformance(&[], variant);
        assert_eq!(output.status.code(), Some(1), "{variant}");
        assert!(
            stdout(&output).contains(expected),
            "{variant}: {}",
            stdout(&output)
        );
    }
}

#[test]
fn diagnostics_reject_extra_lines_and_options_require_their_short_forms() {
    for (variant, reason) in [
        ("internal-detail", "one Usage: block"),
        ("double-usage", "one Usage: block"),
        ("false-continuation", "usage does not match"),
    ] {
        let output = conformance(&[], variant);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).contains(reason), "{}", stdout(&output));
    }
    let output = conformance(&[], "missing-shorts");
    for name in ["help", "version"] {
        assert!(
            stdout(&output).contains(&format!("'--{name}' takes no short form")),
            "{}",
            stdout(&output)
        );
    }
}

#[test]
fn diagnostics_point_to_the_node_that_refused_the_input() {
    let output = conformance(&[], "wrong-error-node");
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    for path in ["thing get", "context"] {
        let at_node = |message: &str| {
            text.lines().any(|line| {
                line.starts_with(&format!("fake {path}: errors:")) && line.contains(message)
            })
        };
        assert!(at_node("usage does not match"), "{text}");
        assert!(at_node(&format!("fake {path} --help")), "{text}");
    }
}

#[test]
fn an_example_naming_a_tool_as_a_value_is_still_parsed() {
    let output = conformance(&["--no-descend", "thing"], "example-role-value");
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.starts_with("fake copy: examples: "), "{text}");
}

#[test]
fn a_listed_command_without_help_fails_whatever_is_skipped() {
    let output = conformance(&["--skip", "help-forms"], "listed-help-fails");
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("fake thing get: help-forms: no help"),
        "{text}"
    );
}

#[test]
fn ancestor_configuration_stops_the_check_before_spawn() {
    for config in [".winterrc", ".winter/config.toml"] {
        let dir = scratch();
        let temp = dir.path().join("nested");
        let marker = dir.path().join("started");
        std::fs::create_dir(&temp).unwrap();
        std::fs::create_dir(dir.path().join(".winter")).unwrap();
        std::fs::write(dir.path().join(config), "").unwrap();
        let output = Command::new("python3")
            .arg(crate::root().join(SCRIPT))
            .args(["--", "sh", "-c", r#"touch "$0""#])
            .arg(&marker)
            .env("TMPDIR", temp)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("unsafe scratch") && stderr.contains(config),
            "{stderr}"
        );
        assert!(!marker.exists(), "spawned below {config}");
    }
}

#[test]
fn every_run_is_isolated_from_the_caller() {
    // The fixture fails each run that sees a home or working directory with anything in it,
    // another PWD or OLDPWD, an inherited product variable, or a service address off loopback.
    let root = crate::root();
    let mut cmd = Command::new("python3");
    cmd.arg(root.join(ISOLATION))
        .arg(root.join(SCRIPT))
        .args(["--", "python3"])
        .arg(root.join(FIXTURE))
        .arg("isolation")
        .current_dir(&root)
        .env("HOME", &root)
        .env("PWD", "/")
        .env("OLDPWD", "/")
        .env("WINTER_LEAK", "1")
        .env("WH_TOKEN", "secret")
        .env("WR_RUNNER", "1")
        .env("BLIZZARD_LEAK", "1")
        .env("GH_TOKEN", "secret")
        .env("SSH_AUTH_SOCK", "/caller/socket")
        .env("UNRELATED_SECRET", "secret")
        .env("CONFORMANCE_FIXTURE_MARKER", "inherited")
        .env("WH_URL", "https://hub.example");
    let output = cmd.output().expect("python3 runs");
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let mut direct = Command::new("python3");
    direct
        .arg(root.join(FIXTURE))
        .args(["isolation", "--help"])
        .current_dir(&root)
        .env("WINTER_LEAK", "1");
    assert_eq!(
        direct.output().unwrap().status.code(),
        Some(3),
        "the fixture detects a leak"
    );
}

#[test]
fn isolation_holds_when_the_temporary_directory_is_a_symlink() {
    // On macOS the temporary directory is reached through a link; a run's PWD and HOME must
    // name the directories as the run itself resolves them.
    let dir = scratch();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let root = crate::root();
    let mut cmd = Command::new("python3");
    cmd.arg(root.join(ISOLATION))
        .arg(root.join(SCRIPT))
        .args(["--", "python3"])
        .arg(root.join(FIXTURE))
        .arg("isolation")
        .current_dir(&root)
        .env("TMPDIR", &link);
    let output = cmd.output().expect("python3 runs");
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
}

#[test]
fn a_run_that_outlasts_the_timeout_is_ended_with_its_descendants_pipes_abandoned() {
    let started = std::time::Instant::now();
    let output = conformance(&["--timeout", "1"], "sleep");
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("timed out") && text.contains("no root help"),
        "{text}"
    );
    // Three help forms, each one second and a bounded wait after the kill.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    let bad = check_on(&["true"], &["--timeout", "0"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn a_cli_that_cannot_run_or_print_help_is_never_a_pass() {
    let missing = check_on(&["/nonexistent/cli"], &[]);
    assert_eq!(missing.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.starts_with("error: cannot run") && !stderr.contains("Traceback"),
        "{stderr}"
    );
    let silent = check_on(&["false"], &["--skip", "help-forms"]);
    assert_eq!(silent.status.code(), Some(1));
    assert!(
        stdout(&silent).contains("no root help"),
        "{}",
        stdout(&silent)
    );
}

#[test]
fn each_assertion_fails_on_its_fixture_naming_the_command() {
    let cases = [
        ("help-forms", "fake thing list: help-forms: "),
        ("help-parts", "fake copy: help-parts: "),
        ("root-variables", "fake: root-variables: "),
        ("command-groups", "fake: command-groups: "),
        ("summaries", "fake thing list: summaries: "),
        ("option-text", "fake thing get: option-text: "),
        ("examples", "fake copy: examples: "),
        ("examples-parse", "fake copy: examples: "),
        ("common-options", "fake thing get: common-options: "),
        ("context", "fake context topics: context: "),
        ("errors", "fake thing: errors: "),
        ("topic-exit", "fake context: topic-exit: "),
        ("bare-help", "fake thing: bare-help: "),
    ];
    for (variant, want) in cases {
        let output = conformance(&[], variant);
        let text = stdout(&output);
        assert_eq!(output.status.code(), Some(1), "{variant}: {text}");
        assert!(
            text.lines().any(|line| line.starts_with(want)),
            "{variant}: no line starts with {want:?}:\n{text}"
        );
    }
}

#[test]
fn legacy_bare_requires_exact_streams_and_status_even_without_a_parser() {
    let options = &["--skip", "bare-help"];
    let valid = conformance(options, "legacy");
    assert_eq!(valid.status.code(), Some(0), "{}", stdout(&valid));
    for variant in ["pass", "bare-help"] {
        let output = conformance(options, variant);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).contains("matching help on stderr"));
    }
    for variant in ["help-noise", "bare-noise"] {
        let output = conformance(&[], variant);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).contains("on stderr"));
    }
}

#[test]
fn skipping_topic_exit_still_checks_the_diagnostic() {
    let options = &["--skip", "topic-exit"];
    for variant in ["topic-success", "pass", "topic-interrupted"] {
        let output = conformance(options, variant);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).contains("not exit 1"));
    }
    let valid = conformance(options, "topic-exit");
    assert_eq!(valid.status.code(), Some(0), "{}", stdout(&valid));
    let broken = conformance(options, "topic-without-tip");
    assert_eq!(broken.status.code(), Some(1));
    assert!(stdout(&broken).contains("fake context: errors: misspelled topic"));
}

#[test]
fn its_own_usage_errors_exit_2() {
    for options in [&["--skip", "nonsense"][..], &["--bogus"], &["--skip"]] {
        let output = conformance(options, "pass");
        assert_eq!(output.status.code(), Some(2), "{options:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.starts_with("error: "), "{stderr}");
    }
    let mut bare = Command::new("python3");
    bare.arg(crate::root().join(SCRIPT));
    assert_eq!(bare.output().unwrap().status.code(), Some(2));
}

#[test]
fn every_assertion_is_named_in_its_help() {
    let mut cmd = Command::new("python3");
    cmd.arg(crate::root().join(SCRIPT)).arg("--help");
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    for name in [
        "help-forms",
        "help-parts",
        "root-variables",
        "command-groups",
        "summaries",
        "option-text",
        "examples",
        "common-options",
        "context",
        "errors",
        "topic-exit",
        "bare-help",
    ] {
        assert!(text.contains(&format!("\n  {name} ")), "{name}: {text}");
    }
}

#[test]
fn the_check_runs_on_the_launcher_with_nothing_skipped() {
    let args = arguments(Path::new("/r"), Path::new("/bin/winter"));
    let args: Vec<_> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|arg| arg == "--skip"), "{args:?}");
    assert_eq!(args.last().map(String::as_str), Some("/bin/winter"));
}

#[test]
fn a_relative_cli_path_is_resolved_before_runs_leave_the_directory() {
    let mut cmd = Command::new("python3");
    cmd.arg(crate::root().join(SCRIPT))
        .args(["--", "python3", FIXTURE, "pass"])
        .current_dir(crate::root());
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
}
