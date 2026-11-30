//! Contracts for dispatching a command to a versioned component.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

/// A component the launcher dispatches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Group `workspace`, executable `winter-workspace`.
    Workspace,
    /// Group `hub`, executable `winter-hub`.
    Hub,
    /// Group `runner`, executable `winter-runner`.
    Runner,
}

/// An exact release version, such as `1.4.0` or `2.0.0-rc.1`; never a range or an alias.
///
/// The grammar is `MAJOR.MINOR.PATCH[-PRERELEASE]`, numeric parts without leading zeros and
/// `PRERELEASE` in `[0-9A-Za-z.-]`. Only a validating constructor may create one, because a
/// version becomes a path component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version(String);

impl Version {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where a version selection came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionSource {
    /// The nearest `.winter/config.toml`; [`Role::Workspace`] only.
    Pin { file: PathBuf },
    /// The `.winterrc` that supplied this role's winning value.
    Directory { file: PathBuf },
    /// The user-selected default.
    UserDefault { file: PathBuf },
}

/// The version chosen for a role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub role: Role,
    pub version: Version,
    /// Carried into every dispatch diagnostic.
    pub source: SelectionSource,
}

/// A command to hand to a component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchRequest {
    pub role: Role,
    /// Every token after the group, unchanged.
    pub args: Vec<OsString>,
}

/// The process inputs dispatch reads, captured by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchEnv {
    pub cwd: PathBuf,
    pub config_home: PathBuf,
    pub cache_home: PathBuf,
    pub target: &'static str,
    /// The inherited environment with native keys and values.
    pub inherited: Vec<(OsString, OsString)>,
}

/// Why a dispatch could not hand off to its component.
#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("no version is selected for the {role:?} role")]
    NoSelection { role: Role, searched: Vec<PathBuf> },
    #[error("invalid configuration {}: {reason}", file.display())]
    InvalidConfig { file: PathBuf, reason: String },
    #[error("the selected release is not cached at {}", dir.display())]
    NotCached { selection: Selection, dir: PathBuf },
    #[error("invalid component manifest {}: {reason}", file.display())]
    InvalidManifest {
        selection: Selection,
        file: PathBuf,
        reason: String,
    },
    #[error("unsupported handoff version {handoff}")]
    IncompatibleHandoff { selection: Selection, handoff: u32 },
    #[error("cannot replace the process with {}: {source}", executable.display())]
    Replacement {
        selection: Selection,
        executable: PathBuf,
        source: io::Error,
    },
}
