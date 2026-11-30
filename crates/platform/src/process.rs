//! The process-replacement port and its Unix adapter.

use std::convert::Infallible;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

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
/// left as they are, open or closed. A failed replacement closes every owned descriptor and may
/// leave the working directory changed, so the caller should only report and exit.
#[derive(Debug, Default)]
pub struct UnixProcess;

/// Owned, NUL-free storage for `chdir` and `execve` arguments.
pub(crate) struct ExecStorage {
    pub(crate) executable: CString,
    pub(crate) argv: Vec<CString>,
    pub(crate) envp: Vec<CString>,
    cwd: Option<CString>,
}

fn cstring(bytes: Vec<u8>) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable, arguments, environment and working directory must not contain NUL bytes",
        )
    })
}

impl ExecStorage {
    pub(crate) fn new(
        executable: PathBuf,
        args: Vec<OsString>,
        env: Vec<(OsString, OsString)>,
        cwd: Option<PathBuf>,
    ) -> io::Result<Self> {
        let path = executable.into_os_string().into_vec();
        let mut argv = vec![cstring(path.clone())?];
        for arg in args {
            argv.push(cstring(arg.into_vec())?);
        }
        let mut envp = Vec::with_capacity(env.len());
        for (key, value) in env {
            let mut entry = key.into_vec();
            entry.push(b'=');
            entry.extend(value.into_vec());
            envp.push(cstring(entry)?);
        }
        let cwd = cwd
            .map(|dir| cstring(dir.into_os_string().into_vec()))
            .transpose()?;
        Ok(Self {
            executable: cstring(path)?,
            argv,
            envp,
            cwd,
        })
    }
}

/// A NULL-terminated vector over `items`, valid while they are.
pub(crate) fn pointers(items: &[CString]) -> Vec<*const libc::c_char> {
    items
        .iter()
        .map(|item| item.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect()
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

fn clear_close_on_exec(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl flag reads and writes take no pointers; the caller owns `fd`.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1 {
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
        let argv = pointers(&storage.argv);
        let envp = pointers(&storage.envp);
        if let Some(cwd) = &storage.cwd {
            // SAFETY: a NUL-terminated path that outlives the call.
            if unsafe { libc::chdir(cwd.as_ptr()) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        for fd in &inherited_fds {
            clear_close_on_exec(fd.as_raw_fd())?;
        }
        // The Rust runtime ignores SIGPIPE and ignored dispositions survive execve, so the new
        // image would inherit it. Reset to default for the handoff and restore on failure so
        // the launcher's failure reply still sees EPIPE rather than dying by signal.
        // SAFETY: plain libc calls on storage that outlives them; NULL-terminated vectors.
        unsafe {
            let previous = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::execve(storage.executable.as_ptr(), argv.as_ptr(), envp.as_ptr());
            let error = io::Error::last_os_error();
            libc::signal(libc::SIGPIPE, previous);
            Err(error)
        }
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

    fn text(items: &[CString]) -> Vec<Vec<u8>> {
        items.iter().map(|c| c.as_bytes().to_vec()).collect()
    }

    #[test]
    fn argv_is_executable_then_exact_args() {
        let args = vec![
            os(b"inspect"),
            os(b""),
            os(b"--"),
            os(b"\xff\xfe"),
            os(b"a b"),
        ];
        let s = storage(request(args)).unwrap();
        assert_eq!(s.executable.as_bytes(), b"/opt/s \xff/sample");
        assert_eq!(
            text(&s.argv),
            vec![
                b"/opt/s \xff/sample".to_vec(),
                b"inspect".to_vec(),
                b"".to_vec(),
                b"--".to_vec(),
                b"\xff\xfe".to_vec(),
                b"a b".to_vec()
            ]
        );
        assert!(s.cwd.is_none());
    }

    #[test]
    fn environment_and_cwd_are_exactly_the_requests() {
        let mut r = request(vec![]);
        r.env = vec![
            (os(b"WINTER_DEV_SAMPLE_PATH"), os(b"/x")),
            (os(b"KEEP\xfd"), os(b"\xff=\xfe")),
            (os(b"EMPTY"), os(b"")),
        ];
        r.cwd = Some(path(b"/tmp/\xff"));
        let s = storage(r).unwrap();
        assert_eq!(
            text(&s.envp),
            vec![
                b"WINTER_DEV_SAMPLE_PATH=/x".to_vec(),
                b"KEEP\xfd=\xff=\xfe".to_vec(),
                b"EMPTY=".to_vec()
            ]
        );
        assert_eq!(s.cwd.unwrap().as_bytes(), b"/tmp/\xff");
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
