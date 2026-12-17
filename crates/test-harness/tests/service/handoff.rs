//! What survives the launcher becoming a component or Python: the process, its inputs and
//! streams, its end, and the invocation-aware help of a handoff version 1 component. A `run` of
//! an exact release hands over exactly as the group's own dispatch does.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use winter_test_harness::{
    Control, Invocation, Observation, Record, ReplyStream, StandIn, Termination, TestSignal,
    invoke, start, write_cached_component,
};

use super::legacy_fixture::{Legacy, published, set};
use super::{Inputs, executable, inputs};

const ROLES: [&str; 3] = ["workspace", "hub", "runner"];
const STDIN: &[u8] = b"in\0\xff\n\r";

/// The route a case launches by.
#[derive(Clone, Copy, Debug)]
enum Route {
    Modern(&'static str),
    /// `winter run <role> 1.0.0 -- ...`, against a selection of another, uncached release.
    Run(&'static str),
    Legacy,
}

const ROUTES: [Route; 7] = [
    Route::Modern("workspace"),
    Route::Modern("hub"),
    Route::Modern("runner"),
    Route::Run("workspace"),
    Route::Run("hub"),
    Route::Run("runner"),
    Route::Legacy,
];

fn native(bytes: &[u8]) -> OsString {
    OsString::from_vec(bytes.to_vec())
}

fn tail() -> Vec<OsString> {
    vec![
        "a b".into(),
        OsString::new(),
        native(b"\xff"),
        "--help".into(),
        "--".into(),
        "-v".into(),
        "--offline".into(),
        "--".into(),
    ]
}

/// Selects and caches a recording component for `role`.
fn component(tree: &Legacy, input: &Inputs, role: &str) -> PathBuf {
    cached(tree, input, role, "1.0.0")
}

/// Caches a recording component for `role` at 1.0.0 and selects `selected`.
fn cached(tree: &Legacy, input: &Inputs, role: &str, selected: &str) -> PathBuf {
    fs::write(
        tree.root.join(".winterrc"),
        format!("[versions]\n{role} = \"{selected}\"\n"),
    )
    .unwrap();
    write_cached_component(
        &tree.path("cache"),
        role,
        "1.0.0",
        StandIn::Copy(&input.process_fixture),
    )
    .unwrap()
}

/// Caches the component `route` launches; a `run` finds another, uncached release selected.
fn prepare_route(tree: &Legacy, input: &Inputs, route: Route) {
    match route {
        Route::Modern(role) => {
            component(tree, input, role);
        }
        Route::Run(role) => {
            cached(tree, input, role, "9.9.9");
        }
        Route::Legacy => {}
    }
}

/// A launch by `route` of `tail`, with native values among its inherited variables.
fn launch(tree: &Legacy, input: &Inputs, route: Route) -> Invocation {
    let mut args: Vec<OsString> = match route {
        Route::Modern(role) => vec![role.into()],
        Route::Run(role) => ["run", role, "1.0.0", "--"].map(Into::into).to_vec(),
        Route::Legacy => vec!["ws".into()],
    };
    args.extend(tail());
    let mut call = tree.call(input, &args);
    call.env.insert(native(b"PROBE\xfe"), native(b"\xfd a=b"));
    for (name, value) in [
        ("EMPTY", ""),
        ("WINTER_INVOKED_AS", "stale"),
        ("PYTHONHOME", "/stale/python"),
        ("VIRTUAL_ENV", "/stale/venv"),
    ] {
        set(&mut call, name, value);
    }
    call
}

fn descriptor_numbers(record: &Record) -> Vec<i32> {
    record.descriptors.iter().map(|open| open.number).collect()
}

/// Checks `record` against what `route` hands the program launched by `call`.
fn assert_handed_over(
    tree: &Legacy,
    route: Route,
    call_env: Vec<(OsString, OsString)>,
    record: &Record,
) {
    let mut env: std::collections::BTreeMap<OsString, OsString> = call_env.into_iter().collect();
    let (program, mut argv, cwd) = match route {
        Route::Modern(role) | Route::Run(role) => {
            env.insert("WINTER_INVOKED_AS".into(), format!("winter {role}").into());
            let release = tree
                .path("cache/winter/versions")
                .join(role)
                .join("1.0.0")
                .join(winter_test_harness::HOST_TARGET);
            let program = release.join(format!("bin/winter-{role}"));
            (program, Vec::new(), tree.root.clone())
        }
        Route::Legacy => {
            let venv = tree.cli.join(".venv");
            env.remove(&OsString::from("WINTER_INVOKED_AS"));
            env.remove(&OsString::from("PYTHONHOME"));
            let mut path = venv.join("bin").into_os_string();
            path.push(":");
            path.push(tree.path("bin"));
            env.insert("PATH".into(), path);
            env.insert("VIRTUAL_ENV".into(), venv.clone().into());
            env.insert("WINTER_INVOCATION_CWD".into(), tree.root.clone().into());
            // The launch instant is the launcher's; the dispatch cases check its value.
            let launched = record
                .variable("WINTER_LAUNCH_TIME")
                .expect("a launch time");
            env.insert("WINTER_LAUNCH_TIME".into(), launched.clone());
            (
                venv.join("bin/winter"),
                vec![OsString::from("ws")],
                tree.cli.clone(),
            )
        }
    };
    argv.insert(0, program.into_os_string());
    argv.extend(tail());
    assert_eq!(record.argv, argv, "{route:?}");
    assert_eq!(record.cwd, cwd, "{route:?}");
    let mut found = record.env.clone();
    found.sort();
    assert_eq!(found, env.into_iter().collect::<Vec<_>>(), "{route:?}");
}

#[test]
fn the_program_is_the_launcher_with_its_inputs_streams_and_exit() {
    let input = inputs();
    // What a program started without the launcher finds open beyond its standard streams.
    let ambient = {
        let tree = Legacy::new(&input);
        let program = component(&tree, &input, "hub");
        let observed = invoke(tree.fixture.invocation(program)).unwrap();
        descriptor_numbers(&Record::decode(&observed.stdout).unwrap())
    };
    for route in ROUTES {
        let tree = Legacy::new(&input);
        prepare_route(&tree, &input, route);
        // The first legacy launch synchronizes, and the others find the venv warm.
        for (number, code) in [0_u8, 1, 37, 255].into_iter().enumerate() {
            let report = tree.path(&format!("tmp/report-{number}"));
            let mut call = launch(&tree, &input, route);
            call.stdin = STDIN.to_vec();
            set(&mut call, Control::REPORT, &report);
            set(&mut call, Control::ECHO, "1");
            call.env
                .insert(Control::STDERR.into(), native(b"err \xff\xfe\n"));
            set(&mut call, Control::EXIT, code.to_string());
            let env = call.env.clone().into_iter().collect();

            let observed = invoke(call).unwrap();

            assert_eq!(
                observed.termination,
                Termination::Code(code.into()),
                "{route:?}"
            );
            assert_eq!(observed.stdout, STDIN, "{route:?}");
            assert_eq!(observed.stderr, b"err \xff\xfe\n", "{route:?}");
            assert!(observed.survivors.is_empty(), "{route:?}");
            let record = published(&report);
            assert_eq!(record.pid, observed.spawned_pid, "{route:?}");
            assert_handed_over(&tree, route, env, &record);
            // The entry's guard does not survive the replacement.
            if !matches!(route, Route::Legacy) {
                assert_eq!(descriptor_numbers(&record), ambient, "{route:?}");
            }
        }
        let synchronized = matches!(route, Route::Legacy);
        assert_eq!(tree.runs().len(), usize::from(synchronized), "{route:?}");
        tree.assert_no_decoy_ran();
    }
}

#[test]
fn a_signal_ends_the_program_the_launcher_became() {
    let input = inputs();
    for route in [Route::Modern("hub"), Route::Run("hub"), Route::Legacy] {
        let tree = Legacy::new(&input);
        prepare_route(&tree, &input, route);
        for (signal, number) in [
            (TestSignal::Interrupt, libc::SIGINT),
            (TestSignal::Terminate, libc::SIGTERM),
        ] {
            let report = tree.path(&format!("tmp/report-{number}"));
            let mut call = launch(&tree, &input, route);
            set(&mut call, Control::REPORT, &report);
            set(&mut call, Control::HOLD, tree.path("tmp/never"));
            let mut running = start(call).unwrap();
            running
                .wait_for(ReplyStream::Stderr, Control::HELD)
                .unwrap();
            assert_eq!(published(&report).pid, running.pid(), "{route:?}");
            assert_eq!(running.members().unwrap(), [running.pid()], "{route:?}");

            running.signal(signal).unwrap();

            let observed = running.finish().unwrap();
            assert_eq!(
                observed.termination,
                Termination::Signal(number),
                "{route:?}"
            );
            assert_eq!(observed.stderr, Control::HELD, "{route:?}");
            assert!(observed.survivors.is_empty(), "{route:?}");
        }
    }
}

#[test]
fn a_handoff_component_names_itself_as_it_was_invoked() {
    let input = inputs();
    for role in ROLES {
        let tree = Legacy::new(&input);
        let cached = component(&tree, &input, role);
        let name = format!("winter-{role}");
        let handoff = |mut call: Invocation, args: &[&str]| -> Observation {
            call.args.extend(args.iter().map(OsString::from));
            set(&mut call, Control::HANDOFF, "1");
            let observed = invoke(call).unwrap();
            assert!(observed.survivors.is_empty());
            observed
        };
        let launched = |args: &[&str]| handoff(tree.call(&input, &[role]), args);
        let direct = |value: Option<&str>, args: &[&str]| {
            let mut call = tree.fixture.invocation(&cached);
            if let Some(value) = value {
                set(&mut call, "WINTER_INVOKED_AS", value);
            }
            handoff(call, args)
        };
        let assert_prefix = |run: &dyn Fn(&[&str]) -> Observation, prefix: &str| {
            for (args, line) in [
                (&[][..], format!("Usage: {prefix} <command>")),
                (&["--help"], format!("Usage: {prefix} <command>")),
                (
                    &["help", "nested"],
                    format!("Usage: {prefix} nested <command>"),
                ),
                (
                    &["nested", "--help"],
                    format!("Usage: {prefix} nested <command>"),
                ),
                (&["examples"], format!("  {prefix} nested run")),
            ] {
                let observed = run(args);
                assert_eq!(observed.termination, Termination::Code(0), "{args:?}");
                assert!(observed.stderr.is_empty(), "{args:?}");
                let text = String::from_utf8(observed.stdout).unwrap();
                assert!(text.lines().any(|found| found == line), "{args:?}: {text}");
            }
            let observed = run(&["bogus"]);
            assert_eq!(observed.termination, Termination::Code(2));
            assert!(observed.stdout.is_empty());
            let text = String::from_utf8(observed.stderr).unwrap();
            let usage = format!("Usage: {prefix} <command>");
            assert!(text.lines().any(|found| found == usage), "{text}");
            assert!(text.starts_with(&format!("{prefix}: ")), "{text}");
            let version = run(&["--version"]);
            assert_eq!(version.stdout, format!("{name} 0.0.0-fixture\n").as_bytes());
        };

        assert_prefix(&launched, &format!("winter {role}"));
        assert_prefix(&|args| direct(None, args), &name);
        assert_prefix(&|args| direct(Some(""), args), &name);

        let observed = launched(&["spawn"]);
        assert_eq!(observed.termination, Termination::Code(0));
        let child = Record::decode(&observed.stdout).expect("only the child writes stdout");
        assert_ne!(child.pid, observed.spawned_pid);
        assert_eq!(child.variable("WINTER_INVOKED_AS"), None);
        assert!(child.variable("HOME").is_some());
        tree.assert_no_decoy_ran();
    }
}

/// A launcher failure: this code, no output and every line under `prefix` naming `cause`.
fn assert_refused(call: Invocation, code: i32, prefix: &str, cause: &str) {
    let observed = invoke(call).unwrap();
    let text = String::from_utf8_lossy(&observed.stderr);
    assert_eq!(observed.termination, Termination::Code(code), "{text}");
    assert!(observed.stdout.is_empty(), "something was launched: {text}");
    assert!(observed.survivors.is_empty());
    assert!(text.lines().all(|line| line.starts_with(prefix)), "{text}");
    assert!(text.contains(cause), "{cause}: {text}");
}

fn os_error(code: i32) -> String {
    io::Error::from_raw_os_error(code).to_string()
}

#[test]
fn an_unrunnable_target_is_the_launchers_failure() {
    let input = inputs();
    // Neither a kernel image format nor an interpreter line.
    let invalid = "\u{7f}X\u{1}\u{2}\u{3}";
    let modern = Legacy::new(&input);
    let target = component(&modern, &input, "hub");
    let unusable = format!("unusable executable {}", target.display());
    for (cause, body, mode) in [
        (unusable.clone(), None, 0o700),
        (unusable.clone(), Some("#!/bin/sh\n"), 0o644),
        // Only the loader can tell, so the replacement is what fails.
        (os_error(libc::ENOEXEC), Some(invalid), 0o700),
    ] {
        fs::remove_file(&target).unwrap();
        if let Some(body) = body {
            executable(&modern.fixture, &target, body.as_bytes());
            fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(mode))
                .unwrap();
        }
        let call = modern.call(&input, &["hub"]);
        assert_refused(call, 126, "winter: cannot run hub 1.0.0", &cause);
        if body.is_none() {
            // Something to remove in the next round.
            fs::write(&target, "").unwrap();
        }
    }
    modern.assert_no_decoy_ran();

    // A legacy entrypoint that is missing or not executable is stale, so the synchronizer is
    // what can leave one.
    for (install, code, cause) in [
        ("none", 127, libc::ENOENT),
        ("unexecutable", 126, libc::EACCES),
        ("invalid", 126, libc::ENOEXEC),
    ] {
        let tree = Legacy::new(&input);
        let mut call = tree.call(&input, &["ws"]);
        set(&mut call, Control::UV_INSTALL, install);
        assert_refused(
            call,
            code,
            "winter: cannot run legacy workspace: ",
            &os_error(cause),
        );
        assert_eq!(tree.runs().len(), 1, "{install}");
        tree.assert_no_decoy_ran();
    }
}

#[test]
fn a_started_program_that_fails_speaks_for_itself() {
    let input = inputs();
    let tree = Legacy::new(&input);
    component(&tree, &input, "hub");
    for group in [&["hub"][..], &["run", "hub", "1.0.0", "--"], &["ws"]] {
        for code in [126, 127] {
            let mut call = tree.call(&input, group);
            set(&mut call, Control::REPORT, tree.path("tmp/report"));
            set(&mut call, Control::STDERR, "own diagnostic\n");
            set(&mut call, Control::EXIT, code.to_string());
            let observed = invoke(call).unwrap();
            assert_eq!(observed.termination, Termination::Code(code), "{group:?}");
            assert_eq!(observed.stderr, b"own diagnostic\n", "{group:?}");
            assert!(observed.stdout.is_empty());
        }
    }
    tree.assert_no_decoy_ran();

    // The decoys do run when something asks `PATH` for them.
    let mut call = tree.fixture.invocation("/bin/sh");
    call.args = vec!["-c".into(), "winter; sh".into()];
    assert_eq!(invoke(call).unwrap().termination, Termination::Code(0));
    for name in ["winter", "sh"] {
        assert!(tree.path(&format!("tmp/decoy-{name}")).exists(), "{name}");
    }
}
