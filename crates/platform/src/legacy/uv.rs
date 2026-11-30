//! The uv synchronizer adapter: finds `uv` on the inherited `PATH`, runs it without a shell and
//! owns the child until it is reaped.
//!
//! While uv runs, SIGINT, SIGTERM, SIGHUP and SIGQUIT are caught and forwarded to it, except
//! where the launcher inherited the signal as ignored. A handler, unlike an ignored or blocked
//! signal, is reset by `execve`, so uv starts with the dispositions the launcher inherited.
//! The exception is an ignored SIGCHLD, which is made default for the run: ignoring it
//! discards the exit status of the launcher's child and of uv's own. The adapter owns uv
//! itself, not uv's descendants.

use std::ffi::{OsString, c_int};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::{LegacyError, SyncRun, Synchronizer};
use crate::exec_image::ExecImage;

const PROGRAM: &str = "uv";
/// How long uv may take to exit after a forwarded signal before it is killed.
const GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const FORWARDED: [c_int; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];

/// The first signal caught during the current run, or zero.
static FIRST: AtomicI32 = AtomicI32::new(0);
/// A bit per caught signal that has not been forwarded yet.
static PENDING: AtomicU32 = AtomicU32::new(0);
/// Signal dispositions belong to the whole process, so one run at a time changes them.
static OWNER: Mutex<()> = Mutex::new(());

/// Runs `uv` as found on the inherited `PATH`.
#[derive(Debug)]
pub(super) struct UvSynchronizer {
    grace: Duration,
}

impl Default for UvSynchronizer {
    fn default() -> Self {
        Self { grace: GRACE }
    }
}

impl Synchronizer for UvSynchronizer {
    /// Only absolute `PATH` entries count: an empty or relative one would resolve against a
    /// different directory than the one uv runs in.
    fn locate(&mut self, inherited: &[(OsString, OsString)]) -> Result<PathBuf, LegacyError> {
        inherited
            .iter()
            .find(|(key, _)| key == "PATH")
            .into_iter()
            .flat_map(|(_, path)| std::env::split_paths(path))
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join(PROGRAM))
            .find(|candidate| {
                fs::metadata(candidate)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
            .ok_or_else(|| LegacyError::Setup {
                path: PROGRAM.into(),
                source: io::Error::new(io::ErrorKind::NotFound, "not found on PATH"),
            })
    }

    fn sync(&mut self, run: SyncRun<'_>) -> Result<(), LegacyError> {
        let executable = run.executable.to_path_buf();
        let setup = |source| LegacyError::Setup {
            path: executable.clone(),
            source,
        };
        let signals = Signals::catch().map_err(setup)?;
        let outcome = spawn(run).and_then(|mut child| supervise(&mut child, self.grace));
        // A launcher told to terminate must not treat the synchronization as complete, even
        // when uv exited successfully.
        let status = match signals.restore() {
            Some(signal) => ExitStatus::from_raw(signal),
            None => outcome.map_err(setup)?,
        };
        if status.success() {
            return Ok(());
        }
        Err(LegacyError::Sync { executable, status })
    }
}

/// Starts uv with both output streams on the caller's descriptor.
fn spawn(run: SyncRun<'_>) -> io::Result<Child> {
    let args = vec![
        OsString::from("sync"),
        OsString::from("--project"),
        run.selected_cli.into(),
    ];
    let image = ExecImage::new(run.executable.to_path_buf(), args, run.env)?;
    let mut command = Command::new(run.executable);
    command
        .current_dir(run.cwd)
        .stdout(Stdio::from(run.output.try_clone_to_owned()?))
        .stderr(Stdio::from(run.output.try_clone_to_owned()?));
    // `Command` would exec through the C library's `PATH`-searching call, which may hand an
    // unrecognized file to a shell. The closure runs after the streams and directory are set.
    // SAFETY: the closure only calls `execve` and reads `errno`, both async-signal-safe.
    unsafe { command.pre_exec(move || Err(image.exec())) };
    command.spawn()
}

/// Waits for `child`, forwarding caught signals. It is reaped before this returns.
fn supervise(child: &mut Child, grace: Duration) -> io::Result<ExitStatus> {
    let waited = wait(child, grace);
    if waited.is_err() {
        // The wait failure is the one to report.
        let _ = child.kill();
        let _ = child.wait();
    }
    waited
}

fn wait(child: &mut Child, grace: Duration) -> io::Result<ExitStatus> {
    let pid = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
    let mut deadline = None;
    loop {
        // Checked first: an unreaped child keeps its process id, so signalling it is safe.
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let pending = PENDING.swap(0, Ordering::SeqCst);
        for signal in FORWARDED {
            if pending & (1 << signal) != 0 {
                // SAFETY: kill takes no pointers.
                unsafe { libc::kill(pid, signal) };
                deadline.get_or_insert_with(|| Instant::now() + grace);
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            child.kill()?;
            return child.wait();
        }
        thread::sleep(POLL);
    }
}

extern "C" fn record(signal: c_int) {
    // Only lock-free atomics: anything else is unsafe in a signal handler.
    let _ = FIRST.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
    PENDING.fetch_or(1 << signal, Ordering::SeqCst);
}

fn sigaction(
    signal: c_int,
    new: Option<&libc::sigaction>,
    old: Option<&mut libc::sigaction>,
) -> io::Result<()> {
    let new = new.map_or(ptr::null(), ptr::from_ref);
    let old = old.map_or(ptr::null_mut(), ptr::from_mut);
    // SAFETY: each pointer is null or refers to a live value for the duration of the call.
    if unsafe { libc::sigaction(signal, new, old) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn empty_action() -> libc::sigaction {
    // SAFETY: all-zero bytes are a valid `sigaction`: the default action and no flags.
    unsafe { std::mem::zeroed() }
}

/// The dispositions changed for one run: the caught termination signals and an ignored
/// SIGCHLD. Dropping it restores them.
struct Signals {
    previous: Vec<(c_int, libc::sigaction)>,
    _owner: MutexGuard<'static, ()>,
}

impl Signals {
    fn catch() -> io::Result<Self> {
        let mut signals = Self {
            previous: Vec::with_capacity(FORWARDED.len() + 1),
            _owner: OWNER.lock().unwrap_or_else(PoisonError::into_inner),
        };
        FIRST.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
        let mut action = empty_action();
        action.sa_sigaction = record as extern "C" fn(c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: initializes the mask of a live value.
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        for signal in FORWARDED {
            let mut previous = empty_action();
            sigaction(signal, None, Some(&mut previous))?;
            // An ignored signal, as under `nohup`, stays ignored and does not cancel.
            if previous.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            sigaction(signal, Some(&action), None)?;
            signals.previous.push((signal, previous));
        }
        let mut previous = empty_action();
        sigaction(libc::SIGCHLD, None, Some(&mut previous))?;
        if previous.sa_sigaction == libc::SIG_IGN {
            sigaction(libc::SIGCHLD, Some(&empty_action()), None)?;
            signals.previous.push((libc::SIGCHLD, previous));
        }
        Ok(signals)
    }

    /// Restores the dispositions, then reports the first signal caught. Reading afterwards
    /// leaves no moment in which a signal is caught and not seen.
    fn restore(mut self) -> Option<c_int> {
        self.reset();
        Some(FIRST.load(Ordering::SeqCst)).filter(|&signal| signal != 0)
    }

    fn reset(&mut self) {
        for (signal, previous) in self.previous.drain(..) {
            // Restoring a disposition just read cannot fail.
            let _ = sigaction(signal, Some(&previous), None);
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        self.reset();
    }
}

/// Shell scripts that stand in for uv.
#[cfg(test)]
pub(super) mod stub {
    use std::fs::Permissions;
    use std::path::Path;

    use super::*;

    /// Writes an executable `uv` into `directory` that runs `body`. The caller holds the test
    /// gate for spawning, so no other test's child can hold the script open for writing.
    pub(crate) fn write(directory: &Path, body: &str) -> PathBuf {
        fs::create_dir_all(directory).unwrap();
        let path = directory.join(PROGRAM);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{File, Permissions};
    use std::os::fd::AsFd;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    use tempfile::TempDir;

    use super::super::venv::{Destination, Shared};
    use super::*;

    struct Scratch {
        _temp: TempDir,
        root: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            Self { _temp: temp, root }
        }

        fn env(&self) -> Vec<(OsString, OsString)> {
            vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("OUT".into(), self.root.clone().into()),
            ]
        }

        /// Runs the stub `body` with its output going to a file, which is returned.
        fn sync(
            &self,
            adapter: &mut UvSynchronizer,
            body: &str,
        ) -> (Result<(), LegacyError>, Vec<u8>) {
            let executable = stub::write(&self.root.join("bin"), body);
            let log = self.root.join("log");
            let output = File::create(&log).unwrap();
            let result = adapter.sync(SyncRun {
                executable: &executable,
                selected_cli: Path::new("/selected"),
                cwd: &self.root,
                env: self.env(),
                output: output.as_fd(),
            });
            (result, fs::read(log).unwrap())
        }
    }

    #[track_caller]
    fn status_of(result: Result<(), LegacyError>) -> ExitStatus {
        match result {
            Err(LegacyError::Sync { executable, status }) => {
                assert!(executable.ends_with("bin/uv"), "{executable:?}");
                status
            }
            other => panic!("expected Sync, got {other:?}"),
        }
    }

    #[test]
    fn the_child_sees_the_exact_native_argv_directory_and_environment() {
        let _gate = super::super::test_gate::spawning();
        let scratch = Scratch::new();
        let executable = stub::write(
            &scratch.root.join("bin"),
            r#"printf '%s\0' "$0" "$@" > "$OUT/argv"
pwd -P > "$OUT/cwd"
env > "$OUT/env""#,
        );
        let selected = PathBuf::from(OsString::from_vec(b"/selected \xff/cli".to_vec()));
        let cwd = scratch.root.join("target cli");
        fs::create_dir(&cwd).unwrap();
        let mut env = scratch.env();
        env.push(("UV_PROJECT_ENVIRONMENT".into(), "/abs/venv".into()));
        env.push(("UV_CACHE_DIR".into(), "relative cache".into()));
        let output = File::create(scratch.root.join("log")).unwrap();
        UvSynchronizer::default()
            .sync(SyncRun {
                executable: &executable,
                selected_cli: &selected,
                cwd: &cwd,
                env,
                output: output.as_fd(),
            })
            .unwrap();

        let mut argv = Vec::new();
        for arg in [
            executable.as_os_str().as_bytes(),
            b"sync",
            b"--project",
            selected.as_os_str().as_bytes(),
        ] {
            argv.extend_from_slice(arg);
            argv.push(0);
        }
        assert_eq!(fs::read(scratch.root.join("argv")).unwrap(), argv);
        let seen = fs::read(scratch.root.join("cwd")).unwrap();
        assert_eq!(seen.trim_ascii_end(), cwd.as_os_str().as_bytes());
        let seen = String::from_utf8(fs::read(scratch.root.join("env")).unwrap()).unwrap();
        for line in [
            "UV_PROJECT_ENVIRONMENT=/abs/venv",
            "UV_CACHE_DIR=relative cache",
        ] {
            assert!(seen.lines().any(|seen| seen == line), "{line}: {seen}");
        }
        // Only the passed environment: the test runner's own never reaches the child.
        assert!(
            !seen.lines().any(|line| line.starts_with("CARGO")),
            "{seen}"
        );
    }

    #[test]
    fn both_output_streams_land_in_the_passed_descriptor() {
        let _gate = super::super::test_gate::spawning();
        let (result, log) = Scratch::new().sync(
            &mut UvSynchronizer::default(),
            "echo to-stdout\necho to-stderr >&2",
        );
        result.unwrap();
        assert_eq!(log, b"to-stdout\nto-stderr\n");
    }

    #[test]
    fn a_failed_child_comes_back_with_its_exact_status() {
        let _gate = super::super::test_gate::spawning();
        let mut adapter = UvSynchronizer::default();
        let status = status_of(Scratch::new().sync(&mut adapter, "exit 3").0);
        assert_eq!(status.code(), Some(3));
        let status = status_of(Scratch::new().sync(&mut adapter, "kill -TERM $$").0);
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn a_file_the_kernel_cannot_run_is_never_handed_to_a_shell() {
        let _gate = super::super::test_gate::spawning();
        let scratch = Scratch::new();
        let executable = scratch.root.join("uv");
        let marker = scratch.root.join("ran");
        fs::write(&executable, format!(": > '{}'\n", marker.display())).unwrap();
        fs::set_permissions(&executable, Permissions::from_mode(0o755)).unwrap();
        let output = File::create(scratch.root.join("log")).unwrap();
        let result = UvSynchronizer::default().sync(SyncRun {
            executable: &executable,
            selected_cli: Path::new("/selected"),
            cwd: &scratch.root,
            env: scratch.env(),
            output: output.as_fd(),
        });
        match result {
            Err(LegacyError::Setup { path, .. }) => assert_eq!(path, executable),
            other => panic!("expected Setup, got {other:?}"),
        }
        assert!(!marker.exists());
    }

    #[test]
    fn lookup_takes_the_first_executable_file_in_an_absolute_entry() {
        let _gate = super::super::test_gate::spawning();
        let scratch = Scratch::new();
        let plain = scratch.root.join("plain");
        fs::create_dir(&plain).unwrap();
        fs::write(plain.join(PROGRAM), "").unwrap();
        let directory = scratch.root.join("directory");
        fs::create_dir_all(directory.join(PROGRAM)).unwrap();
        let found = stub::write(&scratch.root.join("found"), "");
        let later = stub::write(&scratch.root.join("later"), "");
        // Relative to the test's working directory, an existing executable.
        let up = "../".repeat(std::env::current_dir().unwrap().components().count());
        let relative = format!("{up}{}", later.parent().unwrap().display());
        assert!(Path::new(&relative).join(PROGRAM).is_file());

        let path = |entries: &[&Path]| {
            let joined = std::env::join_paths(entries).unwrap();
            vec![(OsString::from("PATH"), joined)]
        };
        let mut adapter = UvSynchronizer::default();
        let entries = path(&[
            Path::new(""),
            Path::new(&relative),
            &plain,
            &directory,
            found.parent().unwrap(),
            later.parent().unwrap(),
        ]);
        assert_eq!(adapter.locate(&entries).unwrap(), found);
        for unfound in [
            vec![],
            path(&[Path::new(""), Path::new(&relative), &plain, &directory]),
        ] {
            match adapter.locate(&unfound) {
                Err(LegacyError::Setup { path, source }) => {
                    assert_eq!(path, Path::new(PROGRAM));
                    assert_eq!(source.kind(), io::ErrorKind::NotFound);
                }
                other => panic!("expected Setup, got {other:?}"),
            }
        }
    }

    // Signal dispositions belong to the process, so each signalling case runs in a child.
    const CHILD_CASE: &str = "WINTER_TEST_SYNC_SIGNAL_CASE";
    const CHILD_PASSED: i32 = 42;

    fn disposition(signal: c_int) -> libc::sighandler_t {
        let mut current = empty_action();
        sigaction(signal, None, Some(&mut current)).unwrap();
        current.sa_sigaction
    }

    /// The process id the stub recorded no longer names a process, not even a zombie.
    fn assert_reaped(scratch: &Scratch) {
        let pid = fs::read_to_string(scratch.root.join("pid")).unwrap();
        let pid: libc::pid_t = pid.trim().parse().unwrap();
        // SAFETY: signal zero only checks that the process exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    fn signalled(scratch: &Scratch, adapter: &mut UvSynchronizer, body: &str) -> ExitStatus {
        let body = format!("echo $$ > \"$OUT/pid\"\n{body}");
        status_of(scratch.sync(adapter, &body).0)
    }

    fn forwarded_case() {
        let scratch = Scratch::new();
        // The lease descriptor stays private to the launcher while uv runs.
        let destination = Destination::resolve(&scratch.root, &[]).unwrap();
        let Shared::Stale(lease) = destination.open().unwrap().shared().unwrap() else {
            panic!("expected a stale venv");
        };
        let (exclusive, _) = lease.release().unwrap().exclusive().unwrap();
        let lease = exclusive.raw_fd();
        for (signal, name) in [
            (libc::SIGHUP, "HUP"),
            (libc::SIGINT, "INT"),
            (libc::SIGQUIT, "QUIT"),
            (libc::SIGTERM, "TERM"),
        ] {
            // A test run in the background may have inherited some of these as ignored.
            // SAFETY: setting the default disposition installs no handler.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
            let body = format!(
                r#"[ -e /dev/fd/{lease} ] && : > "$OUT/inherited"
trap ': > "$OUT/forwarded-{name}"; exit 7' {name}
kill -{name} $PPID
i=0
while [ $i -lt 200 ]; do sleep 0.05; i=$((i + 1)); done"#
            );
            let status = signalled(&scratch, &mut UvSynchronizer::default(), &body);
            assert_eq!(status.signal(), Some(signal), "{name}");
            assert!(scratch.root.join(format!("forwarded-{name}")).exists());
            assert_reaped(&scratch);
            assert_eq!(disposition(signal), libc::SIG_DFL, "{name}");
        }
        assert!(!scratch.root.join("inherited").exists());
        drop(exclusive);
    }

    fn stubborn_case() {
        let scratch = Scratch::new();
        let mut adapter = UvSynchronizer {
            grace: Duration::from_millis(200),
        };
        let started = Instant::now();
        let body = "trap '' TERM\nkill -TERM $PPID\nexec sleep 20";
        let status = signalled(&scratch, &mut adapter, body);
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        assert!(started.elapsed() < Duration::from_secs(15));
        assert_reaped(&scratch);
    }

    fn successful_exit_case() {
        let scratch = Scratch::new();
        let body = r#"trap 'exit 0' TERM
kill -TERM $PPID
i=0
while [ $i -lt 200 ]; do sleep 0.05; i=$((i + 1)); done"#;
        let status = signalled(&scratch, &mut UvSynchronizer::default(), body);
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        assert_reaped(&scratch);
    }

    fn ignored_case() {
        // SAFETY: setting a disposition to ignore installs no handler.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
        let scratch = Scratch::new();
        let body = "kill -HUP $$\nkill -HUP $PPID\nsleep 0.1\necho survived";
        let (result, log) = scratch.sync(&mut UvSynchronizer::default(), body);
        result.unwrap();
        assert_eq!(log, b"survived\n");
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
    }

    /// With SIGCHLD ignored, the run still learns its child's status, the child starts with
    /// the default disposition and the ignore is restored afterwards.
    fn ignored_child_signal_case() {
        // SAFETY: setting a disposition to ignore installs no handler.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
        let scratch = Scratch::new();
        let executable = stub::write(&scratch.root.join("bin"), "exec \"$SELF\" $PROBE");
        let output = File::create(scratch.root.join("log")).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let mut env = scratch.env();
        env.push(("SELF".into(), std::env::current_exe().unwrap().into()));
        let probe = format!("--exact {module}::signal_child --test-threads=1");
        env.push(("PROBE".into(), probe.into()));
        env.push((CHILD_CASE.into(), "child-signal-probe".into()));
        let result = UvSynchronizer::default().sync(SyncRun {
            executable: &executable,
            selected_cli: Path::new("/selected"),
            cwd: &scratch.root,
            env,
            output: output.as_fd(),
        });
        assert_eq!(status_of(result).code(), Some(CHILD_PASSED));
        assert_eq!(disposition(libc::SIGCHLD), libc::SIG_IGN);
    }

    /// Runs only as the child of the tests below, which own the signals it raises.
    #[test]
    fn signal_child() {
        let Ok(case) = std::env::var(CHILD_CASE) else {
            return;
        };
        match case.as_str() {
            "forwarded" => forwarded_case(),
            "stubborn" => stubborn_case(),
            "successful-exit" => successful_exit_case(),
            "ignored" => ignored_case(),
            "ignored-child-signal" => ignored_child_signal_case(),
            "child-signal-probe" => assert_eq!(disposition(libc::SIGCHLD), libc::SIG_DFL),
            other => panic!("unknown case {other}"),
        }
        std::process::exit(CHILD_PASSED);
    }

    fn run_in_child(case: &str) {
        let _gate = super::super::test_gate::spawning();
        let scratch = Scratch::new();
        let log = scratch.root.join("child-log");
        let output = File::create(&log).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &format!("{module}::signal_child"), "--nocapture"])
            .arg("--test-threads=1")
            .env_clear()
            .env(CHILD_CASE, case)
            .stdin(Stdio::null())
            .stdout(output.try_clone().unwrap())
            .stderr(output);
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("the {case} child did not exit");
            }
            thread::sleep(POLL);
        };
        let log = fs::read_to_string(log).unwrap();
        assert_eq!(status.code(), Some(CHILD_PASSED), "{case}: {log}");
    }

    #[test]
    fn a_received_signal_is_forwarded_and_the_child_reaped() {
        run_in_child("forwarded");
    }

    #[test]
    fn a_child_that_ignores_a_forwarded_signal_is_killed_and_reaped() {
        run_in_child("stubborn");
    }

    #[test]
    fn a_received_signal_fails_a_synchronization_that_exited_successfully() {
        run_in_child("successful-exit");
    }

    #[test]
    fn an_ignored_child_signal_does_not_hide_the_childs_status() {
        run_in_child("ignored-child-signal");
    }

    #[test]
    fn an_inherited_ignored_signal_does_not_cancel() {
        run_in_child("ignored");
    }
}
