//! Each mode of the `winter-process-fixture` stand-ins, run directly.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use winter_test_harness::{
    Control, Invocation, Observation, Record, ReplyStream, RuntimeFixture, Termination, invoke,
    start, write_linked_uv,
};

use super::{Inputs, inputs, isolated};

/// A stand-in linked into the fixture's `bin` under `name`.
fn stand_in(fixture: &RuntimeFixture, input: &Inputs, name: &str) -> Invocation {
    let program = fixture.path().join("bin").join(name);
    if !program.exists() {
        symlink(&input.process_fixture, &program).unwrap();
    }
    fixture.invocation(program)
}

fn set(call: &mut Invocation, name: &str, value: impl Into<std::ffi::OsString>) {
    call.env.insert(name.into(), value.into());
}

fn quiet(observed: &Observation, code: i32) {
    let text = String::from_utf8_lossy(&observed.stderr);
    assert_eq!(observed.termination, Termination::Code(code), "{text}");
    assert!(observed.survivors.is_empty());
}

#[test]
fn the_program_stand_in_passes_streams_exits_and_reports_to_a_file() {
    let input = inputs();
    let fixture = isolated();
    let report = fixture.path().join("tmp/report");
    let venv = fixture.path().join("tmp/venv");
    fs::create_dir(&venv).unwrap();
    fs::write(venv.join(Control::SOURCE_MARKER), "/a/source").unwrap();
    let mut call = stand_in(&fixture, &input, "winter");
    call.stdin = b"in\0\xff".to_vec();
    set(&mut call, Control::REPORT, &report);
    set(&mut call, Control::ECHO, "1");
    set(&mut call, Control::STDERR, "diagnostic");
    set(&mut call, Control::EXIT, "37");
    set(&mut call, "VIRTUAL_ENV", &venv);

    let observed = invoke(call).unwrap();

    quiet(&observed, 37);
    assert_eq!(observed.stdout, b"in\0\xff");
    assert_eq!(observed.stderr, b"diagnostic");
    let record = Record::decode(&fs::read(&report).unwrap()).unwrap();
    assert_eq!(record.pid, observed.spawned_pid);
    assert_eq!(record.source, Some(PathBuf::from("/a/source")));
}

#[test]
fn the_program_stand_in_reports_inherited_descriptors() {
    let input = inputs();
    let fixture = isolated();
    let program = fixture.path().join("bin/winter");
    symlink(&input.process_fixture, &program).unwrap();
    let file = fixture.path().join("tmp/inherited");
    fs::write(&file, "").unwrap();
    // A shell opens the descriptor and hands it on, so this process never holds it.
    let mut call = fixture.invocation("/bin/sh");
    call.args = ["-c", "exec \"$1\" 7<\"$2\"", "open"]
        .into_iter()
        .map(Into::into)
        .collect();
    call.args.extend([program.into(), file.clone().into()]);

    let record = Record::decode(&invoke(call).unwrap().stdout).unwrap();

    assert!(record.holds(&file).unwrap());
    assert!(record.descriptors.iter().any(|open| open.number == 7));
    fs::write(fixture.path().join("tmp/other"), "").unwrap();
    assert!(!record.holds(&fixture.path().join("tmp/other")).unwrap());
}

#[test]
fn the_program_stand_in_holds_until_released() {
    let input = inputs();
    let fixture = isolated();
    let gate = fixture.path().join("tmp/release");
    let mut call = stand_in(&fixture, &input, "winter");
    set(&mut call, Control::HOLD, &gate);
    let mut running = start(call).unwrap();
    running
        .wait_for(ReplyStream::Stderr, Control::HELD)
        .unwrap();
    assert_eq!(running.members().unwrap(), [running.pid()]);

    fs::write(&gate, "").unwrap();

    let observed = running.finish().unwrap();
    quiet(&observed, 0);
    assert!(Record::decode(&observed.stdout).is_some());
}

/// A `uv` stand-in synchronizing a source tree's `tools` into `tmp/venv`.
struct Sync {
    fixture: RuntimeFixture,
    project: PathBuf,
    venv: PathBuf,
}

impl Sync {
    fn new(input: &Inputs) -> Self {
        let fixture = isolated();
        write_linked_uv(&fixture.path().join("bin"), &input.process_fixture).unwrap();
        let project = fixture.path().join("tmp/project");
        let venv = fixture.path().join("tmp/venv");
        fs::create_dir(&project).unwrap();
        Self {
            fixture,
            project,
            venv,
        }
    }

    fn call(&self) -> Invocation {
        let mut call = self.fixture.invocation(self.fixture.path().join("bin/uv"));
        call.args = vec![
            "sync".into(),
            "--project".into(),
            self.project.clone().into(),
        ];
        set(&mut call, "UV_PROJECT_ENVIRONMENT", &self.venv);
        call
    }

    fn entrypoint(&self) -> PathBuf {
        self.venv.join("bin/winter")
    }

    fn mode(&self) -> u32 {
        fs::metadata(self.entrypoint())
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }
}

#[test]
fn the_uv_stand_in_installs_what_it_is_asked_to() {
    let input = inputs();
    let sync = Sync::new(&input);
    let runs = sync.fixture.path().join("tmp/runs");
    let report = sync.fixture.path().join("tmp/uv-report");
    let mut call = sync.call();
    set(&mut call, Control::RUNS, &runs);
    set(&mut call, Control::UV_REPORT, &report);

    let observed = invoke(call).unwrap();

    quiet(&observed, 0);
    assert!(observed.stdout.is_empty() && observed.stderr.is_empty());
    assert_eq!(
        fs::read_to_string(&runs).unwrap(),
        format!("{}\n", sync.project.display())
    );
    let record = Record::decode(&fs::read(&report).unwrap()).unwrap();
    assert_eq!(record.pid, observed.spawned_pid);
    assert!(sync.project.join("uv.lock").is_file());
    assert!(sync.fixture.path().join("cache/uv/fixture-entry").is_file());
    assert_eq!(
        fs::read(sync.venv.join(Control::SOURCE_MARKER)).unwrap(),
        sync.project.as_os_str().as_encoded_bytes()
    );
    // The installed entrypoint is itself a recording stand-in that names its source.
    let mut python = sync.fixture.invocation(sync.entrypoint());
    set(&mut python, "VIRTUAL_ENV", &sync.venv);
    let record = Record::decode(&invoke(python).unwrap().stdout).unwrap();
    assert_eq!(record.source, Some(sync.project.clone()));

    for (install, mode) in [("unexecutable", 0o644), ("invalid", 0o755)] {
        let mut call = sync.call();
        set(&mut call, Control::UV_INSTALL, install);
        quiet(&invoke(call).unwrap(), 0);
        assert_eq!(sync.mode(), mode, "{install}");
    }
    let mut call = sync.call();
    set(&mut call, Control::UV_INSTALL, "none");
    quiet(&invoke(call).unwrap(), 0);
    assert!(!sync.entrypoint().exists());

    let mut call = sync.call();
    set(&mut call, Control::UV_EXIT, "3");
    set(&mut call, Control::UV_BLOCK_STAMP, "1");
    quiet(&invoke(call).unwrap(), 3);
    assert!(sync.venv.join(".winter-sync-stamp").is_dir());
    assert!(sync.entrypoint().exists());
}

#[test]
fn the_uv_stand_in_holds_alone_and_can_ignore_signals() {
    let input = inputs();
    for ignore in [false, true] {
        let sync = Sync::new(&input);
        let gate = sync.fixture.path().join("tmp/gate");
        let mut call = sync.call();
        set(&mut call, Control::UV_GATE, &gate);
        if ignore {
            set(&mut call, Control::UV_IGNORE_SIGNALS, "1");
        }
        let mut running = start(call).unwrap();
        running
            .wait_for(ReplyStream::Stderr, Control::UV_HELD)
            .unwrap();
        // It installed before holding, and has no descendant.
        assert!(sync.entrypoint().exists());
        assert_eq!(running.members().unwrap(), [running.pid()]);
        running
            .signal(winter_test_harness::TestSignal::Terminate)
            .unwrap();
        if ignore {
            assert_eq!(running.members().unwrap(), [running.pid()]);
            fs::write(&gate, "").unwrap();
        }
        let observed = running.finish().unwrap();
        let expected = if ignore {
            Termination::Code(0)
        } else {
            Termination::Signal(libc::SIGTERM)
        };
        assert_eq!(observed.termination, expected);
        assert!(observed.survivors.is_empty());
    }
}

#[test]
fn the_handoff_stand_in_prefixes_help_and_hides_the_variable_from_its_child() {
    let input = inputs();
    let fixture = isolated();
    let run = |invoked_as: Option<&str>, args: &[&str]| {
        let mut call = stand_in(&fixture, &input, "winter-hub");
        call.args = args.iter().map(Into::into).collect();
        set(&mut call, Control::HANDOFF, "1");
        if let Some(value) = invoked_as {
            set(&mut call, "WINTER_INVOKED_AS", value);
        }
        invoke(call).unwrap()
    };
    for (invoked_as, prefix) in [
        (Some("winter hub"), "winter hub"),
        (Some(""), "winter-hub"),
        (None, "winter-hub"),
    ] {
        for (args, line) in [
            (&[][..], "Usage: {} <command>"),
            (&["--help"], "Usage: {} <command>"),
            (&["help", "nested"], "Usage: {} nested <command>"),
            (&["nested", "--help"], "Usage: {} nested <command>"),
            (&["examples"], "  {} nested run"),
        ] {
            let observed = run(invoked_as, args);
            quiet(&observed, 0);
            let text = String::from_utf8(observed.stdout).unwrap();
            let line = line.replace("{}", prefix);
            assert!(text.lines().any(|found| found == line), "{args:?}: {text}");
        }
        let observed = run(invoked_as, &["bogus"]);
        quiet(&observed, 2);
        let text = String::from_utf8(observed.stderr).unwrap();
        assert!(observed.stdout.is_empty());
        assert!(
            text.contains(&format!("Usage: {prefix} <command>")),
            "{text}"
        );
        let observed = run(invoked_as, &["--version"]);
        quiet(&observed, 0);
        assert_eq!(observed.stdout, b"winter-hub 0.0.0-fixture\n");
        let observed = run(invoked_as, &["spawn"]);
        quiet(&observed, 0);
        let child = Record::decode(&observed.stdout).unwrap();
        assert_ne!(child.pid, observed.spawned_pid);
        assert_eq!(child.variable("WINTER_INVOKED_AS"), None);
        assert!(child.variable("HOME").is_some());
    }
}
