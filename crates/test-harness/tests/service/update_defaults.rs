//! `winter update` against the built launcher: newer stable releases installed from the fixture
//! source before the default moves, metadata-only checks, offline and unconfigured runs, and
//! repository overrides ignored.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use winter_platform::Role;
use winter_test_harness::{
    ArchiveVariant, CollectionPage, FixtureReleaseSource, HOST_TARGET, Invocation, Observation,
    OnlineInput, ReleaseRow, RequestKind, RuntimeFixture, Termination, build_fixture_archive,
    invoke, online_invocation,
};

use super::{Inputs, inputs, isolated};

const FLEET: &str = "c5xlabs/winter-fleet";
const FORK: &str = "example/fleet-fork";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn call(
    fixture: &RuntimeFixture,
    input: &Inputs,
    source: &FixtureReleaseSource,
    online: &[OnlineInput],
    args: &[&str],
) -> Observation {
    let mut call: Invocation = online_invocation(fixture, &input.cli, source, online);
    call.args = args.iter().map(OsString::from).collect();
    invoke(call).unwrap()
}

#[track_caller]
fn succeeded(result: &Observation, stdout: &str, stderr: &str) {
    assert_eq!(
        result.termination,
        Termination::Code(0),
        "{}",
        text(&result.stderr)
    );
    assert_eq!(text(&result.stderr), stderr);
    assert_eq!(text(&result.stdout), stdout);
}

/// Publishes hub `versions` in `repository` and lists them in its collection.
fn publish(source: &FixtureReleaseSource, repository: &str, versions: &[&str]) {
    let mut rows = Vec::new();
    for version in versions {
        let script = format!("#!/bin/sh\necho \"hub {version} $*\"\n");
        let release = build_fixture_archive(
            "winter-hub",
            HOST_TARGET,
            script.as_bytes(),
            ArchiveVariant::Valid,
        )
        .unwrap();
        source.add_asset(
            repository,
            version,
            "winter-hub",
            HOST_TARGET,
            release.archive,
            release.checksum,
        );
        rows.push(
            ReleaseRow::new(&format!("v{version}"))
                .uploaded("winter-hub", HOST_TARGET)
                .uploaded("winter-runner", HOST_TARGET),
        );
    }
    source.set_collection(repository, vec![CollectionPage::rows(&rows)]);
}

fn user(fixture: &RuntimeFixture) -> PathBuf {
    fixture.path().join("config/winter/config.toml")
}

fn write(file: &Path, content: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

fn entry(fixture: &RuntimeFixture, version: &str) -> PathBuf {
    fixture
        .path()
        .join("cache/winter/versions/hub")
        .join(version)
        .join(HOST_TARGET)
}

/// Saves hub `version` as the default, installing it through the launcher.
fn defaulted(
    fixture: &RuntimeFixture,
    input: &Inputs,
    source: &FixtureReleaseSource,
    version: &str,
) {
    let result = call(fixture, input, source, &[], &["use", "hub", version]);
    succeeded(&result, &format!("hub default {version}\n"), "");
}

#[test]
fn a_newer_release_is_installed_before_the_switch_and_the_local_file_still_wins() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, &["1.0.0", "2.0.0"]);
    defaulted(&fixture, &input, &source, "1.0.0");
    let others = "runner = \"1.0.0\"\nworkspace = \"1.0.0\"\n";
    let before = fs::read_to_string(user(&fixture)).unwrap() + others;
    fs::write(user(&fixture), &before).unwrap();
    let rc = fixture.path().join("cwd/.winterrc");
    write(&rc, "[versions]\nhub = \"1.0.0\"\n");

    let result = call(&fixture, &input, &source, &[], &["update", "hub"]);

    succeeded(
        &result,
        "hub 1.0.0 -> 2.0.0 updated\n",
        &format!(
            "winter: hub 1.0.0 still selected by directory {}\n",
            rc.display()
        ),
    );
    assert!(entry(&fixture, "2.0.0").is_dir());
    assert_eq!(
        fs::read_to_string(user(&fixture)).unwrap(),
        before.replace("hub = \"1.0.0\"", "hub = \"2.0.0\"")
    );
    for version in ["1.0.0", "2.0.0"] {
        let args = ["--offline", "run", "hub", version, "--", "x"];
        let result = call(&fixture, &input, &source, &[], &args);
        succeeded(&result, &format!("hub {version} x\n"), "");
    }

    let requests = source.requests().len();
    let result = call(&fixture, &input, &source, &[], &["update", "hub"]);
    succeeded(&result, "hub 2.0.0 up-to-date\n", "");
    assert!(
        source.requests()[requests..]
            .iter()
            .all(|request| request.kind == RequestKind::Collection)
    );
}

#[test]
fn repository_overrides_change_neither_a_check_nor_an_update() {
    let input = inputs();
    for value in [FORK, "not a repository"] {
        let fixture = isolated();
        let source = FixtureReleaseSource::new().unwrap();
        publish(&source, FLEET, &["1.0.0", "2.0.0"]);
        publish(&source, FORK, &["9.0.0"]);
        defaulted(&fixture, &input, &source, "1.0.0");
        let fork = [OnlineInput::ReleaseRepo(Role::Hub, value)];
        let setup = source.requests().len();

        let result = call(&fixture, &input, &source, &fork, &["update", "--check"]);
        succeeded(&result, "hub 1.0.0 -> 2.0.0 available\n", "");
        assert!(
            source.requests()[setup..]
                .iter()
                .all(|request| request.kind == RequestKind::Collection),
            "{value}: a check fetches no asset"
        );
        assert!(!entry(&fixture, "2.0.0").exists());

        let result = call(&fixture, &input, &source, &fork, &["update"]);
        succeeded(&result, "hub 1.0.0 -> 2.0.0 updated\n", "");
        assert_eq!(
            fs::read_to_string(user(&fixture)).unwrap(),
            "[versions]\nhub = \"2.0.0\"\n"
        );
        for request in source.requests() {
            assert_eq!(request.repository.as_deref(), Some(FLEET), "{value}");
        }
        let homes = fs::read_dir(fixture.path().join("cache")).unwrap().count();
        assert_eq!(homes, 1, "{value}: only the official cache home");
    }
}

#[test]
fn without_defaults_both_scopes_report_it_and_make_no_request() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    for (args, stdout) in [
        (&["update"][..], "no defaults configured\n"),
        (&["update", "--check"], "no defaults configured\n"),
        (&["update", "hub"], "hub no-default\n"),
        (&["update", "hub", "--check"], "hub no-default\n"),
        (&["--offline", "update"], "no defaults configured\n"),
    ] {
        let result = call(&fixture, &input, &source, &[], args);
        succeeded(&result, stdout, "");
    }
    assert!(source.requests().is_empty(), "{:?}", source.requests());
    assert!(!user(&fixture).exists());
}

#[test]
fn offline_checks_and_updates_of_a_default_fail_without_a_request() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    write(&user(&fixture), "[versions]\nhub = \"1.0.0\"\n");
    for args in [
        &["--offline", "update"][..],
        &["--offline", "update", "hub", "--check"],
    ] {
        let result = call(&fixture, &input, &source, &[], args);
        assert_eq!(result.termination, Termination::Code(1), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(
            text(&result.stderr),
            "winter: cannot update hub: release information requires online access; omit \
             --offline and unset WINTER_OFFLINE\n"
        );
    }
    assert!(source.requests().is_empty(), "{:?}", source.requests());
    assert_eq!(
        fs::read_to_string(user(&fixture)).unwrap(),
        "[versions]\nhub = \"1.0.0\"\n"
    );
}

#[test]
fn a_failed_role_exits_1_and_keeps_the_successful_rows() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, &["1.0.0", "2.0.0"]);
    source.set_collection("c5xlabs/winter-workspace", vec![CollectionPage::rows(&[])]);
    write(
        &user(&fixture),
        "[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\n",
    );

    let result = call(&fixture, &input, &source, &[], &["update"]);

    assert_eq!(result.termination, Termination::Code(1));
    assert_eq!(text(&result.stdout), "hub 1.0.0 -> 2.0.0 updated\n");
    let stderr = text(&result.stderr);
    assert!(
        stderr.starts_with("winter: cannot update workspace: no stable workspace release"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(user(&fixture)).unwrap(),
        "[versions]\nworkspace = \"1.0.0\"\nhub = \"2.0.0\"\n"
    );
}
