//! `UnixProcess` observed across a real replacement, through `winter-process-fixture`.

use super::*;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use winter_test_harness::Invocation;

/// Writes `0=open 1=closed ...` for the listed descriptors to `$1`. Every state is read before
/// the redirection, which would itself occupy a closed descriptor.
pub(super) const DESCRIPTORS: &str = "r=; for n in 0 1 2 7; do \
    if [ -e /dev/fd/$n ]; then r=\"$r $n=open\"; else r=\"$r $n=closed\"; fi; \
    done; printf '%s' \"$r\" > \"$1\"";

fn replace(fixture: &RuntimeFixture, options: &[&str], command: &[&str]) -> Invocation {
    let mut call = fixture.invocation(inputs().process_fixture);
    call.args = args(options);
    call.args.push("--".into());
    call.args.extend(args(command));
    call
}

fn text(path: &Path) -> &str {
    path.to_str().expect("fixture paths are UTF-8")
}

fn succeed(call: Invocation) -> Observation {
    let result = invoke(call).unwrap();
    assert_eq!(
        result.termination,
        Termination::Code(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result
}

/// Writes an executable from a child process. A write descriptor held by this process could be
/// copied into another test's fork and make the fixture's `execve` fail with `ETXTBSY`.
pub(super) fn executable(fixture: &RuntimeFixture, path: &Path, body: &str) {
    let mut call = fixture.invocation("/bin/sh");
    call.args = args(&[
        "-c",
        "printf '%s' \"$2\" > \"$1\" && /bin/chmod 700 \"$1\"",
        "writer",
        text(path),
        body,
    ]);
    succeed(call);
}

/// Runs a call whose replacement must fail and returns the fixture's report.
fn fail(call: Invocation) -> String {
    let result = invoke(call).unwrap();
    let report = String::from_utf8(result.stderr).unwrap();
    assert_eq!(result.termination, Termination::Code(70), "{report}");
    assert!(result.stdout.is_empty());
    report
}

#[test]
fn working_directory_is_inherited_unless_supplied() {
    let fixture = RuntimeFixture::new().unwrap();
    let other = fixture.path().join("tmp");
    for (options, expected) in [
        (vec![], fixture.path().join("cwd")),
        (vec!["--cwd", text(&other)], other.clone()),
    ] {
        let result = succeed(replace(&fixture, &options, &["/bin/pwd", "-P"]));
        let mut want = expected.canonicalize().unwrap().into_os_string();
        want.push("\n");
        assert_eq!(result.stdout, want.as_bytes());
    }
}

#[test]
fn environment_is_exactly_the_requests() {
    let fixture = RuntimeFixture::new().unwrap();
    let mut call = replace(&fixture, &[], &["/usr/bin/env", "-0"]);
    let mut options = Vec::new();
    for entry in [&b"KEEP=a=b c"[..], b"RAW=\xff\xfe", b"EMPTY="] {
        options.push("--env".into());
        options.push(OsString::from_vec(entry.to_vec()));
    }
    call.args.splice(0..0, options);
    call.env
        .insert("WINTER_FIXTURE_MARKER".into(), "own".into());

    let result = succeed(call);

    let mut seen: Vec<&[u8]> = result
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    seen.sort();
    assert_eq!(seen, [&b"EMPTY="[..], b"KEEP=a=b c", b"RAW=\xff\xfe"]);
}

#[test]
fn standard_streams_pass_through() {
    let fixture = RuntimeFixture::new().unwrap();
    let mut call = replace(
        &fixture,
        &[],
        &["/bin/sh", "-c", "/bin/cat; printf diagnostic >&2"],
    );
    call.stdin = vec![0xff, 0x00, b'\n', 0xfe];
    let result = succeed(call);
    assert_eq!(result.stdout, [0xff, 0x00, b'\n', 0xfe]);
    assert_eq!(result.stderr, b"diagnostic");
}

#[test]
fn descriptor_states_survive_replacement() {
    let fixture = RuntimeFixture::new().unwrap();
    let record = fixture.path().join("tmp/descriptors");
    for (options, expected) in [
        (&[][..], " 0=open 1=open 2=open 7=closed"),
        (&["--inherit-fd", "7"], " 0=open 1=open 2=open 7=open"),
        (
            &["--close", "0", "--close", "1", "--close", "2"],
            " 0=closed 1=closed 2=closed 7=closed",
        ),
        (
            &["--close", "1", "--inherit-fd", "7"],
            " 0=open 1=closed 2=open 7=open",
        ),
        (
            &[
                "--inherit-fd",
                "7",
                "--close",
                "0",
                "--close",
                "1",
                "--close",
                "2",
            ],
            " 0=closed 1=closed 2=closed 7=open",
        ),
    ] {
        let command = ["/bin/sh", "-c", DESCRIPTORS, "observer", text(&record)];
        succeed(replace(&fixture, options, &command));
        assert_eq!(
            fs::read_to_string(&record).unwrap(),
            expected,
            "{options:?}"
        );
        fs::remove_file(&record).unwrap();
    }
}

#[test]
fn embedded_nul_is_invalid_input_and_runs_nothing() {
    let fixture = RuntimeFixture::new().unwrap();
    let marker = fixture.path().join("tmp/marker");
    let script = "printf ran > \"$1\"";
    let command = ["/bin/sh", "-c", script, "observer", text(&marker)];
    for field in ["executable", "argument", "env", "cwd"] {
        let options = ["--inherit-fd", "7", "--nul", field];
        let report = fail(replace(&fixture, &options, &command));
        assert!(report.contains("kind=InvalidInput"), "{field}: {report}");
        assert!(report.contains("fd 7 closed"), "{field}: {report}");
        assert!(!marker.exists(), "{field}");
    }
    // Positive control: without the NUL the same command runs.
    succeed(replace(&fixture, &[], &command));
    assert_eq!(fs::read(&marker).unwrap(), b"ran");
}

#[test]
fn failed_replacement_closes_descriptors_and_never_falls_back_to_a_shell() {
    let fixture = RuntimeFixture::new().unwrap();
    let marker = fixture.path().join("tmp/marker");
    let script = fixture.path().join("tmp/noshebang");
    let body = format!("printf ran > '{}'\n", marker.display());
    executable(&fixture, &script, &body);
    let absent = fixture.path().join("tmp/absent");
    let cwd = fixture.path().join("cwd");

    for (options, target, errno) in [
        (&["--inherit-fd", "7"][..], &script, libc::ENOEXEC),
        (&["--inherit-fd", "7"], &absent, libc::ENOENT),
        (
            &["--inherit-fd", "7", "--cwd", text(&absent)],
            &script,
            libc::ENOENT,
        ),
        (
            &["--inherit-fd", "7", "--cwd", text(&cwd)],
            &script,
            libc::ENOEXEC,
        ),
    ] {
        let report = fail(replace(&fixture, options, &[text(target)]));
        assert!(report.contains(&format!("errno={errno}\n")), "{report}");
        assert!(report.contains("fd 7 closed"), "{report}");
        assert!(!marker.exists(), "a shell ran the script");
    }
}

#[test]
fn bare_names_are_never_searched_on_path() {
    let fixture = RuntimeFixture::new().unwrap();
    let marker = fixture.path().join("tmp/marker");
    let directory = fixture.path().join("bin");
    let target = directory.join("bare-target");
    let body = format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display());
    executable(&fixture, &target, &body);
    let entry = format!("PATH={}", text(&directory));

    // Both environments offer the directory: the fixture's own and the request's.
    let mut call = replace(&fixture, &["--env", &entry], &["bare-target"]);
    call.env
        .insert("PATH".into(), directory.clone().into_os_string());
    let report = fail(call);

    assert!(
        report.contains(&format!("errno={}\n", libc::ENOENT)),
        "{report}"
    );
    assert!(!marker.exists(), "the name was searched on PATH");
    // Positive control: the same file runs when named by its path.
    succeed(replace(&fixture, &[], &[text(&target)]));
    assert_eq!(fs::read(&marker).unwrap(), b"ran");
}

#[test]
fn termination_by_signal_restores_the_default_disposition_and_unblocks() {
    let fixture = RuntimeFixture::new().unwrap();
    for setup in [
        &[][..],
        &["--ignore"],
        &["--block"],
        &["--ignore", "--block"],
    ] {
        let mut call = fixture.invocation(inputs().process_fixture);
        call.args = args(&["--raise", &libc::SIGTERM.to_string()]);
        call.args.extend(args(setup));
        let result = invoke(call).unwrap();
        assert_eq!(
            result.termination,
            Termination::Signal(libc::SIGTERM),
            "{setup:?}"
        );
    }
    // A signal that is ignored by default does not end the process, and the call returns.
    let mut call = fixture.invocation(inputs().process_fixture);
    call.args = args(&["--raise", &libc::SIGCHLD.to_string()]);
    assert_eq!(invoke(call).unwrap().termination, Termination::Code(0));
}
