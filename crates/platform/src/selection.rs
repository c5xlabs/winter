//! Version selection: release validation, the configuration-file port and its filesystem
//! adapter, and the reading of every file that can select a version.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::dispatch::{DispatchError, Role};

/// An exact release version, such as `1.4.0` or `2.0.0-rc.1`; never a range or an alias.
///
/// The grammar is `MAJOR.MINOR.PATCH[-PRERELEASE]`, numeric parts without leading zeros and
/// `PRERELEASE` one or more dot-separated non-empty identifiers over `[0-9A-Za-z-]`, so no
/// value holds a path separator or `..`. [`Version::parse`] is the only constructor, because a
/// version becomes a path component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version(String);

impl Version {
    pub fn parse(value: &str) -> Result<Self, VersionError> {
        if is_exact_release(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(VersionError {
                value: value.to_owned(),
            })
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A string that is not an exact release version.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is not an exact release version (MAJOR.MINOR.PATCH[-PRERELEASE])")]
pub struct VersionError {
    pub value: String,
}

fn is_exact_release(value: &str) -> bool {
    let (core, prerelease) = match value.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (value, None),
    };
    let numeric = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part == "0" || !part.starts_with('0'))
    };
    let identifier = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    core.split('.').count() == 3
        && core.split('.').all(numeric)
        && prerelease.is_none_or(|prerelease| prerelease.split('.').all(identifier))
}

/// The directory of the user configuration, below the config home.
pub(crate) const USER_CONFIG_DIR: &str = "winter";
/// The user configuration's name in [`USER_CONFIG_DIR`].
pub(crate) const USER_CONFIG_FILE: &str = "config.toml";

/// The user configuration below `config_home`.
pub(crate) fn user_config(config_home: &Path) -> PathBuf {
    config_home.join(USER_CONFIG_DIR).join(USER_CONFIG_FILE)
}

/// Port: reads the files that select versions and the manifests of cached components.
pub trait ConfigFiles {
    /// The whole content of the file at `path`. Only [`io::ErrorKind::NotFound`] means the file
    /// is absent.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
}

/// Adapter that reads the host filesystem.
#[derive(Debug, Default)]
pub struct HostFiles;

impl ConfigFiles for HostFiles {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
}

type ObservedFile = Result<Vec<u8>, (io::ErrorKind, String)>;

/// File reads shared for one observation. Drop this view before observing again.
pub struct ViewFiles<'a> {
    files: &'a dyn ConfigFiles,
    observed: RefCell<HashMap<PathBuf, ObservedFile>>,
}

impl<'a> ViewFiles<'a> {
    pub fn new(files: &'a dyn ConfigFiles) -> Self {
        Self {
            files,
            observed: RefCell::new(HashMap::new()),
        }
    }

    /// Seed the user configuration from a caller's locked read, including absence.
    pub fn with_user_file(
        files: &'a dyn ConfigFiles,
        config_home: &Path,
        content: Option<Vec<u8>>,
    ) -> Self {
        let view = Self::new(files);
        view.observed.borrow_mut().insert(
            user_config(config_home),
            content.ok_or_else(|| (io::ErrorKind::NotFound, "file not found".to_owned())),
        );
        view
    }

    /// Resolve only the effective selection, preserving the shim's short circuit.
    pub fn effective(
        &self,
        role: Role,
        env: &crate::dispatch::DispatchEnv,
    ) -> Result<Option<crate::dispatch::Selection>, DispatchError> {
        match crate::dispatch::resolve(role, env, self) {
            Ok(selection) => Ok(Some(selection)),
            Err(DispatchError::NoSelection { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Observe both effective selection and independent user default.
    pub fn role(&self, role: Role, env: &crate::dispatch::DispatchEnv) -> RoleView {
        let effective = self.effective(role, env);
        let default = Search::new(self, role)
            .user_default(&env.config_home)
            .map(|found| found.map(|(version, _)| version));
        RoleView { effective, default }
    }
}

/// Independent results for one role in a shared observation.
#[derive(Debug)]
pub struct RoleView {
    pub effective: Result<Option<crate::dispatch::Selection>, DispatchError>,
    pub default: Result<Option<Version>, DispatchError>,
}

impl ConfigFiles for ViewFiles<'_> {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut observed = self.observed.borrow_mut();
        let result = observed.entry(path.to_owned()).or_insert_with(|| {
            self.files
                .read(path)
                .map_err(|error| (error.kind(), error.to_string()))
        });
        result
            .clone()
            .map_err(|(kind, message)| io::Error::new(kind, message))
    }
}

/// The TOML table in `file`, or `None` when it does not exist. The error is the reason a file
/// that is there cannot be used.
pub(crate) fn read_table(
    files: &dyn ConfigFiles,
    file: &Path,
) -> Result<Option<toml::Table>, String> {
    let bytes = match files.read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let text = String::from_utf8(bytes).map_err(|error| error.to_string())?;
    toml::from_str(&text)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// A version and the file that supplied it.
pub(crate) type Found = (Version, PathBuf);

/// One resolution's reads, recording every path consulted in order.
pub(crate) struct Search<'a> {
    files: &'a dyn ConfigFiles,
    role: Role,
    searched: Vec<PathBuf>,
}

impl<'a> Search<'a> {
    pub(crate) fn new(files: &'a dyn ConfigFiles, role: Role) -> Self {
        Self {
            files,
            role,
            searched: Vec::new(),
        }
    }

    /// The Workspace pin of the nearest `.winter/config.toml`. That file ends discovery whether
    /// or not it pins a version.
    pub(crate) fn pin(&mut self, cwd: &Path) -> Result<Option<Found>, DispatchError> {
        for dir in cwd.ancestors() {
            let file = dir.join(".winter/config.toml");
            if let Some(table) = self.table(&file)? {
                let pin = self.versions(&table, &file, &[Role::Workspace])?.pop();
                return Ok(pin.map(|(_, version)| (version, file)));
            }
        }
        Ok(None)
    }

    /// The role's value after merging every ancestor `.winterrc` from the root to `cwd`.
    pub(crate) fn directory(&mut self, cwd: &Path) -> Result<Option<Found>, DispatchError> {
        let mut dirs: Vec<&Path> = cwd.ancestors().collect();
        dirs.reverse();
        let mut winner = None;
        for dir in dirs {
            // Every file is read and validated, including values a child overrides.
            if let Some(found) = self.selected(dir.join(".winterrc"))? {
                winner = Some(found);
            }
        }
        Ok(winner)
    }

    /// The role's user-selected default.
    pub(crate) fn user_default(
        &mut self,
        config_home: &Path,
    ) -> Result<Option<Found>, DispatchError> {
        self.selected(user_config(config_home))
    }

    pub(crate) fn into_searched(self) -> Vec<PathBuf> {
        self.searched
    }

    /// The role's value in a file whose every recognized `versions` key must be valid.
    fn selected(&mut self, file: PathBuf) -> Result<Option<Found>, DispatchError> {
        let Some(table) = self.table(&file)? else {
            return Ok(None);
        };
        let found = self
            .versions(&table, &file, &Role::ALL)?
            .into_iter()
            .find(|(candidate, _)| *candidate == self.role);
        Ok(found.map(|(_, version)| (version, file)))
    }

    /// The parsed file, or `None` when it does not exist.
    fn table(&mut self, file: &Path) -> Result<Option<toml::Table>, DispatchError> {
        self.searched.push(file.to_owned());
        read_table(self.files, file).map_err(|reason| self.invalid(file, reason))
    }

    /// The valid `versions` values of `roles` present in `table`; other keys are ignored.
    fn versions(
        &self,
        table: &toml::Table,
        file: &Path,
        roles: &[Role],
    ) -> Result<Vec<(Role, Version)>, DispatchError> {
        let Some(value) = table.get("versions") else {
            return Ok(Vec::new());
        };
        let Some(versions) = value.as_table() else {
            return Err(self.invalid(file, "`versions` must be a table".to_owned()));
        };
        let mut found = Vec::new();
        for &role in roles {
            let key = role.name();
            let Some(value) = versions.get(key) else {
                continue;
            };
            let Some(text) = value.as_str() else {
                return Err(self.invalid(file, format!("`versions.{key}` must be a string")));
            };
            let version = Version::parse(text)
                .map_err(|error| self.invalid(file, format!("`versions.{key}`: {error}")))?;
            found.push((role, version));
        }
        Ok(found)
    }

    fn invalid(&self, file: &Path, reason: String) -> DispatchError {
        DispatchError::InvalidConfig {
            role: self.role,
            file: file.to_owned(),
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_and_prerelease_forms_are_accepted() {
        for value in [
            "0.0.0",
            "1.4.0",
            "10.20.30",
            "99999999999999999999999.0.0",
            "2.0.0-rc.1",
            "1.0.0-alpha",
            "1.0.0-0",
            "1.0.0-01",
            "1.0.0-x-y.Z.9",
            "1.0.0--",
        ] {
            assert_eq!(Version::parse(value).unwrap().as_str(), value);
        }
    }

    #[test]
    fn everything_else_is_rejected() {
        for value in [
            "",
            "latest",
            "1",
            "1.4",
            "1.4.0.0",
            "v1.4.0",
            "^1.4.0",
            "~1.4.0",
            ">=1.4.0",
            "1.4.*",
            "1.4.x",
            "1.4.0 - 2.0.0",
            " 1.4.0",
            "1.4.0\n",
            "01.4.0",
            "1.04.0",
            "1.4.00",
            "1..0",
            "+1.4.0",
            "1.4.0+build",
            "1.4.0-",
            "1.4.0-rc.",
            "1.4.0-.rc",
            "1.4.0-rc..1",
            "1.4.0-..",
            "1.4.0-rc_1",
            "1.4.0-rc/1",
            "1.4.0-rc\\1",
            "1.4.0/..",
            "../1.4.0",
            "..",
            "/1.4.0",
            "\u{661}.4.0",
        ] {
            let error = Version::parse(value).unwrap_err();
            assert_eq!(error.value, value);
        }
    }

    #[test]
    fn invalid_configuration_names_the_requested_role_not_the_faulty_key() {
        struct Files;
        impl ConfigFiles for Files {
            fn read(&self, _: &Path) -> io::Result<Vec<u8>> {
                Ok(b"[versions]\nhub = \"latest\"\n".to_vec())
            }
        }
        for role in [Role::Workspace, Role::Runner] {
            let mut search = Search::new(&Files, role);
            let Err(DispatchError::InvalidConfig { role: found, .. }) =
                search.user_default(Path::new("/xdg"))
            else {
                panic!("expected invalid configuration");
            };
            assert_eq!(found, role);
        }
    }

    #[test]
    fn host_files_reads_bytes_and_keeps_absence_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("present");
        std::fs::write(&present, b"a\xffb").unwrap();
        assert_eq!(HostFiles.read(&present).unwrap(), b"a\xffb");
        let missing = HostFiles.read(&dir.path().join("missing")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let directory = HostFiles.read(dir.path()).unwrap_err();
        assert_ne!(directory.kind(), io::ErrorKind::NotFound);
    }
}
