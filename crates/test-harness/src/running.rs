//! The invocation lifecycle: starting a program as the leader of its own process group,
//! watching and signalling it while it runs, and leaving no member of that group behind.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use crate::{
    Completion, FailureKind, Invocation, InvocationFailure, Observation, ReplyStream, TestSignal,
    tempdir, termination,
};

pub(crate) const OUTPUT_LIMIT: usize = 1024 * 1024;
const POLL: Duration = Duration::from_millis(10);
const REAP_LIMIT: Duration = Duration::from_secs(2);

/// Every process that has not exited, as `(pid, process group)`. Gives up at `deadline`.
pub fn live_processes(deadline: Instant) -> io::Result<Vec<(libc::pid_t, libc::pid_t)>> {
    // `ps` works on both supported hosts. The inspector and its output are bounded too.
    let mut file = tempfile::tempfile()?;
    let mut ps = Command::new("/bin/ps")
        .args(["-axo", "pid=,pgid=,stat="])
        .stdin(Stdio::null())
        .stdout(Stdio::from(file.try_clone()?))
        .stderr(Stdio::null())
        .spawn()?;
    let status = loop {
        match ps.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
            result => {
                let _ = ps.kill();
                thread::spawn(move || {
                    let _ = ps.wait();
                });
                return Err(match result {
                    Err(error) => error,
                    _ => io::Error::new(io::ErrorKind::TimedOut, "process inspection timed out"),
                });
            }
        }
    };
    if !status.success() {
        return Err(io::Error::other("process inspection failed"));
    }
    file.rewind()?;
    parse_processes(file)
}

/// Reads `ps`'s `pid pgid stat` lines, keeping the processes that have not exited.
fn parse_processes(listing: impl Read) -> io::Result<Vec<(libc::pid_t, libc::pid_t)>> {
    let limit = OUTPUT_LIMIT as u64;
    let mut reader = BufReader::new(listing.take(limit + 1));
    let mut processes = Vec::new();
    let mut consumed = 0;
    loop {
        let mut line = String::new();
        let size = reader.read_line(&mut line)?;
        if size == 0 {
            return Ok(processes);
        }
        consumed += size as u64;
        if consumed > limit {
            return Err(io::Error::other("process inspection output limit exceeded"));
        }
        let mut fields = line.split_whitespace();
        let mut field = || {
            fields
                .next()
                .ok_or_else(|| io::Error::other("incomplete process listing"))
        };
        let pid: i64 = field()?.parse().map_err(io::Error::other)?;
        let group: i64 = field()?.parse().map_err(io::Error::other)?;
        let state = field()?;
        // A process being torn down has no group left, which `ps` can print as a number no
        // process id reaches.
        if !state.starts_with('Z')
            && !state.starts_with('X')
            && let (Ok(pid), Ok(group)) = (pid.try_into(), group.try_into())
        {
            processes.push((pid, group));
        }
    }
}

/// A child that leads its own process group, and so owns whatever stays in it.
///
/// The leader is not reaped until the group holds no live member: its process id is what keeps
/// the group id from being reused while the group is inspected and signalled.
struct Group {
    child: Child,
    reaped: bool,
}

impl Group {
    fn id(&self) -> io::Result<libc::pid_t> {
        match libc::pid_t::try_from(self.child.id()) {
            // Zero and negative values would name other processes to `kill`.
            Ok(pid) if pid > 1 => Ok(pid),
            _ => Err(io::Error::other("invalid child PID")),
        }
    }

    /// Whether the leader has exited, observed without reaping it.
    fn exited(&self) -> io::Result<bool> {
        let id = self.child.id() as libc::id_t;
        // SAFETY: all-zero bytes are a valid `siginfo_t`, which `waitid` writes within.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: the pointer refers to a live value for the duration of the call.
        if unsafe { libc::waitid(libc::P_PID, id, &mut info, flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `waitid` leaves the process id zero when no child changed state.
        Ok(unsafe { info.si_pid() } != 0)
    }

    /// The live members of the group.
    fn members(&self, deadline: Instant) -> io::Result<Vec<u32>> {
        let group = self.id()?;
        Ok(live_processes(deadline)?
            .into_iter()
            .filter(|&(_, found)| found == group)
            .filter_map(|(pid, _)| u32::try_from(pid).ok())
            .collect())
    }

    fn kill(&self) -> io::Result<()> {
        let group = self.id()?;
        // SAFETY: kill takes no pointers. The unreaped leader reserves the group id, and the
        // leader was spawned into a group of its own, never this process's.
        if unsafe { libc::kill(-group, libc::SIGKILL) } != 0 {
            let error = io::Error::last_os_error();
            // macOS reports EPERM for a group whose only members have exited; the caller
            // still requires the group to be empty.
            if !matches!(error.raw_os_error(), Some(libc::ESRCH | libc::EPERM)) {
                return Err(error);
            }
        }
        Ok(())
    }

    /// Kills the group, waits until no member is alive and reaps the leader. `None` when
    /// that was already done. Other members are not this process's children to reap.
    fn stop(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.reaped {
            return Ok(None);
        }
        let deadline = Instant::now() + REAP_LIMIT;
        let emptied = (|| {
            self.kill()?;
            while !self.members(deadline)?.is_empty() {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "process group did not stop",
                    ));
                }
                thread::sleep(POLL);
            }
            Ok(())
        })();
        // The leader is reaped even when the group could not be shown to be empty.
        if emptied.is_err() {
            let _ = self.child.kill();
        }
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                emptied?;
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                emptied?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "child did not reap",
                ));
            }
            thread::sleep(POLL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn capture(path: &std::path::Path) -> io::Result<(Vec<u8>, bool)> {
    let mut file = File::open(path)?;
    let overflow = file.metadata()?.len() > OUTPUT_LIMIT as u64;
    let mut bytes = Vec::new();
    (&mut file)
        .take(OUTPUT_LIMIT as u64)
        .read_to_end(&mut bytes)?;
    Ok((bytes, overflow))
}

fn output_file(path: &std::path::Path, reject: bool) -> io::Result<File> {
    File::create(path)?;
    OpenOptions::new().read(reject).write(!reject).open(path)
}

/// A started program that has not been finished. Dropping it, as on unwind, kills its
/// process group and reaps it.
///
/// The invocation's timeout runs from the start and bounds every wait. A failed wait or
/// signal stops the group, and the handle can then do nothing further.
pub struct Running {
    group: Group,
    executable: PathBuf,
    pid: u32,
    deadline: Instant,
    stdout: PathBuf,
    stderr: PathBuf,
    stderr_gate: Option<(File, usize)>,
    stderr_reader: Option<(Arc<AtomicBool>, thread::JoinHandle<io::Result<()>>)>,
    // Holds the captured streams.
    _dir: tempfile::TempDir,
}

fn unstarted(kind: FailureKind, executable: PathBuf) -> InvocationFailure {
    InvocationFailure {
        kind,
        executable,
        spawned_pid: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        termination: None,
        cleanup_error: None,
    }
}

/// Starts an absolute executable with a cleared and explicitly supplied environment, as the
/// leader of a new process group. The invocation's [`Completion`] is [`invoke`]'s alone.
pub fn start(invocation: Invocation) -> Result<Running, InvocationFailure> {
    start_inner(invocation, false)
}

/// Starts with stderr blocked by a full pipe. The caller must establish that the child has
/// reached the intended write by an independent observation before releasing the gate.
pub fn start_stderr_gated(invocation: Invocation) -> Result<Running, InvocationFailure> {
    start_inner(invocation, true)
}

fn start_inner(invocation: Invocation, gated: bool) -> Result<Running, InvocationFailure> {
    let executable = invocation.executable.clone();
    let invalid = || unstarted(FailureKind::InvalidInvocation, executable.clone());
    if !invocation.executable.is_absolute()
        || !invocation.cwd.is_absolute()
        || invocation.timeout.is_zero()
        || (gated && invocation.reject_reply_writes == Some(ReplyStream::Stderr))
    {
        return Err(invalid());
    }
    let spawn = |error| unstarted(FailureKind::Spawn(error), executable.clone());
    let setup = || -> io::Result<_> {
        let dir = tempdir()?;
        let input_path = dir.path().join("stdin");
        let stdout_path = dir.path().join("stdout");
        let stderr_path = dir.path().join("stderr");
        File::create(&input_path)?.write_all(&invocation.stdin)?;
        let input = File::open(input_path)?;
        let output = output_file(
            &stdout_path,
            invocation.reject_reply_writes == Some(ReplyStream::Stdout),
        )?;
        let error = output_file(
            &stderr_path,
            invocation.reject_reply_writes == Some(ReplyStream::Stderr),
        )?;
        Ok((dir, stdout_path, stderr_path, input, output, error))
    };
    let (dir, stdout, stderr, input, output, error) = setup().map_err(spawn)?;
    let (error, stderr_gate) = if gated {
        let (reader, writer, filled) = full_pipe(dir.path()).map_err(spawn)?;
        (writer, Some((reader, filled)))
    } else {
        (error, None)
    };
    let Some(deadline) = Instant::now().checked_add(invocation.timeout) else {
        return Err(invalid());
    };
    let mut command = Command::new(&invocation.executable);
    command
        .args(&invocation.args)
        .current_dir(&invocation.cwd)
        .env_clear()
        .envs(&invocation.env)
        .stdin(Stdio::from(input))
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(error))
        .process_group(0);
    // An executable just written by this process can be briefly busy while a concurrent
    // fork still holds its write descriptor (ETXTBSY); that clears within milliseconds.
    let mut child = command.spawn();
    for _ in 0..50 {
        if !matches!(&child, Err(e) if e.raw_os_error() == Some(libc::ETXTBSY)) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
        child = command.spawn();
    }
    let child = child.map_err(spawn)?;
    Ok(Running {
        pid: child.id(),
        group: Group {
            child,
            reaped: false,
        },
        executable,
        deadline,
        stdout,
        stderr,
        stderr_gate,
        stderr_reader: None,
        _dir: dir,
    })
}

impl Running {
    /// Opens a pre-filled stderr gate and starts capturing the child's stderr.
    pub fn release_stderr(&mut self) -> Result<(), InvocationFailure> {
        let Some((mut reader, filled)) = self.stderr_gate.take() else {
            return Err(self.fail(FailureKind::InvalidInvocation));
        };
        let result = (|| {
            let mut remaining = filled;
            let mut buffer = [0; 4096];
            while remaining > 0 {
                let size = remaining.min(buffer.len());
                reader.read_exact(&mut buffer[..size])?;
                remaining -= size;
            }
            let mut output = OpenOptions::new().append(true).open(&self.stderr)?;
            let fd = reader.as_raw_fd();
            // SAFETY: fcntl operates on the valid reader descriptor.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            self.stderr_reader = Some((
                stop,
                thread::spawn(move || {
                    let mut drained_after_stop = 0;
                    let mut retained = 0;
                    loop {
                        match reader.read(&mut buffer) {
                            Ok(0) => return Ok(()),
                            Ok(n) => {
                                // Keep one extra byte so `poll` can report the output limit,
                                // even if the caller leaves the handle idle.
                                let keep = n.min((OUTPUT_LIMIT + 1usize).saturating_sub(retained));
                                output.write_all(&buffer[..keep])?;
                                retained += keep;
                                if stopping.load(Ordering::Acquire) {
                                    drained_after_stop += n;
                                    if drained_after_stop > OUTPUT_LIMIT {
                                        return Ok(());
                                    }
                                }
                            }
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                if stopping.load(Ordering::Acquire) {
                                    return Ok(());
                                }
                                thread::sleep(POLL);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }),
            ));
            Ok(())
        })();
        result.map_err(|error| self.fail(FailureKind::Cleanup(error)))
    }
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether the program itself has exited, without reaping it.
    pub fn has_exited(&self) -> io::Result<bool> {
        if self.group.reaped {
            return Ok(true);
        }
        self.group.exited()
    }

    /// The live processes in the program's group, itself included while it runs.
    pub fn members(&self) -> io::Result<Vec<u32>> {
        if self.group.reaped {
            return Err(io::Error::other("the program was already stopped"));
        }
        self.group.members(self.deadline)
    }

    /// Waits until `marker` appears on the captured `stream`.
    pub fn wait_for(
        &mut self,
        stream: ReplyStream,
        marker: &[u8],
    ) -> Result<(), InvocationFailure> {
        self.wait_for_inner(stream, marker, || {})
    }

    fn wait_for_inner(
        &mut self,
        stream: ReplyStream,
        marker: &[u8],
        mut descendant_wait: impl FnMut(),
    ) -> Result<(), InvocationFailure> {
        if self.group.reaped || marker.is_empty() || marker.len() > OUTPUT_LIMIT {
            return Err(self.fail(FailureKind::InvalidInvocation));
        }
        loop {
            // Observed before reading, so an exit seen here follows everything it wrote.
            let exited = self.group.exited();
            // A descendant may still hold the pipe and write after the leader exits.
            // Keep the reader running until EOF, bounded by the invocation deadline.
            let draining = self
                .stderr_reader
                .as_ref()
                .is_some_and(|(_, reader)| !reader.is_finished());
            if matches!(exited, Ok(true))
                && !draining
                && self.stderr_reader.is_some()
                && let Err(error) = self.close_stderr()
            {
                return Err(self.fail(FailureKind::Cleanup(error)));
            }
            let (stdout, stderr) = self.poll()?;
            let captured = match stream {
                ReplyStream::Stdout => stdout,
                ReplyStream::Stderr => stderr,
            };
            if captured
                .windows(marker.len())
                .any(|window| window == marker)
            {
                return Ok(());
            }
            match exited {
                Ok(false) => self.pause()?,
                Ok(true) if draining && stream == ReplyStream::Stderr => {
                    descendant_wait();
                    self.pause()?
                }
                Ok(true) => return Err(self.fail(FailureKind::ExitBeforeReadiness)),
                Err(error) => return Err(self.fail(FailureKind::Cleanup(error))),
            }
        }
    }

    /// Signals the program itself, never its group.
    pub fn signal(&mut self, signal: TestSignal) -> Result<(), InvocationFailure> {
        if self.group.reaped {
            return Err(self.fail(FailureKind::InvalidInvocation));
        }
        let number = match signal {
            TestSignal::Interrupt => libc::SIGINT,
            TestSignal::Terminate => libc::SIGTERM,
            TestSignal::Kill => libc::SIGKILL,
        };
        let sent = self.group.id().and_then(|pid| {
            // SAFETY: kill takes no pointers, and the positive PID is the unreaped child's.
            if unsafe { libc::kill(pid, number) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
        sent.map_err(|error| self.fail(FailureKind::Cleanup(error)))
    }

    /// Waits for the program to exit, records which members of its group outlived it, then
    /// kills them.
    pub fn finish(mut self) -> Result<Observation, InvocationFailure> {
        if self.group.reaped {
            return Err(self.fail(FailureKind::InvalidInvocation));
        }
        loop {
            self.poll()?;
            match self.group.exited() {
                Ok(true) => break,
                Ok(false) => self.pause()?,
                Err(error) => return Err(self.fail(FailureKind::Cleanup(error))),
            }
        }
        // Inspected before the group is killed, so that a survivor is not hidden.
        let survivors = match self.group.members(Instant::now() + REAP_LIMIT) {
            Ok(members) => members,
            Err(error) => return Err(self.fail(FailureKind::Cleanup(error))),
        };
        let status = match self.group.stop() {
            Ok(status) => status,
            Err(error) => return Err(self.fail(FailureKind::Cleanup(error))),
        };
        if let Err(error) = self.close_stderr() {
            return Err(self.fail(FailureKind::Cleanup(error)));
        }
        let Some(termination) = status.and_then(termination) else {
            let error = io::Error::other("unknown child termination");
            return Err(self.fail(FailureKind::Cleanup(error)));
        };
        // Captured once more after the exit, including fast writers.
        let (stdout, stderr) = match self.poll() {
            Ok(captured) => captured,
            Err(mut failure) => {
                failure.termination = Some(termination);
                return Err(failure);
            }
        };
        Ok(Observation {
            spawned_pid: self.pid,
            stdout,
            stderr,
            termination,
            survivors,
        })
    }

    /// Both captured streams, failing when either cannot be read or is over the limit.
    fn poll(&mut self) -> Result<(Vec<u8>, Vec<u8>), InvocationFailure> {
        match (capture(&self.stdout), capture(&self.stderr)) {
            (Ok((stdout, false)), Ok((stderr, false))) => Ok((stdout, stderr)),
            (Ok(_), Ok(_)) => Err(self.fail(FailureKind::OutputLimit)),
            (Err(error), _) | (_, Err(error)) => Err(self.fail(FailureKind::Cleanup(error))),
        }
    }

    fn pause(&mut self) -> Result<(), InvocationFailure> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(self.fail(FailureKind::Timeout));
        }
        thread::sleep(POLL.min(left));
        Ok(())
    }

    /// Stops the group and reports `kind` with everything retained.
    fn fail(&mut self, kind: FailureKind) -> InvocationFailure {
        let mut failure = unstarted(kind, self.executable.clone());
        failure.spawned_pid = Some(self.pid);
        match self.group.stop() {
            Ok(status) => failure.termination = status.and_then(termination),
            Err(error) => failure.cleanup_error = Some(error),
        }
        if let Err(error) = self.close_stderr() {
            failure.cleanup_error = Some(error);
        }
        failure.stdout = capture(&self.stdout).map(|c| c.0).unwrap_or_default();
        failure.stderr = capture(&self.stderr).map(|c| c.0).unwrap_or_default();
        failure
    }

    fn close_stderr(&mut self) -> io::Result<()> {
        self.stderr_gate.take();
        if let Some((stop, reader)) = self.stderr_reader.take() {
            stop.store(true, Ordering::Release);
            reader
                .join()
                .map_err(|_| io::Error::other("stderr reader panicked"))??;
        }
        Ok(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.group.stop();
        let _ = self.close_stderr();
    }
}

fn full_pipe(dir: &std::path::Path) -> io::Result<(File, File, usize)> {
    full_pipe_inner(dir, |_| {})
}

fn full_pipe_inner(
    dir: &std::path::Path,
    // Called directly after each descriptor is created, before any close-on-exec fixup.
    mut opened: impl FnMut(&File),
) -> io::Result<(File, File, usize)> {
    // macOS lacks pipe2(O_CLOEXEC). Opening both ends of a private FIFO with
    // O_CLOEXEC avoids the pipe/fcntl race with unrelated concurrent execs.
    let path = dir.join("stderr-gate");
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: name is a valid NUL-terminated path.
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let reader = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)?;
    opened(&reader);
    let mut writer = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)?;
    opened(&writer);
    std::fs::remove_file(path)?;
    let read_fd = reader.as_raw_fd();
    // SAFETY: the reader descriptor is open.
    let read_flags = unsafe { libc::fcntl(read_fd, libc::F_GETFL) };
    if read_flags < 0
        || unsafe { libc::fcntl(read_fd, libc::F_SETFL, read_flags & !libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let fd = writer.as_raw_fd();
    // SAFETY: fcntl operates on the valid write descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) } & !libc::O_NONBLOCK;
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut filled = 0;
    for size in [4096, 1] {
        loop {
            match writer.write(&[0; 4096][..size]) {
                Ok(n) => filled += n,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
    }
    // SAFETY: restore blocking writes before handing the descriptor to the child.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((reader, writer, filled))
}

/// Runs an invocation to completion: [`start`], any [`Completion`] signal, then
/// [`Running::finish`].
pub fn invoke(invocation: Invocation) -> Result<Observation, InvocationFailure> {
    let completion = invocation.completion.clone();
    if let Completion::SignalAfterStdout { marker, .. } = &completion
        && (marker.is_empty()
            || marker.len() > OUTPUT_LIMIT
            || invocation.reject_reply_writes == Some(ReplyStream::Stdout))
    {
        return Err(unstarted(
            FailureKind::InvalidInvocation,
            invocation.executable,
        ));
    }
    let mut running = start(invocation)?;
    if let Completion::SignalAfterStdout { marker, signal } = completion {
        running.wait_for(ReplyStream::Stdout, &marker)?;
        running.signal(signal)?;
    }
    running.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeFixture, Termination};
    use std::fs;

    /// A shell that starts a `sleep`, reports its PID on both streams and then runs `tail`.
    fn parent(tail: &str) -> (RuntimeFixture, Invocation) {
        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation("/bin/sh");
        let script = format!(
            "/bin/sleep 30 </dev/null >/dev/null 2>&1 & echo $! > grandchild; \
             echo out-ready; echo err-ready >&2; {tail}"
        );
        call.args = vec!["-c".into(), script.into()];
        (fixture, call)
    }

    fn grandchild(fixture: &RuntimeFixture) -> libc::pid_t {
        fs::read_to_string(fixture.path().join("cwd/grandchild"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// Neither `group` nor `pid` has a live process.
    fn assert_gone(group: u32, pid: libc::pid_t) {
        let live = live_processes(Instant::now() + REAP_LIMIT).unwrap();
        let group = libc::pid_t::try_from(group).unwrap();
        assert!(
            !live.iter().any(|&(found, of)| found == pid || of == group),
            "{pid} or group {group} still runs"
        );
    }

    #[test]
    fn a_listing_keeps_the_live_processes_that_have_a_group() {
        let listing = "    1     1 Ss\n   20    10 R+\n   21    10 Z\n   22    10 X\n   \
                       23 4294967295 R\n   24    10 S<l\n";
        assert_eq!(
            parse_processes(listing.as_bytes()).unwrap(),
            [(1, 1), (20, 10), (24, 10)]
        );
    }

    #[test]
    fn a_malformed_or_oversized_listing_is_refused() {
        for listing in ["1 1\n", "1\n", "\n", "one 1 S\n", "1 -- S\n"] {
            assert!(parse_processes(listing.as_bytes()).is_err(), "{listing:?}");
        }
        let oversized = "1 1 S\n".repeat(OUTPUT_LIMIT / 6 + 1);
        assert!(parse_processes(oversized.as_bytes()).is_err());
    }

    #[test]
    fn a_timeout_kills_the_whole_group() {
        let (fixture, mut call) = parent("wait");
        call.timeout = Duration::from_secs(5);
        let mut running = start(call).unwrap();
        // Ready first, so that the deadline cannot fall before the grandchild exists.
        running.wait_for(ReplyStream::Stdout, b"out-ready").unwrap();
        let failure = running.finish().unwrap_err();
        assert!(matches!(failure.kind, FailureKind::Timeout));
        assert!(failure.cleanup_error.is_none());
        assert_gone(failure.spawned_pid.unwrap(), grandchild(&fixture));
    }

    #[test]
    fn a_panic_kills_the_whole_group() {
        let (fixture, call) = parent("wait");
        let mut group = 0;
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut running = start(call).unwrap();
            group = running.pid();
            running.wait_for(ReplyStream::Stdout, b"out-ready").unwrap();
            assert!(running.members().unwrap().len() >= 2);
            panic!("exercise cleanup");
        }));
        assert!(unwound.is_err());
        assert_gone(group, grandchild(&fixture));
    }

    #[test]
    fn a_survivor_is_recorded_before_it_is_killed() {
        let (fixture, call) = parent("exit 0");
        let observed = invoke(call).unwrap();
        let pid = grandchild(&fixture);
        assert_eq!(observed.termination, Termination::Code(0));
        assert_eq!(observed.survivors, [u32::try_from(pid).unwrap()]);
        assert_gone(observed.spawned_pid, pid);

        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation("/bin/sh");
        call.args = vec!["-c".into(), "/bin/sleep 0".into()];
        assert!(invoke(call).unwrap().survivors.is_empty());
    }

    #[test]
    fn markers_are_awaited_on_either_stream() {
        for (stream, marker) in [
            (ReplyStream::Stdout, &b"out-ready"[..]),
            (ReplyStream::Stderr, b"err-ready"),
        ] {
            let (fixture, call) = parent("wait");
            let mut running = start(call).unwrap();
            running.wait_for(stream, marker).unwrap();
            running.signal(TestSignal::Terminate).unwrap();
            let observed = running.finish().unwrap();
            assert_eq!(observed.termination, Termination::Signal(libc::SIGTERM));
            // Only the program is signalled, so its child outlived it.
            let pid = grandchild(&fixture);
            assert_eq!(observed.survivors, [u32::try_from(pid).unwrap()]);
            assert_gone(observed.spawned_pid, pid);
        }
    }

    #[test]
    fn an_exit_before_the_marker_is_reported_and_ends_the_handle() {
        for stream in [ReplyStream::Stdout, ReplyStream::Stderr] {
            let (fixture, call) = parent("exit 7");
            let mut running = start(call).unwrap();
            let failure = running.wait_for(stream, b"never").unwrap_err();
            assert!(matches!(failure.kind, FailureKind::ExitBeforeReadiness));
            assert_eq!(failure.termination, Some(Termination::Code(7)));
            assert_eq!(failure.stdout, b"out-ready\n");
            assert_eq!(failure.stderr, b"err-ready\n");
            assert_gone(failure.spawned_pid.unwrap(), grandchild(&fixture));
            assert!(running.members().is_err());
            assert!(matches!(
                running.finish().unwrap_err().kind,
                FailureKind::InvalidInvocation
            ));
        }
    }

    #[test]
    fn a_marker_wait_is_bounded_in_time_and_output() {
        for (script, timeout, limit) in [
            ("exec /bin/sleep 30", Duration::from_millis(200), false),
            (
                "/usr/bin/head -c 1100000 /dev/zero >&2; exec /bin/sleep 30",
                Duration::from_secs(10),
                true,
            ),
        ] {
            let fixture = RuntimeFixture::new().unwrap();
            let mut call = fixture.invocation("/bin/sh");
            call.args = vec!["-c".into(), script.into()];
            call.timeout = timeout;
            let mut running = start(call).unwrap();
            let failure = running.wait_for(ReplyStream::Stdout, b"never").unwrap_err();
            match failure.kind {
                FailureKind::OutputLimit if limit => {
                    assert_eq!(failure.stderr.len(), OUTPUT_LIMIT);
                }
                FailureKind::Timeout if !limit => {}
                kind => panic!("{script}: {kind:?}"),
            }
        }
    }

    #[test]
    fn stderr_gate_releases_the_blocked_writer() {
        const CHILD: &str = "WINTER_STDERR_GATE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let fd = libc::STDERR_FILENO;
            // SAFETY: stderr is the open gate descriptor supplied to this child.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
                0
            );
            assert_eq!(
                io::stderr().write(b"diagnostic").unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            // This marker is emitted only after the attempted write returned EAGAIN.
            println!("gate-write-would-block");
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
            io::stderr().write_all(b"diagnostic").unwrap();
            println!("gate-write-passed");
            return;
        }
        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation(std::env::current_exe().unwrap());
        call.args = vec![
            "--exact".into(),
            "running::tests::stderr_gate_releases_the_blocked_writer".into(),
            "--nocapture".into(),
        ];
        call.env.insert(CHILD.into(), "1".into());
        let mut running = start_stderr_gated(call).unwrap();
        running
            .wait_for(ReplyStream::Stdout, b"gate-write-would-block")
            .unwrap();
        assert!(!running.has_exited().unwrap());
        running.release_stderr().unwrap();
        let observed = running.finish().unwrap();
        assert_eq!(observed.stderr, b"diagnostic");
        assert!(
            observed
                .stdout
                .windows(b"gate-write-passed".len())
                .any(|w| w == b"gate-write-passed")
        );
        assert_eq!(observed.termination, Termination::Code(0));
    }

    #[test]
    fn stderr_gate_pipe_is_full_and_close_on_exec() {
        const CHILD: &str = "WINTER_CLOEXEC_PROBE";
        if let Ok(value) = std::env::var(CHILD) {
            let parts: Vec<u64> = value.split(':').map(|s| s.parse().unwrap()).collect();
            // SAFETY: an all-zero stat is valid storage for fstat to fill.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: stat is writable, even if the descriptor is closed.
            let result = unsafe { libc::fstat(parts[0] as libc::c_int, &mut stat) };
            assert!(
                result != 0 || stat.st_dev as u64 != parts[1] || stat.st_ino as u64 != parts[2],
                "gate descriptor survived exec"
            );
            return;
        }
        let dir = tempdir().unwrap();
        let mut probes = 0;
        let (reader, mut writer, filled) = full_pipe_inner(dir.path(), |file| {
            // Probe immediately after creation, before any subsequent descriptor operations.
            // SAFETY: an all-zero stat is valid storage for fstat to fill.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: the descriptor is open and stat points to writable storage.
            assert_eq!(unsafe { libc::fstat(file.as_raw_fd(), &mut stat) }, 0);
            let fixture = RuntimeFixture::new().unwrap();
            let mut call = fixture.invocation(std::env::current_exe().unwrap());
            call.args = vec![
                "--exact".into(),
                "running::tests::stderr_gate_pipe_is_full_and_close_on_exec".into(),
                "--nocapture".into(),
            ];
            call.env.insert(
                CHILD.into(),
                format!(
                    "{}:{}:{}",
                    file.as_raw_fd(),
                    stat.st_dev as u64,
                    stat.st_ino as u64
                )
                .into(),
            );
            let observed = invoke(call).unwrap();
            assert_eq!(observed.termination, Termination::Code(0), "{observed:?}");
            probes += 1;
        })
        .unwrap();
        assert_eq!(probes, 2);
        assert!(filled > 0);
        for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
            // SAFETY: both descriptors remain open throughout this check.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert_ne!(flags, -1);
            assert_ne!(flags & libc::FD_CLOEXEC, 0);
        }
        let fd = writer.as_raw_fd();
        // SAFETY: the writer is open and these operations only change its status flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_ne!(flags, -1);
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        assert_eq!(
            writer.write(&[1]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn stderr_gate_wait_drains_a_descendant_after_leader_exit() {
        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation("/bin/sh");
        call.args = vec![
            "-c".into(),
            "(i=0; while [ ! -f proceed ] && [ \"$i\" -lt 1000 ]; do i=$((i+1)); /bin/sleep 0.01; done; [ -f proceed ] && printf descendant >&2) & exit 0"
                .into(),
        ];
        let mut running = start_stderr_gated(call).unwrap();
        running.release_stderr().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !running.has_exited().unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(POLL);
        }
        assert!(capture(&running.stderr).unwrap().0.is_empty());
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let (result_sender, result_receiver) = std::sync::mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let mut notified = false;
            let result = running
                .wait_for_inner(ReplyStream::Stderr, b"descendant", || {
                    if !notified {
                        let _ = sender.send(());
                        notified = true;
                    }
                })
                .and_then(|()| running.finish());
            let _ = result_sender.send(result);
        });
        let waiting = receiver.recv_timeout(Duration::from_secs(5));
        // Release even on failure, so a stuck worker has a chance to clean up.
        fs::write(fixture.path().join("cwd/proceed"), "").unwrap();
        let result = result_receiver.recv_timeout(Duration::from_secs(5));
        if result.is_ok() {
            worker.join().unwrap();
        }
        waiting.expect("wait_for did not wait for the descendant");
        let result = result.expect("descendant wait did not finish");
        assert_eq!(result.unwrap().stderr, b"descendant");
    }

    #[test]
    fn stderr_gate_descendant_wait_times_out_and_cleans_up() {
        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation("/bin/sh");
        call.args = vec![
            "-c".into(),
            "(i=0; while [ ! -f proceed ] && [ \"$i\" -lt 1000 ]; do i=$((i+1)); /bin/sleep 0.01; done; [ -f proceed ] && printf descendant >&2) & echo $! > grandchild; exit 0".into(),
        ];
        call.timeout = Duration::from_secs(2);
        let mut running = start_stderr_gated(call).unwrap();
        running.release_stderr().unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !running.has_exited().unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(POLL);
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let mut waited = false;
            let result =
                running.wait_for_inner(ReplyStream::Stderr, b"descendant", || waited = true);
            let _ = sender.send((waited, result));
        });
        let result = receiver.recv_timeout(Duration::from_secs(5));
        if result.is_err() {
            // Give a deadline-ignoring waiter an opportunity to exit and clean up.
            fs::write(fixture.path().join("cwd/proceed"), "").unwrap();
        } else {
            worker.join().unwrap();
        }
        let (waited, result) = result.expect("descendant timeout did not finish");
        let failure = result.unwrap_err();
        assert!(waited);
        assert!(matches!(failure.kind, FailureKind::Timeout));
        assert!(failure.cleanup_error.is_none());
        assert_gone(failure.spawned_pid.unwrap(), grandchild(&fixture));
    }

    #[test]
    fn stderr_gate_stdout_readiness_preserves_descendant_stderr() {
        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation("/bin/sh");
        call.args = vec![
            "-c".into(),
            "(i=0; while [ ! -f proceed ] && [ \"$i\" -lt 1000 ]; do i=$((i+1)); /bin/sleep 0.01; done; [ -f proceed ] && printf descendant >&2) & echo leader-ready; exit 0".into(),
        ];
        let mut running = start_stderr_gated(call).unwrap();
        running.release_stderr().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !running.has_exited().unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(POLL);
        }
        running
            .wait_for(ReplyStream::Stdout, b"leader-ready")
            .unwrap();
        fs::write(fixture.path().join("cwd/proceed"), "").unwrap();
        running
            .wait_for(ReplyStream::Stderr, b"descendant")
            .unwrap();
        assert_eq!(running.finish().unwrap().stderr, b"descendant");
    }

    #[test]
    fn stderr_gate_stdout_readiness_preserves_unopened_gate() {
        let fixture = RuntimeFixture::new().unwrap();
        let mut call = fixture.invocation("/bin/sh");
        call.args = vec![
            "-c".into(),
            "(i=0; while [ ! -f proceed ] && [ \"$i\" -lt 1000 ]; do i=$((i+1)); /bin/sleep 0.01; done; [ -f proceed ] && printf descendant >&2) & echo leader-ready; exit 0".into(),
        ];
        let mut running = start_stderr_gated(call).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !running.has_exited().unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(POLL);
        }
        running
            .wait_for(ReplyStream::Stdout, b"leader-ready")
            .unwrap();
        running.release_stderr().unwrap();
        fs::write(fixture.path().join("cwd/proceed"), "").unwrap();
        running
            .wait_for(ReplyStream::Stderr, b"descendant")
            .unwrap();
        assert_eq!(running.finish().unwrap().stderr, b"descendant");
    }

    #[test]
    fn stderr_gate_failure_cleans_up_the_group() {
        let (fixture, mut call) = parent("printf diagnostic >&2; wait");
        // The parent's stderr readiness write itself blocks at the gate.
        call.timeout = Duration::from_millis(500);
        let mut running = start_stderr_gated(call).unwrap();
        running.wait_for(ReplyStream::Stdout, b"out-ready").unwrap();
        let failure = running.wait_for(ReplyStream::Stdout, b"never").unwrap_err();
        assert!(matches!(failure.kind, FailureKind::Timeout));
        assert!(failure.cleanup_error.is_none());
        assert_gone(failure.spawned_pid.unwrap(), grandchild(&fixture));
    }

    #[test]
    fn stderr_gate_captures_a_fast_exit_and_bounds_output() {
        for (script, overflow) in [
            ("printf diagnostic >&2", false),
            ("/usr/bin/head -c 1100000 /dev/zero >&2", true),
        ] {
            let fixture = RuntimeFixture::new().unwrap();
            let mut call = fixture.invocation("/bin/sh");
            call.args = vec!["-c".into(), script.into()];
            let mut running = start_stderr_gated(call).unwrap();
            running.release_stderr().unwrap();
            if overflow {
                let failure = running.finish().unwrap_err();
                assert!(matches!(failure.kind, FailureKind::OutputLimit));
                assert_eq!(failure.stderr.len(), OUTPUT_LIMIT);
            } else {
                running
                    .wait_for(ReplyStream::Stderr, b"diagnostic")
                    .unwrap();
                assert_eq!(running.finish().unwrap().stderr, b"diagnostic");
            }
        }
    }

    #[test]
    fn dropping_a_closed_stderr_gate_cleans_up_the_group() {
        let (fixture, call) = parent("wait");
        let mut running = start_stderr_gated(call).unwrap();
        running.wait_for(ReplyStream::Stdout, b"out-ready").unwrap();
        let group = running.pid();
        drop(running);
        assert_gone(group, grandchild(&fixture));
    }
}
