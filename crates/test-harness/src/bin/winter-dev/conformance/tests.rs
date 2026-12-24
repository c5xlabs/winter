//! `scripts/cli-conformance.py` against the fixture CLI of `scripts/cli-conformance-fixture`:
//! each variant breaks one assertion, and the check names the command and the assertion.

use super::*;
use std::process::Output;

const FIXTURE: &str = "scripts/cli-conformance-fixture/cli.py";

fn conformance(options: &[&str], variant: &str) -> Output {
    let root = crate::root();
    let mut cmd = Command::new("python3");
    cmd.arg(root.join(SCRIPT))
        .args(options)
        .args(["--", "python3"])
        .arg(root.join(FIXTURE))
        .arg(variant)
        .current_dir(&root);
    cmd.output().expect("python3 runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_passing_fixture_passes() {
    let output = conformance(&[], "pass");
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert!(output.stdout.is_empty());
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
