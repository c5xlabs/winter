//! Service-test fixture that calls `UnixProcess::replace` directly.
//!
//! ```text
//! winter-process-fixture [OPTION]... -- EXECUTABLE [ARG...]
//!   --cwd DIR            set the request's working directory
//!   --env KEY=VALUE      add one entry to the request's environment, which is otherwise empty
//!   --inherit-fd N       hand over a close-on-exec descriptor numbered N (3 or higher)
//!   --close N            close standard stream N before the replacement
//!   --nul executable|argument|env|cwd
//!                        put a NUL byte, which no argv can carry, into that field
//! ```
//!
//! `winter-process-fixture --raise N [--ignore] [--block]` instead ignores and/or blocks signal
//! N, then calls `terminate_by_signal`; it exits 0 if that returns.
//!
//! A failed replacement exits 70 after reporting the error and whether each handed-over
//! descriptor is still open. Bad usage or a failed setup exits 64.
//!
//! Under the name of a launched program (`winter`, `winter-workspace`, `winter-hub` or
//! `winter-runner`) it instead stands in for that program: it writes one `Record` of its
//! arguments, working directory and environment to stdout and interprets none of them.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use winter_platform::{ExecRequest, Process, UnixProcess, terminate_by_signal};
use winter_test_harness::Record;

const USAGE: u8 = 64;
const REPLACE_FAILED: u8 = 70;
const RECORDED: [&str; 4] = ["winter", "winter-workspace", "winter-hub", "winter-runner"];

/// Whether this process was started under the name of a program it stands in for.
fn stands_in() -> bool {
    std::env::args_os().next().is_some_and(|argv0| {
        Path::new(&argv0)
            .file_name()
            .is_some_and(|name| RECORDED.iter().any(|recorded| name == *recorded))
    })
}

fn record() -> io::Result<()> {
    let record = Record {
        pid: std::process::id(),
        argv: std::env::args_os().collect(),
        cwd: std::env::current_dir()?,
        env: std::env::vars_os().collect(),
    };
    let mut stdout = io::stdout();
    stdout.write_all(&record.encode())?;
    stdout.flush()
}

struct Plan {
    request: ExecRequest,
    close: Vec<RawFd>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn number(value: Option<OsString>) -> io::Result<RawFd> {
    value
        .and_then(|v| v.to_str()?.parse().ok())
        .ok_or_else(|| invalid("expected a descriptor number"))
}

/// Opens a close-on-exec descriptor at exactly `target`.
fn descriptor(target: RawFd) -> io::Result<OwnedFd> {
    if target <= libc::STDERR_FILENO {
        return Err(invalid("a handed-over descriptor must be 3 or higher"));
    }
    let source = File::open("/dev/null")?;
    if source.as_raw_fd() == target {
        return Ok(source.into());
    }
    // SAFETY: duplicating a descriptor this function owns; no pointers are involved.
    let duplicate = unsafe { libc::fcntl(source.as_raw_fd(), libc::F_DUPFD_CLOEXEC, target) };
    if duplicate == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl just created this descriptor, so nothing else owns it.
    let duplicate = unsafe { OwnedFd::from_raw_fd(duplicate) };
    if duplicate.as_raw_fd() != target {
        return Err(invalid("the requested descriptor number is taken"));
    }
    Ok(duplicate)
}

fn with_nul(value: OsString) -> OsString {
    let mut bytes = value.into_vec();
    bytes.push(0);
    OsString::from_vec(bytes)
}

fn plan(mut args: impl Iterator<Item = OsString>) -> io::Result<Plan> {
    let mut cwd = None;
    let mut env = Vec::new();
    let mut inherited_fds = Vec::new();
    let mut close = Vec::new();
    let mut nul = None;
    loop {
        let flag = args.next().ok_or_else(|| invalid("missing --"))?;
        match flag.to_str() {
            Some("--") => break,
            Some("--cwd") => cwd = args.next().map(PathBuf::from),
            Some("--env") => {
                let entry = args.next().unwrap_or_default().into_vec();
                let split = entry
                    .iter()
                    .position(|b| *b == b'=')
                    .ok_or_else(|| invalid("expected KEY=VALUE"))?;
                env.push((
                    OsString::from_vec(entry[..split].to_vec()),
                    OsString::from_vec(entry[split + 1..].to_vec()),
                ));
            }
            Some("--inherit-fd") => inherited_fds.push(descriptor(number(args.next())?)?),
            Some("--close") => close.push(number(args.next())?),
            Some("--nul") => nul = args.next(),
            _ => return Err(invalid("unknown option")),
        }
    }
    let mut executable = PathBuf::from(args.next().ok_or_else(|| invalid("missing EXECUTABLE"))?);
    let mut args: Vec<OsString> = args.collect();
    match nul.as_ref().map(|field| field.as_bytes()) {
        None => (),
        Some(b"executable") => executable = with_nul(executable.into()).into(),
        Some(b"argument") => args.push(with_nul("argument".into())),
        Some(b"env") => env.push(("NUL".into(), with_nul("value".into()))),
        Some(b"cwd") => cwd = Some(with_nul("/".into()).into()),
        Some(_) => return Err(invalid("unknown --nul field")),
    }
    Ok(Plan {
        request: ExecRequest {
            executable,
            args,
            cwd,
            env,
            inherited_fds,
        },
        close,
    })
}

/// The `--raise` mode.
fn raise(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let signal = number(args.next())?;
    for flag in args {
        // SAFETY: ignoring installs no handler, and the set is initialized before it is read.
        let done = unsafe {
            match flag.to_str() {
                Some("--ignore") => libc::signal(signal, libc::SIG_IGN) != libc::SIG_ERR,
                Some("--block") => {
                    let mut set = std::mem::zeroed::<libc::sigset_t>();
                    libc::sigemptyset(&mut set) == 0
                        && libc::sigaddset(&mut set, signal) == 0
                        && libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) == 0
                }
                _ => false,
            }
        };
        if !done {
            return Err(invalid("cannot apply the signal option"));
        }
    }
    terminate_by_signal(signal);
    Ok(())
}

fn main() -> ExitCode {
    if stands_in() {
        return match record() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(USAGE),
        };
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|first| first == "--raise")
    {
        return match raise(std::env::args_os().skip(2)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(USAGE),
        };
    }
    let Plan { request, close } = match plan(std::env::args_os().skip(1)) {
        Ok(plan) => plan,
        Err(error) => {
            let _ = writeln!(io::stderr(), "winter-process-fixture: {error}");
            return ExitCode::from(USAGE);
        }
    };
    let handed_over: Vec<RawFd> = request
        .inherited_fds
        .iter()
        .map(AsRawFd::as_raw_fd)
        .collect();
    // The Rust runtime reopens closed standard streams before `main`, so close them here.
    for fd in close {
        // SAFETY: only standard streams are closed, and nothing here holds them as owned values.
        if !(0..=2).contains(&fd) || unsafe { libc::close(fd) } != 0 {
            return ExitCode::from(USAGE);
        }
    }
    let Err(error) = UnixProcess.replace(request);
    let mut report = format!(
        "replace failed: kind={:?} errno={}\n",
        error.kind(),
        error.raw_os_error().unwrap_or(0)
    );
    for fd in handed_over {
        // SAFETY: querying descriptor flags has no preconditions.
        let open = unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
        let state = if open { "open" } else { "closed" };
        report.push_str(&format!("fd {fd} {state}\n"));
    }
    let _ = io::stderr().write_all(report.as_bytes());
    ExitCode::from(REPLACE_FAILED)
}
