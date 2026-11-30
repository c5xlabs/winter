//! Contracts for dispatching a command to a versioned component.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use crate::selection::{ConfigFiles, Search, Version};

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

impl Role {
    pub(crate) const ALL: [Self; 3] = [Self::Workspace, Self::Hub, Self::Runner];

    /// The command group, which is also the role's key in a `versions` table.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Hub => "hub",
            Self::Runner => "runner",
        }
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

/// Selects the exact version of `role`: for [`Role::Workspace`] the nearest pin, then the
/// merged ancestor `.winterrc` files, then the user default.
///
/// Reads only through `files`, from `env.cwd`, its ancestors and `env.config_home`.
pub fn resolve(
    role: Role,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
) -> Result<Selection, DispatchError> {
    let select = |version: Version, source: SelectionSource| Selection {
        role,
        version,
        source,
    };
    let mut search = Search::new(files);
    if role == Role::Workspace
        && let Some((version, file)) = search.pin(&env.cwd)?
    {
        return Ok(select(version, SelectionSource::Pin { file }));
    }
    if let Some((version, file)) = search.directory(&env.cwd, role)? {
        return Ok(select(version, SelectionSource::Directory { file }));
    }
    if let Some((version, file)) = search.user_default(&env.config_home, role)? {
        return Ok(select(version, SelectionSource::UserDefault { file }));
    }
    Err(DispatchError::NoSelection {
        role,
        searched: search.into_searched(),
    })
}
