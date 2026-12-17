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
//! Under the name of a program the launcher starts it instead stands in for that program,
//! steered by the environment variables `Control` names. It interprets no argument unless said
//! otherwise, and every stand-in ends itself with code 75 after 30 seconds, released or not.
//!
//! As `winter`, `winter-workspace`, `winter-hub` or `winter-runner` it writes one `Record` of
//! its arguments, working directory, environment, open descriptors and synchronized source to
//! stdout, or to `REPORT`'s file; then copies stdin to stdout (`ECHO`), writes `STDERR`'s
//! bytes, announces itself and waits for `HOLD`'s file, and exits with `EXIT`'s code. With
//! `STREAMS` set, it first writes to that file which of descriptors 0, 1, 2 and 7 it was started
//! with.
//!
//! With `HANDOFF` set it is instead a handoff version 1 component. It reads
//! `WINTER_INVOKED_AS` once and removes it, and uses it, or its own name when unset or empty,
//! as the prefix of `[--help]`, `help nested`, `nested --help`, `examples` and usage errors
//! (exit 2). `--version` never changes. `spawn` runs a recording child and waits for it.
//!
//! As `uv` it takes `sync --project DIR` for `$UV_PROJECT_ENVIRONMENT`: it writes
//! `UV_REPORT`'s file, appends to `RUNS`' file, writes `DIR/uv.lock` and a cache entry under
//! `$XDG_CACHE_HOME/uv`, installs the entrypoint `UV_INSTALL` says and records `DIR` in the
//! venv; then blocks the stamp (`UV_BLOCK_STAMP`), announces itself and waits for `UV_GATE`'s
//! file, and exits with `UV_EXIT`'s code. `UV_IGNORE_SIGNALS` makes it ignore SIGHUP, SIGINT,
//! SIGQUIT and SIGTERM. It is one process and starts none.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

use winter_platform::{
    ExecRequest, Process, UnixProcess, note_closed_standard_streams, standard_stream_was_closed,
    terminate_by_signal,
};
use winter_test_harness::{Control, Descriptor, Record};

const USAGE: u8 = 64;
const REPLACE_FAILED: u8 = 70;
const EXPIRED: i32 = 75;
const PROGRAMS: [&str; 4] = ["winter", "winter-workspace", "winter-hub", "winter-runner"];
const SYNCHRONIZER: &str = "uv";
const INVOKED_AS: &str = "WINTER_INVOKED_AS";
/// How long any stand-in may live: a fixture nothing releases still ends.
const LIFETIME: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(5);
/// Descriptors above this are not probed.
const DESCRIPTOR_LIMIT: RawFd = 1024;

/// Runs at load, before the Rust runtime reopens a closed standard stream.
// SAFETY: both sections hold C function pointers the loader calls before `main`, and this one
// only queries descriptor flags and sets an atomic.
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(
    target_vendor = "apple",
    unsafe(link_section = "__DATA,__mod_init_func")
)]
static NOTE_CLOSED_STREAMS: extern "C" fn() = note_closed_standard_streams;

/// Writes to `file` whether each of descriptors 0, 1, 2 and 7 was open when this process
/// started, as ` 0=open 1=closed …`.
fn streams(file: &Path) -> io::Result<()> {
    // SAFETY: querying descriptor flags takes no pointers and fails only when closed. It runs
    // before this process opens anything.
    let seventh = unsafe { libc::fcntl(7, libc::F_GETFD) } != -1;
    let states: String = [0, 1, 2, 7]
        .map(|number| {
            let open = match number {
                7 => seventh,
                standard => !standard_stream_was_closed(standard),
            };
            format!(" {number}={}", if open { "open" } else { "closed" })
        })
        .concat();
    fs::write(file, states)
}

/// The name this process was started under.
fn started_as() -> Option<String> {
    let argv0 = std::env::args_os().next()?;
    Some(Path::new(&argv0).file_name()?.to_str()?.to_owned())
}

/// The descriptors of 3 and higher that are open, probed before this process opens any.
fn descriptors() -> io::Result<Vec<Descriptor>> {
    let mut open = Vec::new();
    for number in 3..DESCRIPTOR_LIMIT {
        // SAFETY: querying descriptor flags takes no pointers and fails only when closed.
        if unsafe { libc::fcntl(number, libc::F_GETFD) } == -1 {
            continue;
        }
        // SAFETY: the descriptor is open, and `ManuallyDrop` never closes what it does not own.
        let file = ManuallyDrop::new(unsafe { File::from_raw_fd(number) });
        let metadata = file.metadata()?;
        open.push(Descriptor {
            number,
            device: metadata.dev(),
            inode: metadata.ino(),
        });
    }
    Ok(open)
}

fn record() -> io::Result<Record> {
    let descriptors = descriptors()?;
    let source = std::env::var_os("VIRTUAL_ENV")
        .and_then(|venv| fs::read(Path::new(&venv).join(Control::SOURCE_MARKER)).ok())
        .map(|bytes| OsString::from_vec(bytes).into());
    Ok(Record {
        pid: std::process::id(),
        argv: std::env::args_os().collect(),
        cwd: std::env::current_dir()?,
        env: std::env::vars_os().collect(),
        descriptors,
        source,
    })
}

/// Publishes a report whole, so that a reader never sees part of one.
fn report(file: &Path, record: &Record) -> io::Result<()> {
    let mut partial = file.as_os_str().to_os_string();
    partial.push(".partial");
    fs::write(&partial, record.encode())?;
    fs::rename(partial, file)
}

fn set(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn code(name: &str) -> io::Result<u8> {
    set(name).map_or(Ok(0), |value| {
        value
            .to_str()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| invalid("expected an exit code"))
    })
}

/// Announces `marker` on stderr, then waits until `gate` exists.
fn hold(marker: &[u8], gate: &Path) -> io::Result<()> {
    io::stderr().write_all(marker)?;
    while !gate.try_exists()? {
        thread::sleep(POLL);
    }
    Ok(())
}

/// Ends this process once `LIFETIME` has passed.
fn expire() {
    thread::spawn(|| {
        thread::sleep(LIFETIME);
        std::process::exit(EXPIRED);
    });
}

/// The recording stand-in.
fn program() -> io::Result<u8> {
    if let Some(file) = set(Control::STREAMS) {
        streams(Path::new(&file))?;
    }
    let record = record()?;
    expire();
    match set(Control::REPORT) {
        Some(file) => report(Path::new(&file), &record)?,
        None => {
            let mut stdout = io::stdout();
            stdout.write_all(&record.encode())?;
            stdout.flush()?;
        }
    }
    if set(Control::ECHO).is_some() {
        let mut stdout = io::stdout();
        io::copy(&mut io::stdin(), &mut stdout)?;
        stdout.flush()?;
    }
    if let Some(bytes) = set(Control::STDERR) {
        io::stderr().write_all(bytes.as_bytes())?;
    }
    if let Some(gate) = set(Control::HOLD) {
        hold(Control::HELD, Path::new(&gate))?;
    }
    code(Control::EXIT)
}

/// The handoff version 1 component stand-in.
fn component(name: &str) -> io::Result<u8> {
    let prefix = set(INVOKED_AS)
        .filter(|value| !value.is_empty())
        .map_or_else(|| name.to_owned(), |v| v.to_string_lossy().into_owned());
    // SAFETY: this process has one thread here, so nothing reads the environment concurrently.
    unsafe { std::env::remove_var(INVOKED_AS) };
    expire();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap_or("?")).collect();
    let mut stdout = io::stdout();
    match args[..] {
        [] | ["-h" | "--help" | "help"] => writeln!(
            stdout,
            "Usage: {prefix} <command>\nRun `{prefix} help nested` for nested commands."
        )?,
        ["help", "nested"] | ["nested", "-h" | "--help"] => {
            writeln!(stdout, "Usage: {prefix} nested <command>")?;
        }
        ["examples"] => writeln!(stdout, "Examples:\n  {prefix} nested run")?,
        ["-V" | "--version"] => writeln!(stdout, "{name} 0.0.0-fixture")?,
        ["spawn"] => {
            let status = Command::new(std::env::current_exe()?.canonicalize()?)
                .arg0("winter")
                .env_remove(Control::HANDOFF)
                .status()?;
            return Ok(u8::from(!status.success()));
        }
        _ => {
            writeln!(
                io::stderr(),
                "{prefix}: unknown command {args:?}\nUsage: {prefix} <command>"
            )?;
            return Ok(2);
        }
    }
    stdout.flush()?;
    Ok(0)
}

/// Writes the entrypoint `UV_INSTALL` asks for into `venv`.
fn install(venv: &Path) -> io::Result<()> {
    let bin = venv.join("bin");
    fs::create_dir_all(&bin)?;
    let entrypoint = bin.join("winter");
    match fs::remove_file(&entrypoint) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let write = |body: &[u8], mode| {
        fs::write(&entrypoint, body)?;
        fs::set_permissions(&entrypoint, Permissions::from_mode(mode))
    };
    match set(Control::UV_INSTALL).as_ref().and_then(|v| v.to_str()) {
        None => symlink(std::env::current_exe()?.canonicalize()?, &entrypoint),
        Some("none") => Ok(()),
        Some("unexecutable") => write(b"#!/bin/sh\n", 0o644),
        // Neither a kernel image format nor an interpreter line.
        Some("invalid") => write(b"\x7fX\xff\x01\x02\x03\xde\xad", 0o755),
        Some(_) => Err(invalid("unknown entrypoint mode")),
    }
}

/// The `uv` stand-in.
fn synchronizer() -> io::Result<u8> {
    let record = record()?;
    if set(Control::UV_IGNORE_SIGNALS).is_some() {
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
            // SAFETY: ignoring installs no handler.
            if unsafe { libc::signal(signal, libc::SIG_IGN) } == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    expire();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let project = match &args[..] {
        [sync, flag, project] if sync == "sync" && flag == "--project" => PathBuf::from(project),
        _ => return Err(invalid("expected `sync --project DIR`")),
    };
    let venv = PathBuf::from(
        set("UV_PROJECT_ENVIRONMENT").ok_or_else(|| invalid("no UV_PROJECT_ENVIRONMENT"))?,
    );
    if let Some(file) = set(Control::UV_REPORT) {
        report(Path::new(&file), &record)?;
    }
    if let Some(runs) = set(Control::RUNS) {
        let line = [project.as_os_str().as_bytes(), b"\n"].concat();
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(runs)?
            .write_all(&line)?;
    }
    fs::write(project.join("uv.lock"), "version = 1\n")?;
    if let Some(cache) = set("XDG_CACHE_HOME") {
        let cache = Path::new(&cache).join(SYNCHRONIZER);
        fs::create_dir_all(&cache)?;
        fs::write(cache.join("fixture-entry"), "")?;
    }
    install(&venv)?;
    fs::write(
        venv.join(Control::SOURCE_MARKER),
        project.as_os_str().as_bytes(),
    )?;
    if set(Control::UV_BLOCK_STAMP).is_some() {
        // A directory cannot be replaced by the file renamed onto it.
        fs::create_dir(venv.join(Control::STAMP))?;
    }
    if let Some(gate) = set(Control::UV_GATE) {
        hold(Control::UV_HELD, Path::new(&gate))?;
    }
    code(Control::UV_EXIT)
}

/// The stand-in for the program this process was started as, if it is one.
fn stand_in() -> Option<io::Result<u8>> {
    let name = started_as()?;
    if name == SYNCHRONIZER {
        return Some(synchronizer());
    }
    PROGRAMS.contains(&name.as_str()).then(|| {
        if set(Control::HANDOFF).is_some() {
            component(&name)
        } else {
            program()
        }
    })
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
    if let Some(ended) = stand_in() {
        return match ended {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                let _ = writeln!(io::stderr(), "winter-process-fixture: {error}");
                ExitCode::from(USAGE)
            }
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
