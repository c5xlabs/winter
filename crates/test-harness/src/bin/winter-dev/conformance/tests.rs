//! `scripts/cli-conformance.py` against the fixture CLI of `scripts/cli-conformance-fixture`:
//! each variant breaks one assertion, and the check names the command and the assertion.

use super::*;
use crate::tests::scratch;
use std::process::Output;

const FIXTURE: &str = "scripts/cli-conformance-fixture/cli.py";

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
        .arg(variant)
        .env("CONFORMANCE_FIXTURE_MARKER", &marker)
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
        "pass-target-options",
        "pass-wrapped-note",
        "pass-many-commands",
        "pass-example-continuation",
        "pass-root-placeholder",
        "pass-two-words",
        "pass-global-option-example",
        "pass-wrapped-description",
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
fn departures_in_less_common_forms_fail() {
    let cases = [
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
fn skip_leaves_an_assertion_out() {
    let output = conformance(&["--skip", "bare-help"], "bare-help");
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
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
