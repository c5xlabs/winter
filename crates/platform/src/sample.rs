//! Development-only sample handoff: path validation and the sample's environment policy.

use std::convert::Infallible;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::process::{ExecRequest, Process};

/// Environment variable naming the absolute path of the development sample executable.
pub const SAMPLE_PATH_ENV: &str = "WINTER_DEV_SAMPLE_PATH";

/// The raw argument tail following `winter sample`, forwarded byte-for-byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleRequest {
    pub args: Vec<OsString>,
}

/// Why the handoff to the sample could not complete.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("{SAMPLE_PATH_ENV} is not set or is empty")]
    MissingPath,
    #[error("{SAMPLE_PATH_ENV} must be an absolute path, got {}", .0.display())]
    RelativePath(PathBuf),
    #[error("cannot replace the process with {}: {source}", executable.display())]
    Replacement {
        executable: PathBuf,
        source: io::Error,
    },
}

/// Validates the sample path and replaces the process through `process`.
///
/// `inherited` is the caller's environment snapshot. The sample path is read from it, and the
/// sample receives it without that exact key, in the inherited working directory and with no
/// inherited descriptors.
///
/// Returns only on failure. No filesystem preflight, canonicalization or PATH lookup occurs.
pub fn run_sample(
    request: SampleRequest,
    mut inherited: Vec<(OsString, OsString)>,
    process: &mut dyn Process,
) -> Result<Infallible, LaunchError> {
    let executable = match inherited.iter().find(|(key, _)| key == SAMPLE_PATH_ENV) {
        Some((_, value)) if !value.is_empty() => PathBuf::from(value),
        _ => return Err(LaunchError::MissingPath),
    };
    if !Path::new(&executable).is_absolute() {
        return Err(LaunchError::RelativePath(executable));
    }
    inherited.retain(|(key, _)| key != SAMPLE_PATH_ENV);
    let exec = ExecRequest {
        executable: executable.clone(),
        args: request.args,
        cwd: None,
        env: inherited,
        inherited_fds: Vec::new(),
    };
    match process.replace(exec) {
        Ok(never) => match never {},
        Err(source) => Err(LaunchError::Replacement { executable, source }),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    #[derive(Default)]
    struct Recording(Vec<ExecRequest>);

    impl Process for Recording {
        fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
            self.0.push(request);
            Err(io::Error::other("recorded"))
        }
    }

    fn os(bytes: &[u8]) -> OsString {
        OsString::from_vec(bytes.to_vec())
    }

    fn pair(key: &[u8], value: &[u8]) -> (OsString, OsString) {
        (os(key), os(value))
    }

    #[test]
    fn only_the_exact_sample_key_is_dropped() {
        let kept = vec![
            pair(b"WINTER_DEV_SAMPLE_PATH_X", b"1"),
            pair(b"winter_dev_sample_path", b"2"),
            pair(b"KEEP\xfd", b"\xff\xfe"),
        ];
        let mut inherited = kept.clone();
        inherited.insert(1, pair(b"WINTER_DEV_SAMPLE_PATH", b"/opt/\xff"));
        let mut process = Recording::default();
        let request = SampleRequest {
            args: vec![os(b"a\xff")],
        };

        let error = run_sample(request, inherited, &mut process).unwrap_err();

        assert!(matches!(error, LaunchError::Replacement { .. }));
        let [exec] = &process.0[..] else {
            panic!("expected one replacement");
        };
        assert_eq!(exec.executable.as_os_str(), os(b"/opt/\xff"));
        assert_eq!(exec.args, [os(b"a\xff")]);
        assert_eq!(exec.env, kept);
        assert_eq!(exec.cwd, None);
        assert!(exec.inherited_fds.is_empty());
    }

    #[test]
    fn unusable_sample_paths_never_reach_the_process() {
        for (inherited, relative) in [
            (vec![], false),
            (vec![pair(b"WINTER_DEV_SAMPLE_PATH", b"")], false),
            (vec![pair(b"WINTER_DEV_SAMPLE_PATH_X", b"/x")], false),
            (vec![pair(b"WINTER_DEV_SAMPLE_PATH", b"rel/p")], true),
        ] {
            let mut process = Recording::default();
            let request = SampleRequest { args: vec![] };
            let error = run_sample(request, inherited, &mut process).unwrap_err();
            assert!(process.0.is_empty());
            assert_eq!(matches!(error, LaunchError::RelativePath(_)), relative);
            assert_eq!(matches!(error, LaunchError::MissingPath), !relative);
        }
    }
}
