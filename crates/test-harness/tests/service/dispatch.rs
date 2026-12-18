//! The built launcher dispatching to cached component and legacy Python stand-ins.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use winter_test_harness::{
    Control, FailureKind, FixtureReleaseSource, Invocation, Observation, Record, ReplyStream,
    RuntimeFixture, StandIn, Termination, UvEnd, enable_legacy, invoke, live_processes,
    online_invocation, start, write_cached_component, write_legacy_source, write_script,
    write_stub_uv,
};

use super::process_adapter::DESCRIPTORS;
use super::refused_entries::Refusal;
use super::{Inputs, inputs, isolated};

const ROLES: [&str; 3] = ["workspace", "hub", "runner"];
const LEGACY_FAILURE: &str = "winter: cannot run legacy workspace: ";

fn native(bytes: &[u8]) -> OsString {
    OsString::from_vec(bytes.to_vec())
}

/// A launcher invocation from the fixture's `cwd`.
fn launcher<S: AsRef<std::ffi::OsStr>>(
    fixture: &RuntimeFixture,
    input: &Inputs,
    args: &[S],
) -> Invocation {
    let mut call = fixture.invocation(&input.cli);
    call.args = args.iter().map(|a| a.as_ref().to_os_string()).collect();
    call
}

fn observe(call: Invocation) -> Observation {
    invoke(call).unwrap()
}

fn error_text(result: &Observation) -> String {
    String::from_utf8_lossy(&result.stderr).into_owned()
}

/// The record of a stand-in the launcher became.
fn recorded(result: &Observation) -> Record {
    assert_eq!(
        result.termination,
        Termination::Code(0),
        "{}",
        error_text(result)
    );
    assert!(result.stderr.is_empty(), "{}", error_text(result));
    let record = Record::decode(&result.stdout).expect("only the stand-in writes stdout");
    assert_eq!(record.pid, result.spawned_pid, "not a same-PID replacement");
    record
}

/// A launcher failure with this exit code, nothing on stdout and every `wanted` on stderr.
fn refused(call: Invocation, code: i32, wanted: &[&str]) {
    let args = call.args.clone();
    let result = observe(call);
    let text = error_text(&result);
    assert_eq!(
        result.termination,
        Termination::Code(code),
        "{args:?}: {text}"
    );
    assert!(result.stdout.is_empty(), "{args:?} launched something");
    for part in wanted {
        assert!(text.contains(part), "{args:?}: missing {part}: {text}");
    }
}

fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort();
    values
}

/// The invocation's environment as a stand-in should receive it from modern dispatch.
fn handed_over(call: &Invocation, role: &str) -> Vec<(OsString, OsString)> {
    let mut env = call.env.clone();
    env.insert("WINTER_INVOKED_AS".into(), format!("winter {role}").into());
    env.into_iter().collect()
}

fn select(file: &Path, role: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("[versions]\n{role} = \"1.0.0\"\n")).unwrap();
}

fn cache(cache_home: &Path, role: &str, stand_in: StandIn) -> PathBuf {
    write_cached_component(cache_home, role, "1.0.0", stand_in).unwrap()
}

/// A legacy workspace at the fixture's `cwd`, a stub uv and a decoy `winter` on `PATH`.
struct Workspace {
    fixture: RuntimeFixture,
    root: PathBuf,
    cli: PathBuf,
}

impl Workspace {
    fn new(entrypoint: StandIn) -> Self {
        let fixture = isolated();
        let root = fixture.path().join("cwd");
        let cli = write_legacy_source(&root).unwrap();
        enable_legacy(&root).unwrap();
        let bin = fixture.path().join("bin");
        write_stub_uv(&bin, entrypoint, UvEnd::Success).unwrap();
        let marker = fixture.path().join("tmp/decoy-ran");
        write_script(&bin.join("winter"), &format!(": > '{}'", marker.display())).unwrap();
        Self { fixture, root, cli }
    }

    fn call<S: AsRef<std::ffi::OsStr>>(&self, input: &Inputs, args: &[S]) -> Invocation {
        let mut call = launcher(&self.fixture, input, args);
        call.env.insert(
            "RUNS".into(),
            self.fixture.path().join("tmp/uv-runs").into(),
        );
        call
    }

    fn synchronized(&self) -> bool {
        self.fixture.path().join("tmp/uv-runs").exists()
    }

    fn decoy_ran(&self) -> bool {
        self.fixture.path().join("tmp/decoy-ran").exists()
    }
}

#[test]
fn each_cached_component_launches_with_the_others_absent() {
    let input = inputs();
    for role in ROLES {
        let fixture = isolated();
        select(&fixture.path().join("cwd/.winterrc"), role);
        let executable = cache(
            &fixture.path().join("cache"),
            role,
            StandIn::Copy(&input.process_fixture),
        );
        let tail = [
            OsString::from("a b"),
            OsString::new(),
            native(b"\xff"),
            "--help".into(),
            "-v".into(),
            "--".into(),
            "--winter=x".into(),
        ];
        let mut args = vec![OsString::from(role)];
        args.extend(tail.clone());
        let mut call = launcher(&fixture, &input, &args);
        call.env.insert(native(b"PROBE\xfe"), native(b"\xfd a=b"));
        call.env.insert("EMPTY".into(), OsString::new());
        call.env.insert("WINTER_INVOKED_AS".into(), "stale".into());
        let expected = handed_over(&call, role);

        let record = recorded(&observe(call));

        let mut argv = vec![executable.into_os_string()];
        argv.extend(tail);
        assert_eq!(record.argv, argv);
        assert_eq!(record.cwd, fixture.path().join("cwd"));
        assert_eq!(sorted(record.env), expected);

        for other in ROLES.into_iter().filter(|other| *other != role) {
            let mut call = launcher(&fixture, &input, &[other]);
            call.env.insert("WINTER_OFFLINE".into(), "1".into());
            refused(
                call,
                127,
                &[
                    "winter: cannot run",
                    other,
                    &format!("`winter use {other} <version>`"),
                ],
            );
        }
    }
}

#[test]
fn modern_directories_fall_back_to_home() {
    let input = inputs();
    for value in [None, Some(""), Some("relative")] {
        let fixture = isolated();
        let home = fixture.path().join("home");
        select(&home.join(".config/winter/config.toml"), "hub");
        cache(
            &home.join(".cache"),
            "hub",
            StandIn::Copy(&input.process_fixture),
        );
        let mut call = launcher(&fixture, &input, &["hub"]);
        for key in ["XDG_CONFIG_HOME", "XDG_CACHE_HOME"] {
            match value {
                Some(value) => call.env.insert(key.into(), value.into()),
                None => call.env.remove(&OsString::from(key)),
            };
        }
        let expected = handed_over(&call, "hub");
        assert_eq!(sorted(recorded(&observe(call)).env), expected, "{value:?}");
    }
}

#[test]
fn modern_capture_failures_exit_126_and_legacy_needs_no_home() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    let homeless = |mut call: Invocation| {
        for key in ["HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"] {
            call.env.remove(&OsString::from(key));
        }
        call
    };
    for home in [None, Some("relative")] {
        let mut call = homeless(workspace.call(&input, &["hub"]));
        if let Some(home) = home {
            call.env.insert("HOME".into(), home.into());
        }
        refused(call, 126, &["winter: cannot run hub: ", "HOME"]);
    }
    let record = recorded(&observe(homeless(workspace.call(&input, &["ws"]))));
    assert_eq!(record.argv[1..], ["ws"]);
    assert_eq!(record.variable("HOME"), None);
}

/// A launcher invocation whose working directory is removed before it starts.
fn deleted_cwd(fixture: &RuntimeFixture, input: &Inputs, args: &[&str]) -> Invocation {
    let doomed = fixture.path().join("tmp/doomed");
    fs::create_dir(&doomed).unwrap();
    let mut call = fixture.invocation("/bin/sh");
    call.args = vec![
        "-c".into(),
        "cd \"$1\" && /bin/rmdir \"$1\" && shift && exec \"$@\"".into(),
        "deleted-cwd".into(),
        doomed.into(),
        input.cli.clone().into(),
    ];
    call.args.extend(args.iter().map(OsString::from));
    // No HOME, XDG directory, selection or cache.
    call.env.retain(|key, _| key == "PATH");
    call
}

#[test]
fn foundation_controls_need_no_directory_or_environment() {
    let input = inputs();
    let fixture = isolated();
    for args in [
        &[][..],
        &["-v"],
        &["--verbose"],
        &["-h"],
        &["--help"],
        &["-V"],
        &["--version"],
        &["-vV"],
        &["--verbose", "--version"],
    ] {
        let result = observe(deleted_cwd(&fixture, &input, args));
        let text = error_text(&result);
        assert_eq!(result.termination, Termination::Code(0), "{args:?}: {text}");
        assert!(
            !result.stdout.is_empty() && text.is_empty(),
            "{args:?}: {text}"
        );
    }
    // The same launch of a dispatch route does need the directory.
    refused(
        deleted_cwd(&fixture, &input, &["hub"]),
        126,
        &["winter: cannot run hub: cannot read the working directory"],
    );
    refused(
        deleted_cwd(&fixture, &input, &["ws"]),
        126,
        &[LEGACY_FAILURE, "cannot read the working directory"],
    );
}

fn epoch() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap()
}

/// Reads `digits.digits` epoch seconds.
fn seconds(value: &OsString) -> Duration {
    let (secs, fraction) = value.to_str().unwrap().split_once('.').unwrap();
    assert_eq!(fraction.len(), 9, "{value:?}");
    Duration::new(secs.parse().unwrap(), fraction.parse().unwrap())
}

/// Runs a legacy call and checks what Python received: the selected `source`, `args`, the
/// target's CLI directory and the launcher's own metadata.
fn assert_python(call: Invocation, source: &Path, args: &[&str], cwd: &Path, invoked_in: &Path) {
    let mut call = call;
    call.env.insert("WINTER_LAUNCH_TIME".into(), "1.5".into());
    call.env
        .insert("WINTER_INVOCATION_CWD".into(), "/stale".into());
    let spelled = call.args.clone();
    let before = epoch();
    let result = observe(call);
    let after = epoch();
    let record = recorded(&result);
    assert_eq!(
        record.argv[0],
        source.join(".venv/bin/winter").into_os_string(),
        "{spelled:?}"
    );
    assert_eq!(record.argv[1..], *args, "{spelled:?}");
    assert_eq!(record.cwd, cwd);
    assert_eq!(
        record.variable("WINTER_INVOCATION_CWD").unwrap(),
        invoked_in.as_os_str()
    );
    let launched = seconds(record.variable("WINTER_LAUNCH_TIME").unwrap());
    assert!(
        before <= launched && launched <= after,
        "{before:?} {launched:?} {after:?}"
    );
}

#[test]
fn enabled_python_launches_for_every_spelling() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    let nested = workspace.root.join("a/b");
    fs::create_dir_all(&nested).unwrap();
    let from_nested = |args: &[&str]| {
        let mut call = workspace.call(&input, args);
        call.cwd = nested.clone();
        call
    };
    for args in [&["ws", "status"][..], &["--opt", "v", "service", "status"]] {
        let call = from_nested(args);
        assert_python(call, &workspace.cli, args, &workspace.cli, &nested);
    }
    // The run record that the refusal cases rely on is written.
    assert!(workspace.synchronized());

    // The override tree supplies Python only: the target and its permission stay.
    let other = workspace.fixture.path().join("tmp/other source");
    let selected = write_legacy_source(&other).unwrap();
    let flag = [b"--winter=", other.as_os_str().as_bytes()].concat();
    let call = {
        let mut call = from_nested(&[]);
        call.args = vec![native(&flag), "service".into(), "status".into()];
        call
    };
    assert_python(
        call,
        &selected,
        &["service", "status"],
        &workspace.cli,
        &nested,
    );
    assert!(!workspace.decoy_ran());
}

/// The leading flag is the launcher's alone: it is removed before the component or Python
/// receives its arguments, the native tail keeps every byte and its own `--offline`, and no
/// offline variable is added to the environment either receives.
#[test]
fn the_offline_flag_is_consumed_and_never_synthesized() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    select(&workspace.root.join(".winterrc"), "hub");
    let executable = cache(
        &workspace.fixture.path().join("cache"),
        "hub",
        StandIn::Copy(&input.process_fixture),
    );
    let tail = || vec![OsString::from("--offline"), native(b"\xff"), "--".into()];
    for leading in [&["--offline"][..], &["--offline", "--offline"]] {
        let mut args: Vec<OsString> = leading.iter().map(OsString::from).collect();
        args.push("hub".into());
        args.extend(tail());
        let call = workspace.call(&input, &args);
        let expected = handed_over(&call, "hub");
        let record = recorded(&observe(call));
        let mut argv = vec![executable.clone().into_os_string()];
        argv.extend(tail());
        assert_eq!(record.argv, argv, "{leading:?}");
        assert!(record.variable("WINTER_OFFLINE").is_none());
        assert_eq!(sorted(record.env), expected, "{leading:?}");

        let mut args: Vec<OsString> = leading.iter().map(OsString::from).collect();
        args.extend(["-v".into(), "ws".into()]);
        args.extend(tail());
        let result = observe(workspace.call(&input, &args));
        assert_eq!(
            result.termination,
            Termination::Code(0),
            "{}",
            error_text(&result)
        );
        let record = Record::decode(&result.stdout).unwrap();
        let mut argv = vec![
            workspace.cli.join(".venv/bin/winter").into_os_string(),
            "-v".into(),
            "ws".into(),
        ];
        argv.extend(tail());
        assert_eq!(record.argv, argv, "{leading:?}");
        assert!(record.variable("WINTER_OFFLINE").is_none());
    }
    // An inherited setting reaches both unchanged, and an invalid one does not stop Python.
    for value in ["1", "yes"] {
        for args in [&["--offline", "hub"][..], &["--offline", "ws"]] {
            let mut call = workspace.call(&input, args);
            call.env.insert("WINTER_OFFLINE".into(), value.into());
            let result = observe(call);
            assert_eq!(
                result.termination,
                Termination::Code(0),
                "{}",
                error_text(&result)
            );
            let record = Record::decode(&result.stdout).unwrap();
            assert_eq!(
                record.variable("WINTER_OFFLINE").map(OsString::as_os_str),
                Some(std::ffi::OsStr::new(value)),
                "{args:?}"
            );
        }
    }
    assert!(!workspace.decoy_ran());
}

#[test]
fn init_bootstraps_the_current_directory() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    let fresh = workspace.fixture.path().join("tmp/fresh");
    let cli = write_legacy_source(&fresh).unwrap();
    let mut call = workspace.call(&input, &["init", "--json"]);
    call.cwd = fresh.clone();

    assert_python(call, &cli, &["ws", "init", "--json"], &cli, &fresh);

    assert_eq!(fs::read(fresh.join(".winter/config.toml")).unwrap(), b"");
    assert!(!workspace.decoy_ran());
}

/// The refusals of a missing selection or release, each offline control alone and both
/// together: a component group never falls back to Python or the `winter` on `PATH`.
#[test]
fn explicit_groups_never_fall_back_to_python() {
    let input = inputs();
    // The flag is enabled, and a legacy launch from here would synchronize.
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    let offline = |role: &str, flag: bool, variable: bool| {
        let args: Vec<&str> = flag
            .then_some("--offline")
            .into_iter()
            .chain([role])
            .collect();
        let mut call = workspace.call(&input, &args);
        if variable {
            call.env.insert("WINTER_OFFLINE".into(), "1".into());
        }
        call
    };
    let controls = [(true, false), (false, true), (true, true)];
    for role in ROLES {
        for (flag, variable) in controls {
            let call = offline(role, flag, variable);
            refused(call, 127, &["winter: cannot run", "no version is selected"]);
        }
    }
    for role in ROLES {
        fs::write(
            workspace.root.join(".winterrc"),
            format!("[versions]\n{role} = \"1.0.0\"\n"),
        )
        .unwrap();
        for (flag, variable) in controls {
            let call = offline(role, flag, variable);
            let hint = format!("`winter install {role} 1.0.0` without --offline or WINTER_OFFLINE");
            refused(call, 127, &["winter: cannot run", "is not cached", &hint]);
        }
        let executable = cache(
            &workspace.fixture.path().join("cache"),
            role,
            StandIn::Copy(&input.process_fixture),
        );
        let release = executable.parent().unwrap().parent().unwrap();
        fs::write(release.join("component.toml"), "role = ").unwrap();
        let call = offline(role, true, true);
        refused(call, 126, &["winter: cannot run", "component.toml"]);
    }
    assert!(!workspace.synchronized() && !workspace.decoy_ran());
}

#[test]
fn an_entry_the_check_refuses_launches_and_requests_nothing() {
    let input = inputs();
    for refusal in Refusal::ALL {
        let workspace = Workspace::new(StandIn::Script(""));
        select(&workspace.root.join(".winterrc"), "hub");
        let tree = workspace.fixture.path();
        let (home, aside) = (tree.join("cache"), tree.join("tmp/aside"));
        refusal.plant(&home, &aside, "hub", &input.process_fixture);
        let source = FixtureReleaseSource::new().unwrap();
        let mut call = online_invocation(&workspace.fixture, &input.cli, &source, &[]);
        call.args = vec!["hub".into()];

        refused(
            call,
            126,
            &["winter: cannot run hub 1.0.0", refusal.cause()],
        );

        assert!(source.requests().is_empty(), "{refusal:?}");
        assert!(!workspace.synchronized() && !workspace.decoy_ran());
    }
}

#[test]
fn an_invalid_offline_setting_dispatches_nothing() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    select(&workspace.root.join(".winterrc"), "hub");
    cache(
        &workspace.fixture.path().join("cache"),
        "hub",
        StandIn::Copy(&input.process_fixture),
    );
    for value in ["yes", "2", "true"] {
        let mut call = workspace.call(&input, &["hub"]);
        call.env.insert("WINTER_OFFLINE".into(), value.into());
        let result = observe(call);
        assert_eq!(result.termination, Termination::Code(2), "{value}");
        assert!(result.stdout.is_empty(), "{value}");
        assert_eq!(
            result.stderr, b"winter: invalid WINTER_OFFLINE; use 0 or 1\n",
            "{value}"
        );
    }
    // The flag wins over the setting, and an accepted value dispatches.
    for (flag, value) in [(true, "yes"), (false, "0"), (false, "")] {
        let args: Vec<&str> = flag
            .then_some("--offline")
            .into_iter()
            .chain(["hub"])
            .collect();
        let mut call = workspace.call(&input, &args);
        call.env.insert("WINTER_OFFLINE".into(), value.into());
        recorded(&observe(call));
    }
    assert!(!workspace.synchronized() && !workspace.decoy_ran());
}

#[test]
fn rejected_command_lines_dispatch_nothing() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Link(&input.process_fixture));
    let cache_home = workspace.fixture.path().join("cache");
    fs::write(
        workspace.root.join(".winterrc"),
        "[versions]\nhub = \"1.0.0\"\nworkspace = \"1.0.0\"\n",
    )
    .unwrap();
    for role in ["workspace", "hub"] {
        cache(&cache_home, role, StandIn::Copy(&input.process_fixture));
    }
    for args in [
        &["unknown"][..],
        &["unknown", "ws"],
        &["--winter", ".", "ws"],
        &["--winter=", "ws"],
        &["--winter=."],
        &["--winter=.", "-v"],
        &["--winter=.", "hub"],
        &["--winter=.", "workspace", "ws"],
        &["--opt", "hub"],
        &["--opt", "init"],
    ] {
        refused(workspace.call(&input, args), 2, &["--help"]);
    }
    assert!(!workspace.synchronized() && !workspace.decoy_ran());

    // Disabled legacy commands stay refused, whatever is cached.
    fs::write(workspace.root.join(".winter/config.toml"), "").unwrap();
    for args in [&["ws"][..], &["service", "hub"], &["--opt", "v", "env"]] {
        refused(
            workspace.call(&input, args),
            2,
            &[LEGACY_FAILURE, "enable-legacy-winter"],
        );
    }
    assert!(!workspace.synchronized() && !workspace.decoy_ran());
}

/// Runs `args` without and with root verbosity: stdout is the stand-in's alone, and stderr
/// gains one launcher line naming `executable`. `stdout` gives the stand-in's output for the
/// root flag, if any.
fn assert_one_line(
    call: impl Fn(&[&str]) -> Invocation,
    args: &[&str],
    executable: &Path,
    stdout: impl Fn(Option<&str>) -> String,
) {
    for flag in [None, Some("-v"), Some("--verbose")] {
        let mut spelled: Vec<&str> = flag.into_iter().collect();
        spelled.extend(args);
        let result = observe(call(&spelled));
        let text = error_text(&result);
        assert_eq!(result.termination, Termination::Code(0), "{text}");
        assert_eq!(result.stdout, stdout(flag).as_bytes(), "{spelled:?}");
        if flag.is_none() {
            assert!(text.is_empty(), "{text}");
            continue;
        }
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.starts_with("winter: executing ") && text.ends_with('\n'));
        assert!(text.contains(executable.to_str().unwrap()), "{text}");
    }
}

#[test]
fn root_verbosity_stays_on_stderr() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Script("printf '{\"args\":\"%s\"}' \"$*\""));
    select(&workspace.root.join(".winterrc"), "hub");
    let component = cache(
        &workspace.fixture.path().join("cache"),
        "hub",
        StandIn::Script("printf '{\"args\":\"%s\"}' \"$*\""),
    );
    let call = |args: &[&str]| workspace.call(&input, args);
    let output = |args: &str| format!("{{\"args\":\"{args}\"}}");

    // The root flag is the launcher's alone; after the group it is the component's.
    assert_one_line(call, &["hub", "x"], &component, |_| output("x"));
    let after = observe(call(&["hub", "-v"]));
    assert_eq!(after.stdout, output("-v").as_bytes());
    assert!(after.stderr.is_empty());

    // Warm the environment so that only the launcher writes stderr.
    assert_eq!(observe(call(&["ws"])).termination, Termination::Code(0));
    let entrypoint = workspace.cli.join(".venv/bin/winter");
    // Legacy argv keeps the root flag for Python.
    assert_one_line(call, &["ws"], &entrypoint, |flag| match flag {
        Some(flag) => output(&format!("{flag} ws")),
        None => output("ws"),
    });

    // A line that cannot be written stops the dispatch.
    for args in [["-v", "hub"], ["-v", "ws"]] {
        let mut unwritable = call(&args);
        unwritable.reject_reply_writes = Some(ReplyStream::Stderr);
        let result = observe(unwritable);
        assert_eq!(result.termination, Termination::Code(1), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?} launched something");
    }
}

#[test]
fn a_signalled_synchronizer_ends_the_launcher_by_that_signal() {
    let input = inputs();
    // The launcher ignores SIGPIPE and its synchronizer does not, so ending by it needs the
    // default disposition back.
    for (name, signal) in [("TERM", libc::SIGTERM), ("PIPE", libc::SIGPIPE)] {
        let workspace = Workspace::new(StandIn::Script("echo python-ran"));
        // The environment it leaves would run, so only the launcher's stop keeps Python out.
        write_stub_uv(
            &workspace.fixture.path().join("bin"),
            StandIn::Script("echo python-ran"),
            UvEnd::Signal(name),
        )
        .unwrap();

        let result = observe(workspace.call(&input, &["ws"]));
        let text = error_text(&result);
        assert_eq!(result.termination, Termination::Signal(signal), "{text}");
        assert!(workspace.synchronized());
        assert!(workspace.cli.join(".venv/bin/winter").exists(), "{text}");
        assert!(result.stdout.is_empty());
        assert!(text.starts_with(LEGACY_FAILURE), "{text}");

        // A diagnostic that cannot be written is an ordinary stream failure.
        let mut unwritable = workspace.call(&input, &["ws"]);
        unwritable.reject_reply_writes = Some(ReplyStream::Stderr);
        let result = observe(unwritable);
        assert_eq!(result.termination, Termination::Code(1));
        assert!(result.stdout.is_empty());
    }
}

/// Runs the launcher from a shell that applies `redirections` to it.
fn redirected(mut call: Invocation, redirections: &str) -> Observation {
    let mut args = vec![
        "-c".into(),
        format!("exec \"$@\" {redirections}").into(),
        "redirected".into(),
        call.executable.into_os_string(),
    ];
    args.append(&mut call.args);
    call.executable = "/bin/sh".into();
    call.args = args;
    observe(call)
}

#[test]
fn closed_standard_streams_reach_the_program_closed() {
    let input = inputs();
    // The component is the process fixture, which notes its streams before its runtime reopens
    // them. Python's stand-in is `/bin/sh` itself, given the probe with `-c`: a shell reading a
    // script file may reopen a closed stream.
    let workspace = Workspace::new(StandIn::Link(Path::new("/bin/sh")));
    select(&workspace.root.join(".winterrc"), "hub");
    cache(
        &workspace.fixture.path().join("cache"),
        "hub",
        StandIn::Copy(&input.process_fixture),
    );
    let states = workspace.fixture.path().join("tmp/states");
    let component = || {
        let mut call = workspace.call(&input, &["hub"]);
        call.env
            .insert(Control::STREAMS.into(), states.clone().into());
        call
    };
    // A legacy launch from an option prefix forwards the vector as it is.
    let python = || {
        let mut args: Vec<OsString> = ["-c", DESCRIPTORS, "probe"].map(OsString::from).into();
        args.push(states.clone().into());
        args.push("ws".into());
        workspace.call(&input, &args)
    };
    let launches: [&dyn Fn() -> Invocation; 2] = [&component, &python];
    for launch in launches {
        for (redirections, closed) in [
            ("", &[][..]),
            ("<&-", &[0][..]),
            (">&-", &[1]),
            ("2>&-", &[2]),
            ("<&- >&- 2>&-", &[0, 1, 2]),
        ] {
            let call = launch();
            let route = call.args[0].clone();
            let result = redirected(call, redirections);
            let case = format!("{route:?} {redirections}: {}", error_text(&result));
            assert_eq!(result.termination, Termination::Code(0), "{case}");
            let expected: String = [0, 1, 2, 7]
                .map(|n| {
                    let open = n != 7 && !closed.contains(&n);
                    format!(" {n}={}", if open { "open" } else { "closed" })
                })
                .concat();
            assert_eq!(fs::read_to_string(&states).unwrap(), expected, "{case}");
            fs::remove_file(&states).unwrap();
        }
    }
}

#[test]
fn a_write_to_a_closed_stream_fails() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Script(""));
    let code = |args: &[&str], redirections| {
        redirected(workspace.call(&input, args), redirections).termination
    };
    assert_eq!(code(&["--help"], ">&-"), Termination::Code(1));
    assert_eq!(code(&["--help"], "2>&-"), Termination::Code(0));
    assert_eq!(code(&["--bogus"], "2>&-"), Termination::Code(1));
    // The verbose line cannot be written, so nothing is launched.
    assert_eq!(code(&["-v", "ws"], "2>&-"), Termination::Code(1));
}

#[test]
fn a_timed_out_launch_leaves_no_member_of_its_group() {
    let input = inputs();
    let workspace = Workspace::new(StandIn::Script("exit 0"));
    let held = workspace.fixture.path().join("tmp/held-pids");
    // A synchronizer with a child of its own: neither is the harness's direct child.
    write_script(
        &workspace.fixture.path().join("bin/uv"),
        &format!(
            "/bin/sleep 30 &\necho $$ $! > '{}'\necho uv-ready >&2\nwait",
            held.display()
        ),
    )
    .unwrap();
    let mut call = workspace.call(&input, &["ws"]);
    call.timeout = Duration::from_secs(5);

    let mut running = start(call).unwrap();
    // Ready first, so that the deadline cannot fall before the processes exist.
    running
        .wait_for(ReplyStream::Stderr, b"uv-ready\n")
        .unwrap();
    let failure = running.finish().unwrap_err();

    assert!(
        matches!(failure.kind, FailureKind::Timeout),
        "{:?}",
        failure.kind
    );
    assert!(failure.cleanup_error.is_none());
    let group = libc::pid_t::try_from(failure.spawned_pid.unwrap()).unwrap();
    let pids: Vec<libc::pid_t> = fs::read_to_string(&held)
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    let live = live_processes(Instant::now() + Duration::from_secs(2)).unwrap();
    assert!(
        !live
            .iter()
            .any(|&(pid, of)| of == group || pids.contains(&pid)),
        "{pids:?} or group {group} still runs"
    );
}
