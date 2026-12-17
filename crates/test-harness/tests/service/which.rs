//! `winter which` against the built launcher: the path dispatch would run, or a refusal.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use winter_test_harness::{
    FixtureReleaseSource, Invocation, Observation, Record, ReplyStream, RuntimeFixture, StandIn,
    Termination, invoke, online_invocation, write_cached_component,
};

use super::refused_entries::Refusal;
use super::{Inputs, inputs, isolated};

fn select(file: &Path, role: &str, version: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("[versions]\n{role} = \"{version}\"\n")).unwrap();
}

/// An invocation of `args` from the fixture's `cwd`, online against `source` or offline.
fn call(
    fixture: &RuntimeFixture,
    input: &Inputs,
    source: Option<&FixtureReleaseSource>,
    args: &[&str],
) -> Invocation {
    let mut call = match source {
        Some(source) => online_invocation(fixture, &input.cli, source, &[]),
        None => {
            let mut call = fixture.invocation(&input.cli);
            call.env.insert("WINTER_OFFLINE".into(), "1".into());
            call
        }
    };
    call.args = args.iter().map(OsString::from).collect();
    call
}

/// Exit 1, nothing on stdout and every `wanted` on stderr.
fn refused(result: &Observation, wanted: &[&str]) {
    let text = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.termination, Termination::Code(1), "{text}");
    assert!(result.stdout.is_empty(), "{text}");
    for part in wanted {
        assert!(text.contains(part), "missing {part}: {text}");
    }
}

#[test]
fn a_non_utf8_cache_home_yields_the_dispatched_executable_bytes_offline_and_online() {
    let input = inputs();
    for online in [false, true] {
        let fixture = isolated();
        // macOS filesystems reject names that are not valid UTF-8; use a non-ASCII name there.
        let leaf: &[u8] = if cfg!(target_os = "macos") {
            "\u{fc}\u{e9}".as_bytes()
        } else {
            b"\xff\xfe"
        };
        let home = PathBuf::from(OsString::from_vec(
            [
                fixture.path().join("cache").as_os_str().as_bytes(),
                b"/",
                leaf,
            ]
            .concat(),
        ));
        select(&fixture.path().join("cwd/.winterrc"), "hub", "1.0.0");
        let executable =
            write_cached_component(&home, "hub", "1.0.0", StandIn::Copy(&input.process_fixture))
                .unwrap();
        let source = FixtureReleaseSource::new().unwrap();
        let with = |args: &[&str]| {
            let mut call = call(&fixture, &input, online.then_some(&source), args);
            call.env
                .insert("XDG_CACHE_HOME".into(), home.clone().into());
            call
        };

        let result = invoke(with(&["which", "hub"])).unwrap();

        assert_eq!(result.termination, Termination::Code(0), "online {online}");
        assert!(result.stderr.is_empty(), "online {online}");
        let mut want = executable.clone().into_os_string().into_vec();
        want.push(b'\n');
        assert_eq!(result.stdout, want, "online {online}");
        assert!(source.requests().is_empty(), "online {online}");

        let ran = invoke(with(&["hub"])).unwrap();
        let record = Record::decode(&ran.stdout).expect("the stand-in ran");
        assert_eq!(
            record.argv[0].as_bytes(),
            &result.stdout[..result.stdout.len() - 1]
        );
    }
}

#[test]
fn unselected_missing_invalid_unusable_and_unreadable_inputs_exit_1() {
    let input = inputs();
    for online in [false, true] {
        let source = FixtureReleaseSource::new().unwrap();
        let source = online.then_some(&source);

        let fixture = isolated();
        let result = invoke(call(&fixture, &input, source, &["which", "runner"])).unwrap();
        refused(
            &result,
            &["winter: cannot locate runner: no version is selected"],
        );

        select(&fixture.path().join("cwd/.winterrc"), "runner", "2.0.0");
        let result = invoke(call(&fixture, &input, source, &["which", "runner"])).unwrap();
        refused(
            &result,
            &[
                "winter: cannot locate runner 2.0.0",
                "winter install runner 2.0.0",
            ],
        );
        assert!(
            !fixture.path().join("cache/winter").exists(),
            "online {online}"
        );

        fs::write(
            fixture.path().join("cwd/.winterrc"),
            "[versions]\nrunner = 2\n",
        )
        .unwrap();
        let result = invoke(call(&fixture, &input, source, &["which", "runner"])).unwrap();
        refused(
            &result,
            &["winter: cannot locate runner: invalid configuration"],
        );

        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let file = fixture.path().join("cwd/.winterrc");
            fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
            let result = invoke(call(&fixture, &input, source, &["which", "runner"])).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            refused(&result, &["winter: cannot locate runner", ".winterrc"]);
        }

        for refusal in Refusal::ALL {
            let fixture = isolated();
            select(&fixture.path().join("cwd/.winterrc"), "hub", "1.0.0");
            let tree = fixture.path();
            refusal.plant(
                &tree.join("cache"),
                &tree.join("tmp/aside"),
                "hub",
                &input.process_fixture,
            );
            let result = invoke(call(&fixture, &input, source, &["which", "hub"])).unwrap();
            refused(
                &result,
                &["winter: cannot locate hub 1.0.0", refusal.cause()],
            );
        }
        if let Some(source) = source {
            assert!(source.requests().is_empty());
        }
    }
}

#[test]
fn capture_and_write_failures_exit_126_and_1() {
    let input = inputs();
    let fixture = isolated();
    select(&fixture.path().join("cwd/.winterrc"), "hub", "1.0.0");
    write_cached_component(
        &fixture.path().join("cache"),
        "hub",
        "1.0.0",
        StandIn::Copy(&input.process_fixture),
    )
    .unwrap();

    let mut no_home = call(&fixture, &input, None, &["which", "hub"]);
    no_home.env.remove(&OsString::from("HOME"));
    no_home
        .env
        .insert("XDG_CACHE_HOME".into(), "relative".into());
    let result = invoke(no_home).unwrap();
    assert_eq!(result.termination, Termination::Code(126));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).starts_with("winter: cannot locate hub: HOME"));

    let mut unwritable = call(&fixture, &input, None, &["which", "hub"]);
    unwritable.reject_reply_writes = Some(ReplyStream::Stdout);
    let result = invoke(unwritable).unwrap();
    assert_eq!(result.termination, Termination::Code(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("failed to write reply"));

    let mut help = call(&fixture, &input, None, &["which", "--help"]);
    help.env.clear();
    let result = invoke(help).unwrap();
    assert_eq!(result.termination, Termination::Code(0));
    assert!(String::from_utf8_lossy(&result.stdout).contains("winter which <ROLE>"));
}
