//! The process-replacement port, its Unix adapter, the standard streams inherited closed, and
//! termination of the launcher by a signal.

use std::convert::Infallible;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::exec_image::{ExecImage, cstring};

/// A request to replace the current process image.
#[derive(Debug)]
pub struct ExecRequest {
    /// The file to execute, which also becomes `argv[0]`. No `PATH` lookup applies.
    pub executable: PathBuf,
    /// The arguments following `argv[0]`.
    pub args: Vec<OsString>,
    /// The new image's working directory; `None` keeps the current one.
    pub cwd: Option<PathBuf>,
    /// The new image's whole environment.
    pub env: Vec<(OsString, OsString)>,
    /// Descriptors, numbered 3 or higher, that stay open across a successful replacement.
    pub inherited_fds: Vec<OwnedFd>,
}

/// The standard streams [`note_closed_standard_streams`] found closed, a bit per descriptor.
static CLOSED_AT_ENTRY: AtomicU8 = AtomicU8::new(0);

/// Records which of descriptors 0, 1 and 2 are closed.
///
/// The Rust runtime opens `/dev/null` over a closed standard stream before `main`, so an
/// executable runs this from a load-time initializer. [`UnixProcess`] then hands those streams
/// to the new image closed again.
pub extern "C" fn note_closed_standard_streams() {
    for fd in 0..=libc::STDERR_FILENO {
        // SAFETY: querying descriptor flags takes no pointers and fails only when closed.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
            CLOSED_AT_ENTRY.fetch_or(1 << fd, Ordering::Relaxed);
        }
    }
}

/// Whether [`note_closed_standard_streams`] found the standard stream `fd` closed.
pub fn standard_stream_was_closed(fd: RawFd) -> bool {
    (0..=libc::STDERR_FILENO).contains(&fd)
        && CLOSED_AT_ENTRY.load(Ordering::Relaxed) & (1 << fd) != 0
}

/// Port: replaces the current process image. Returns only on failure.
pub trait Process {
    fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible>;
}

/// Adapter that replaces the process with a raw `execve`.
///
/// `execvp` and `CommandExt::exec` are deliberately not used: neither may fall back to a shell
/// for `ENOEXEC`, and neither searches `PATH` for an absolute handoff.
///
/// The environment is the request's alone; the process's own is never read. Standard streams are
/// left as they are, open or closed, and one noted closed at entry is closed by the replacement.
/// A failed replacement closes every owned descriptor and may
/// leave the working directory changed, so the caller should only report and exit.
#[derive(Debug, Default)]
pub struct UnixProcess;

/// Owned, NUL-free storage for `chdir` and `execve`.
struct ExecStorage {
    image: ExecImage,
    cwd: Option<CString>,
}

impl ExecStorage {
    fn new(
        executable: PathBuf,
        args: Vec<OsString>,
        env: Vec<(OsString, OsString)>,
        cwd: Option<PathBuf>,
    ) -> io::Result<Self> {
        let image = ExecImage::new(executable, args, env)?;
        let cwd = cwd
            .map(|dir| cstring(dir.into_os_string().into_vec()))
            .transpose()?;
        Ok(Self { image, cwd })
    }
}

/// Rejects a standard stream among the owned descriptors, releasing it without closing it.
fn refuse_standard_streams(fds: Vec<OwnedFd>) -> io::Result<Vec<OwnedFd>> {
    let (standard, owned): (Vec<_>, Vec<_>) = fds
        .into_iter()
        .partition(|fd| fd.as_raw_fd() <= libc::STDERR_FILENO);
    if standard.is_empty() {
        return Ok(owned);
    }
    for fd in standard {
        // Giving up ownership: a caller's mistake must not close a standard stream.
        let _ = fd.into_raw_fd();
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "standard streams cannot be inherited descriptors",
    ))
}

fn set_close_on_exec(fd: RawFd, close: bool) -> io::Result<()> {
    // SAFETY: fcntl flag reads and writes take no pointers.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        let wanted = if close {
            flags | libc::FD_CLOEXEC
        } else {
            flags & !libc::FD_CLOEXEC
        };
        if flags == -1 || libc::fcntl(fd, libc::F_SETFD, wanted) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

impl Process for UnixProcess {
    fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
        let ExecRequest {
            executable,
            args,
            cwd,
            env,
            inherited_fds,
        } = request;
        // Owned until return: open through `execve`, closed by drop on any failure.
        let inherited_fds = refuse_standard_streams(inherited_fds)?;
        // All validation precedes the first effect on the process.
        let storage = ExecStorage::new(executable, args, env, cwd)?;
        if let Some(cwd) = &storage.cwd {
            // SAFETY: a NUL-terminated path that outlives the call.
            if unsafe { libc::chdir(cwd.as_ptr()) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        for fd in &inherited_fds {
            set_close_on_exec(fd.as_raw_fd(), false)?;
        }
        // The runtime's stand-in stays usable if the replacement fails.
        for fd in 0..=libc::STDERR_FILENO {
            if standard_stream_was_closed(fd) {
                set_close_on_exec(fd, true)?;
            }
        }
        // The Rust runtime ignores SIGPIPE and ignored dispositions survive execve, so the new
        // image would inherit it. Reset to default for the handoff and restore on failure so
        // the launcher's failure reply still sees EPIPE rather than dying by signal.
        // SAFETY: setting the default disposition installs no handler.
        let previous = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        let error = storage.image.exec();
        // SAFETY: restoring the disposition just read.
        unsafe { libc::signal(libc::SIGPIPE, previous) };
        Err(error)
    }
}

/// Ends the calling process by `signal`, with the default disposition and the signal unblocked,
/// so that its parent observes that termination.
///
/// Returns only when the signal did not end the process, such as for a number the system does
/// not have or a signal ignored by default; the caller then exits by code.
pub fn terminate_by_signal(signal: i32) {
    // SAFETY: the set is initialized by `sigemptyset` before use and outlives both calls that
    // read it. Setting the default disposition installs no handler, and `raise` takes no
    // pointers.
    unsafe {
        let mut set = std::mem::zeroed::<libc::sigset_t>();
        if libc::sigemptyset(&mut set) != 0 || libc::sigaddset(&mut set, signal) != 0 {
            return;
        }
        libc::signal(signal, libc::SIG_DFL);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
        libc::raise(signal);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::FromRawFd;

    use super::*;

    fn os(bytes: &[u8]) -> OsString {
        OsString::from_vec(bytes.to_vec())
    }

    fn path(bytes: &[u8]) -> PathBuf {
        PathBuf::from(os(bytes))
    }

    fn request(args: Vec<OsString>) -> ExecRequest {
        ExecRequest {
            executable: path(b"/opt/s \xff/sample"),
            args,
            cwd: None,
            env: vec![],
            inherited_fds: vec![],
        }
    }

    fn storage(request: ExecRequest) -> io::Result<ExecStorage> {
        ExecStorage::new(request.executable, request.args, request.env, request.cwd)
    }

    #[test]
    fn the_working_directory_is_exactly_the_requests() {
        assert!(storage(request(vec![])).unwrap().cwd.is_none());
        let mut r = request(vec![]);
        r.cwd = Some(path(b"/tmp/\xff"));
        assert_eq!(storage(r).unwrap().cwd.unwrap().as_bytes(), b"/tmp/\xff");
    }

    fn nul_requests() -> Vec<ExecRequest> {
        let mut executable = request(vec![]);
        executable.executable = path(b"/a\0b");
        let argument = request(vec![os(b"a\0")]);
        let mut key = request(vec![]);
        key.env = vec![(os(b"K\0"), os(b"v"))];
        let mut value = request(vec![]);
        value.env = vec![(os(b"K"), os(b"v\0"))];
        let mut cwd = request(vec![]);
        cwd.cwd = Some(path(b"/\0"));
        vec![executable, argument, key, value, cwd]
    }

    #[test]
    fn nul_bytes_are_invalid_input() {
        for bad in nul_requests() {
            let error = storage(bad).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    // Every case here fails before the adapter touches the test process.
    #[test]
    fn replace_rejects_nul_before_any_effect_and_closes_owned_descriptors() {
        let before = std::env::current_dir().unwrap();
        for mut bad in nul_requests() {
            let (mut reader, writer) = io::pipe().unwrap();
            if bad.cwd.is_none() {
                bad.cwd = Some(PathBuf::from("/"));
            }
            bad.inherited_fds = vec![writer.into()];
            let error = UnixProcess.replace(bad).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            // End of file proves the only write end is closed.
            assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        }
        assert_eq!(std::env::current_dir().unwrap(), before);
    }

    #[test]
    fn standard_streams_are_rejected_and_left_open() {
        for standard in 0..=2 {
            let (mut reader, writer) = io::pipe().unwrap();
            let mut r = request(vec![]);
            // SAFETY: the adapter releases a standard descriptor without closing it, so this
            // value never takes the stream away from the test process.
            let stream = unsafe { OwnedFd::from_raw_fd(standard) };
            r.inherited_fds = vec![writer.into(), stream];
            let error = UnixProcess.replace(r).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            // SAFETY: querying descriptor flags has no preconditions.
            assert_ne!(unsafe { libc::fcntl(standard, libc::F_GETFD) }, -1);
            assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        }
    }
}
