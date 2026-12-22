//! `winter use` against the built launcher: exact and latest sets installing from the fixture
//! source before publication, offline sets and misses, repository overrides ignored, and local
//! selections that still win.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use winter_platform::Role;
use winter_test_harness::{
    ArchiveVariant, CollectionPage, FixtureReleaseSource, HOST_TARGET, Invocation, Observation,
    OnlineInput, ReleaseRow, RequestKind, RuntimeFixture, StandIn, Termination,
    build_fixture_archive, invoke, online_invocation, write_cached_component,
};

use super::{Inputs, inputs, isolated};

const FLEET: &str = "c5xlabs/winter-fleet";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn call(
    fixture: &RuntimeFixture,
    input: &Inputs,
    source: Option<&FixtureReleaseSource>,
    online: &[OnlineInput],
    args: &[&str],
) -> Invocation {
    let mut call = match source {
        Some(source) => online_invocation(fixture, &input.cli, source, online),
        None => {
            let mut call = fixture.invocation(&input.cli);
            call.env.insert("WINTER_OFFLINE".into(), "1".into());
            call
        }
    };
    call.args = args.iter().map(OsString::from).collect();
    call
}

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

fn failed(result: &Observation) -> String {
    assert_eq!(result.termination, Termination::Code(1));
    assert!(result.stdout.is_empty(), "{}", text(&result.stdout));
    text(&result.stderr)
}

/// Publishes hub `version` in the Fleet repository and lists it in the collection.
fn publish(source: &FixtureReleaseSource, versions: &[&str]) {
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
            FLEET,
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
    source.set_collection(FLEET, vec![CollectionPage::rows(&rows)]);
}

fn user(fixture: &RuntimeFixture) -> std::path::PathBuf {
    fixture.path().join("config/winter/config.toml")
}

fn entry(fixture: &RuntimeFixture, version: &str) -> std::path::PathBuf {
    fixture
        .path()
        .join("cache/winter/versions/hub")
        .join(version)
        .join(HOST_TARGET)
}

/// Every request went to the official repository.
fn official(source: &FixtureReleaseSource) {
    for request in source.requests() {
        assert_eq!(
            request.repository.as_deref(),
            Some(FLEET),
            "{}",
            request.path
        );
    }
}

#[test]
fn offline_clear_can_edit_defaults_with_a_read_only_cache() {
    let input = inputs();
    let fixture = isolated();
    let config = user(&fixture);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[versions]\nhub = \"1.0.0\"\nrunner = \"2.0.0\"\n").unwrap();
    let cache = fixture.path().join("cache/winter");
    fs::create_dir_all(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o500)).unwrap();
    let probe = cache.join("write-probe");
    if let Err(error) = fs::File::create_new(&probe) {
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    } else {
        // A privileged process can bypass mode bits and cannot exercise this fallback.
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(probe).unwrap();
        eprintln!("skipping read-only cache exercise: mode 0500 permits creation");
        return;
    }
    let result = invoke(call(
        &fixture,
        &input,
        None,
        &[],
        &["use", "hub", "--clear"],
    ));
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    succeeded(&result.unwrap(), "hub default cleared\n", "");
    assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
    assert_eq!(
        fs::read_to_string(config).unwrap(),
        "[versions]\nrunner = \"2.0.0\"\n"
    );
}

#[test]
fn exact_and_latest_install_before_publication_and_store_only_exact_versions() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, &["2.0.0", "2.1.0"]);

    let result = invoke(call(
        &fixture,
        &input,
        Some(&source),
        &[],
        &["use", "hub", "2.0.0"],
    ))
    .unwrap();
    succeeded(&result, "hub default 2.0.0\n", "");
    assert!(entry(&fixture, "2.0.0").is_dir());
    assert_eq!(
        fs::read_to_string(user(&fixture)).unwrap(),
        "[versions]\nhub = \"2.0.0\"\n"
    );
    assert!(
        source
            .requests()
            .iter()
            .all(|request| request.kind != RequestKind::Collection)
    );

    let result = invoke(call(
        &fixture,
        &input,
        Some(&source),
        &[],
        &["use", "hub", "latest"],
    ))
    .unwrap();
    succeeded(&result, "hub default 2.1.0\n", "");
    assert!(entry(&fixture, "2.1.0").is_dir());
    let saved = fs::read_to_string(user(&fixture)).unwrap();
    assert_eq!(saved, "[versions]\nhub = \"2.1.0\"\n");
    assert!(!saved.contains("latest"));

    let result = invoke(call(&fixture, &input, Some(&source), &[], &["hub", "x"])).unwrap();
    assert_eq!(text(&result.stdout), "hub 2.1.0 x\n");
}

#[test]
fn a_cached_exact_set_works_offline_and_an_offline_miss_or_latest_makes_no_request() {
    let input = inputs();
    let fixture = isolated();
    let cache = fixture.path().join("cache");
    write_cached_component(
        &cache,
        "hub",
        "1.0.0",
        StandIn::Copy(&input.process_fixture),
    )
    .unwrap();
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, &["2.0.0"]);

    let result = invoke(call(&fixture, &input, None, &[], &["use", "hub", "1.0.0"])).unwrap();
    succeeded(&result, "hub default 1.0.0\n", "");

    let offline = [OnlineInput::Offline("1")];
    let result = invoke(call(
        &fixture,
        &input,
        Some(&source),
        &offline,
        &["use", "hub", "2.0.0"],
    ))
    .unwrap();
    let stderr = failed(&result);
    assert!(
        stderr.contains("run `winter install hub 2.0.0` without --offline or WINTER_OFFLINE"),
        "{stderr}"
    );
    let mut flag = call(
        &fixture,
        &input,
        Some(&source),
        &[],
        &["--offline", "use", "hub", "latest"],
    );
    flag.args = ["--offline", "use", "hub", "latest"]
        .iter()
        .map(OsString::from)
        .collect();
    let stderr = failed(&invoke(flag).unwrap());
    assert!(
        stderr.contains("release information requires online access"),
        "{stderr}"
    );
    assert!(source.requests().is_empty(), "{:?}", source.requests());
    assert!(!entry(&fixture, "2.0.0").exists());
    assert_eq!(
        fs::read_to_string(user(&fixture)).unwrap(),
        "[versions]\nhub = \"1.0.0\"\n"
    );
}

#[test]
fn repository_overrides_change_neither_exact_nor_latest_use() {
    let input = inputs();
    for value in ["example/fleet-fork", "not a repository"] {
        let fixture = isolated();
        let source = FixtureReleaseSource::new().unwrap();
        publish(&source, &["2.0.0", "2.1.0"]);
        let fork = [OnlineInput::ReleaseRepo(Role::Hub, value)];
        for (version, saved) in [("2.0.0", "2.0.0"), ("latest", "2.1.0")] {
            let args = ["use", "hub", version];
            let result = invoke(call(&fixture, &input, Some(&source), &fork, &args)).unwrap();
            succeeded(&result, &format!("hub default {saved}\n"), "");
            assert!(entry(&fixture, saved).is_dir(), "{value}");
            let config = fs::read_to_string(user(&fixture)).unwrap();
            assert_eq!(config, format!("[versions]\nhub = \"{saved}\"\n"));
            assert!(!config.contains("fork") && !config.contains("repository"));
        }
        official(&source);
        let entries: Vec<_> = fs::read_dir(fixture.path().join("cache"))
            .unwrap()
            .collect();
        assert_eq!(entries.len(), 1, "{value}: only the official cache home");
    }
}

fn select(file: &Path, content: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

#[test]
fn local_selections_still_win_and_a_clear_removes_only_the_requested_key() {
    let input = inputs();
    let fixture = isolated();
    let cache = fixture.path().join("cache");
    let process = StandIn::Copy(&input.process_fixture);
    for (role, version) in [("hub", "1.0.0"), ("hub", "2.0.0"), ("workspace", "3.0.0")] {
        write_cached_component(&cache, role, version, process).unwrap();
    }
    let cwd = fixture.path().join("cwd");
    let rc = cwd.join(".winterrc");
    let pin = cwd.join(".winter/config.toml");
    select(&rc, "[versions]\nhub = \"1.0.0\"\n");
    select(&pin, "[versions]\nworkspace = \"3.0.0\"\n");
    select(&user(&fixture), "[versions]\nrunner = \"9.0.0\"\n");
    let local = |path: &Path| fs::read(path).unwrap();
    let (rc_bytes, pin_bytes) = (local(&rc), local(&pin));

    let result = invoke(call(&fixture, &input, None, &[], &["use", "hub", "2.0.0"])).unwrap();
    succeeded(
        &result,
        "hub default 2.0.0\n",
        &format!(
            "winter: hub 1.0.0 still selected by directory {}\n",
            rc.display()
        ),
    );
    let result = invoke(call(
        &fixture,
        &input,
        None,
        &[],
        &["use", "workspace", "3.0.0"],
    ))
    .unwrap();
    succeeded(
        &result,
        "workspace default 3.0.0\n",
        &format!(
            "winter: workspace 3.0.0 still selected by pin {}\n",
            pin.display()
        ),
    );
    let result = invoke(call(&fixture, &input, None, &[], &["list", "hub"])).unwrap();
    succeeded(
        &result,
        &format!(
            "hub 2.0.0 installed default\nhub 1.0.0 installed selected directory {}\n",
            rc.display()
        ),
        "",
    );

    let result = invoke(call(
        &fixture,
        &input,
        None,
        &[],
        &["use", "hub", "--clear"],
    ))
    .unwrap();
    succeeded(
        &result,
        "hub default cleared\n",
        &format!(
            "winter: hub 1.0.0 still selected by directory {}\n",
            rc.display()
        ),
    );
    let saved = fs::read_to_string(user(&fixture)).unwrap();
    assert_eq!(
        saved,
        "[versions]\nrunner = \"9.0.0\"\nworkspace = \"3.0.0\"\n"
    );
    assert_eq!((local(&rc), local(&pin)), (rc_bytes, pin_bytes));
    assert!(entry(&fixture, "1.0.0").is_dir() && entry(&fixture, "2.0.0").is_dir());
    let result = invoke(call(&fixture, &input, None, &[], &["list", "hub"])).unwrap();
    succeeded(
        &result,
        &format!(
            "hub 2.0.0 installed\nhub 1.0.0 installed selected directory {}\n",
            rc.display()
        ),
        "",
    );
    let result = invoke(call(
        &fixture,
        &input,
        None,
        &[],
        &["use", "hub", "--clear"],
    ))
    .unwrap();
    succeeded(
        &result,
        "hub default cleared\n",
        &format!(
            "winter: hub 1.0.0 still selected by directory {}\n",
            rc.display()
        ),
    );
}
