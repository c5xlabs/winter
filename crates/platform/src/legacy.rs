//! Contracts for handing a command to the legacy Python CLI.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "legacy setup preparation is not composed yet")
)]
mod venv;

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use crate::process::ExecRequest;

/// A command routed to the legacy CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyRequest {
    /// The original tail minus the first `--winter=PATH`; Python options stay unchanged.
    pub args: Vec<OsString>,
    /// The caller-supplied source path, resolved against the original working directory.
    pub source_override: Option<PathBuf>,
    /// Index in `args` of the temporary `init` token; `None` is a flag-gated command.
    pub init_index: Option<usize>,
}

/// The process inputs legacy setup reads, captured by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyEnv {
    pub cwd: PathBuf,
    pub inherited: Vec<(OsString, OsString)>,
    /// Launcher-entry time in epoch seconds, not an inherited timestamp.
    pub launch_time: OsString,
}

/// Why a legacy command could not be launched.
#[derive(Debug, thiserror::Error)]
pub enum LegacyError {
    #[error("no workspace found")]
    NoWorkspace,
    #[error("legacy commands are not enabled in {}", file.display())]
    Disabled { file: PathBuf },
    #[error("missing legacy CLI directory {}", dir.display())]
    MissingCli { dir: PathBuf },
    #[error("invalid legacy source {}: {reason}", path.display())]
    InvalidSource { path: PathBuf, reason: String },
    #[error("invalid configuration {}: {reason}", file.display())]
    InvalidConfig { file: PathBuf, reason: String },
    #[error("legacy setup failed at {}: {source}", path.display())]
    Setup { path: PathBuf, source: io::Error },
    #[error("environment {} is in use or changed during setup", venv.display())]
    Busy { venv: PathBuf },
    #[error("synchronizer {} failed: {status}", executable.display())]
    Sync {
        executable: PathBuf,
        status: ExitStatus,
    },
    #[error("cannot replace the process with {}: {source}", executable.display())]
    Replacement {
        executable: PathBuf,
        source: io::Error,
    },
}

/// Port: prepares the legacy CLI and describes the process to replace the launcher with.
pub trait LegacySetup {
    fn prepare(
        &mut self,
        request: LegacyRequest,
        env: &LegacyEnv,
    ) -> Result<ExecRequest, LegacyError>;
}
