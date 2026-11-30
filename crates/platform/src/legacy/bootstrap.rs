//! The temporary `init` bootstrap write: an empty workspace configuration, only where none
//! exists. It never truncates, replaces or deletes anything.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;

use super::LegacyError;

/// Creates `config`, empty, and its parent directory as needed. An existing entry is success.
pub(super) fn create_config(config: &Path) -> Result<(), LegacyError> {
    let setup = |path: &Path, source| LegacyError::Setup {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent).map_err(|error| setup(parent, error))?;
    }
    match OpenOptions::new().write(true).create_new(true).open(config) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(setup(config, error)),
    }
}
