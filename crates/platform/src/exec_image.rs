//! The argument and environment image handed to `execve`, shared by the adapters that execute a
//! file directly: no `PATH` search, and no shell for a file the kernel cannot run.

use std::ffi::{CString, OsString, c_char};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// A NUL-terminated copy of `bytes`, refusing an embedded NUL.
pub(crate) fn cstring(bytes: Vec<u8>) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable, arguments, environment and working directory must not contain NUL bytes",
        )
    })
}

/// A NULL-terminated vector over `items`, valid while they are.
fn pointers(items: &[CString]) -> Vec<*const c_char> {
    items
        .iter()
        .map(|item| item.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect()
}

/// Owned, NUL-free storage for one `execve`, built in full beforehand so that executing it
/// allocates nothing and is safe between `fork` and `exec`.
pub(crate) struct ExecImage {
    executable: CString,
    /// Owns the strings `argv_pointers` refers to.
    #[cfg_attr(not(test), expect(dead_code, reason = "held for the pointers into it"))]
    argv: Vec<CString>,
    /// Owns the strings `envp_pointers` refers to.
    #[cfg_attr(not(test), expect(dead_code, reason = "held for the pointers into it"))]
    envp: Vec<CString>,
    argv_pointers: Vec<*const c_char>,
    envp_pointers: Vec<*const c_char>,
}

// SAFETY: the pointers refer to heap buffers that the same value owns and nothing mutates.
unsafe impl Send for ExecImage {}
// SAFETY: as above; shared access only reads.
unsafe impl Sync for ExecImage {}

impl ExecImage {
    /// `executable` also becomes `argv[0]`, and `env` is the whole environment.
    pub(crate) fn new(
        executable: PathBuf,
        args: Vec<OsString>,
        env: Vec<(OsString, OsString)>,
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
        Ok(Self {
            executable: cstring(path)?,
            argv_pointers: pointers(&argv),
            envp_pointers: pointers(&envp),
            argv,
            envp,
        })
    }

    /// Replaces the process image. Returns only on failure.
    pub(crate) fn exec(&self) -> io::Error {
        // SAFETY: NUL-terminated strings and NULL-terminated vectors that outlive the call.
        unsafe {
            libc::execve(
                self.executable.as_ptr(),
                self.argv_pointers.as_ptr(),
                self.envp_pointers.as_ptr(),
            );
        }
        io::Error::last_os_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(bytes: &[u8]) -> OsString {
        OsString::from_vec(bytes.to_vec())
    }

    fn text(items: &[CString]) -> Vec<Vec<u8>> {
        items.iter().map(|c| c.as_bytes().to_vec()).collect()
    }

    fn image(args: Vec<OsString>, env: Vec<(OsString, OsString)>) -> ExecImage {
        ExecImage::new(PathBuf::from(os(b"/opt/s \xff/sample")), args, env).unwrap()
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
        let image = image(args, vec![]);
        assert_eq!(image.executable.as_bytes(), b"/opt/s \xff/sample");
        assert_eq!(
            text(&image.argv),
            vec![
                b"/opt/s \xff/sample".to_vec(),
                b"inspect".to_vec(),
                b"".to_vec(),
                b"--".to_vec(),
                b"\xff\xfe".to_vec(),
                b"a b".to_vec()
            ]
        );
        assert_eq!(image.argv_pointers.len(), image.argv.len() + 1);
        assert!(image.argv_pointers.last().unwrap().is_null());
    }

    #[test]
    fn environment_is_exactly_the_given_entries() {
        let env = vec![
            (os(b"WINTER_DEV_SAMPLE_PATH"), os(b"/x")),
            (os(b"KEEP\xfd"), os(b"\xff=\xfe")),
            (os(b"EMPTY"), os(b"")),
        ];
        let image = image(vec![], env);
        assert_eq!(
            text(&image.envp),
            vec![
                b"WINTER_DEV_SAMPLE_PATH=/x".to_vec(),
                b"KEEP\xfd=\xff=\xfe".to_vec(),
                b"EMPTY=".to_vec()
            ]
        );
        assert_eq!(image.envp_pointers.len(), image.envp.len() + 1);
        assert!(image.envp_pointers.last().unwrap().is_null());
    }
}
